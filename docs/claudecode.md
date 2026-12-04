# Coding-agent terminal interface reference
## Claude Code, Codex CLI and OpenCode v2 / OpenTUI

**Research date:** 28 November 2026  
**Visual baseline:** supplied Claude Code screenshots, including v2.1.330, dated 18–28 November 2026  
**Purpose:** a detailed interaction and presentation reference for building a terminal coding-agent frontend, particularly Margarita / marg-rs over the shared OpenCode client core.

This is a description of an interface and its behavior, not a proposal to clone Claude Code's branding, reproduce its proprietary implementation, or replace the OpenCode server. The document distinguishes **observed** presentation (the ten supplied captures), **documented** capabilities (public product documentation), **source-backed** comparisons (public Codex and OpenCode source), and **design recommendations** (inferences for a new client). Examples are schematic terminal text, not exact screenshots or a promise that every Claude Code version displays the same wording.

## 1. Evidence and interpretation

The supplied screenshots are unusually useful because they show routine work rather than a curated welcome screen. They cover long-running coding tasks, compaction, tool execution, completed turns, asynchronous shells, small and large terminal windows, and a session switcher. The supplied `claude-code.txt` is a useful initial description, but some of its generalizations are too strong and are corrected here. The current documentation also describes features not visible in the captures.

| ID | Supplied image (November 2026) | What the capture establishes |
|---|---|---|
| S01 | `Screenshot 2026-11-18 013458.png` | Shell-side change preview, numbered hunks, command grouping, interruption notice, multiline command in composer, active goal, update notice. |
| S02 | `Screenshot 2026-11-18 034825.png` | Close view of user prompt band, underlined image reference, hanging-indent prose, list typography, quiet elapsed-time records. |
| S03 | `Screenshot 2026-11-23 201535.png` | Wide Agent View with header, grouped sessions, selected row, title/summary/age columns, new-session composer. |
| S04 | `Screenshot 2026-11-23 201608.png` | Narrow Agent View: mascot and optional columns removed, header reflows, shortcuts and notices shortened. |
| S05 | `Screenshot 2026-11-23 204927.png` | Failed-shell count, live read and activity indicator, open running-shell detail pane with status, duration, command and output. |
| S06 | `Screenshot 2026-11-28 154421.png` | Syntax-highlighted file write preview, exact omitted-line count, referenced paths, completion stamp with surviving shell, goal/title/footer composition. |
| S07 | `Screenshot 2026-11-28 154430.png` | Background completion notifications interleaved with normal prose, truncated source preview, centered jump-to-bottom affordance. |
| S08 | `Screenshot 2026-11-28 154438.png` | Consecutive source previews, grouped commands, diagnostic annotation, unobtrusive activity metadata. |
| S09 | `Screenshot 2026-11-28 154445.png` | File-update headers, one-line and longer hunks, full-row addition/removal backgrounds, code syntax colors preserved within diffs. |
| S10 | `Screenshot 2026-11-28 154459.png` | Startup header, compaction boundary and command record, interrupted activity, stopped task, live new-message indicator. |

**Corrections to the supplied brief:**

- The default *conversation grammar* is predominantly a borderless column, but Claude Code is no longer strictly a single-column application: the documented `/diff` side panel can open automatically in wide fullscreen terminals. The screenshots happen to show it closed. [C01, C03]
- Short shell calls frequently collapse, but their output is not categorically prohibited from the compact transcript. Significant output, failure, a running command and an explicit shell interaction need different treatment. A count of shell commands is not a claim that all were read-only or successful (S05, S01).
- `← N agents` and the session overview concern independently running sessions in the documented Agent View. They must not be equated with the list of child subagents or the shell/task inspector. Child subagents have a separate lifecycle and task panel. [C04, C05]
- `Ctrl+O` accesses Claude's detailed transcript. `Ctrl+E` for displaying all content belongs to the classic transcript renderer, not universally to the fullscreen renderer. [C01]
- The presence of an elapsed footer in the examples does not prove that every turn, however short, emits one. Treat it as a completion marker shown when relevant, not an unconditional protocol event.
- Green markers, preview sizes, exact colors and status positions are observations from these screenshots, not hard guarantees for every tool, theme or version. The original brief's “80%” color estimate is qualitative, not a measured statistic.
- OpenCode v2 already groups exploration and other entries. The comparison below uses the current `packages/tui` source, not the historical v1 path `packages/opencode/src/cli/cmd/tui`.

## 2. Why the interface works

The central unit of the experience is the *conversation about work*, rather than a dashboard of everything the model is doing. The majority of time is spent reading a sentence from the assistant, seeing a short record of what it did, inspecting an important change, or writing the next instruction. The terminal allocates space according to those activities.

Claude makes a deliberate distinction between an action being performed, the action's meaningful result, and the underlying transport and implementation detail. Reading six files is often one useful fact. Reading their entire contents into the visible transcript is not. A change to a source file is more important: it should have a human-readable identity, the size of the change and a preview. An approval request or a failed command can affect what the user should do next and should remain visible even in compact mode.

The appearance of minimalism is consequently dependent on information architecture. Removing borders from an unfiltered event dump does not produce this interface. It merely creates an unfiltered event dump without borders. The visually quiet transcript requires classification, grouping, selective rendering, stable ordering, and a way to recover every relevant detail.

The interface also has a remarkably small number of competing alignment axes. The assistant, tool groups, sublines and code gutters share a narrow left margin. The composer is horizontal and sits at a predictable bottom location. There is very little visual machinery between two consecutive messages. There are no avatar columns, per-message timestamps in the compact transcript, repeated role labels, large bubble backgrounds around assistant paragraphs, or nested frames around ordinary shell output in the captures. The few colored objects have semantic value. A prominent diff or failure does not have to compete against several equally colorful badges.

The other important quality is **continuity**. While a build is running, the user can read the transcript. While inspecting its output, the running process does not disappear. After inspecting a task, the user returns to the same conversation and draft. A turn can end while the underlying work continues, and the interface acknowledges that explicitly. These are interaction properties, not visual decorations.

## 3. Spatial layout and rendering modes

### 3.1 The main screen

Observed: S01 and S05–S10. The terminal window decorations, tab titles and outer focus border in the captures belong to the terminal host, not Claude Code's message renderer. The wallpaper translucency in S03–S05 is likewise a terminal setting. A frontend should inherit the terminal background instead of baking a black rectangle over the entire window.

There are three major regions: a historical startup header, an expanding transcript viewport and a bottom control stack. In fullscreen rendering, the transcript can scroll independently while the prompt and controls remain available. A schematic wide, ordinary session looks like this:

```text
  [mascot]  Claude Code v2.1.330        ← at session start, not a persistent toolbar
            Model · effort · plan
            ~/work/project

❯ implement the next task

● I will check the existing tests before changing the parser.

  Read 3 files, searched for 1 pattern

● Update(src/parser.rs)
  └ Added 2 lines, removed 1 line
      ...

  Ran 2 shell commands

● The change is implemented. The workspace tests are still running.

✳ Worked for 48s · done 3:42 PM · 1 shell still running

                        [Jump to bottom (ctrl+End) ↓]  ← conditional
                                     ◎ /goal active · update notice
───────────────────────────────────────────── session title ─
❯ draft text█
──────────────────────────────────────────────────────────────
  ⏵⏵ auto mode on · 1 shell · ↓ to manage
```

This is a vertical reading order, not a collection of widgets with independent outer boxes. The scroll marker and active-mode notices are conditional; the diagram intentionally shows them together to locate them. No empty rows need be reserved for absent notices. The viewport gets whatever height remains after the actual composer and active overlays are measured.

### 3.2 Startup header

The header in S10 has a small terracotta mascot, a bold product name, a quiet version string and two subdued metadata rows. S03, the overview, instead describes the defaults for *new* sessions. The metadata is compact because the purpose is to establish where the user is and what will run, not to display every configuration property. Paths abbreviate the home directory. There is no breadcrumb strip or path icon on every row. The header scrolls out of the conversation; it should not permanently take several rows once a session is long.

S04 shows a different layout at narrow width: no mascot column, name/version retained, model and effort reflow, and working directory moves onto its own line. This is an explicit alternative layout, not a horizontally squeezed desktop layout. The mascot is dispensable. The identity of the application, project and model is not.

For marg-rs, an original compact cat mark may serve the same purpose. Keep the existing project's branding rather than using Claude's mascot. A short version label is sufficient; do not print package versions, protocol internals or every installed dependency in the welcome screen. Show connection or capability problems as actionable text, and expose the remainder through `/status`.

### 3.3 Fullscreen versus classic terminal behavior

Claude's documentation distinguishes its application-managed fullscreen renderer from the older native-scrollback rendering mode. Fullscreen permits a fixed composer, managed selection and scrolling, interactive panels and other features the terminal's ordinary output stream cannot provide reliably. The classic renderer can be selected with `/tui default`. [C01, C09]

This is a consequential distinction. With native scrollback, lines already printed cannot be retroactively rewrapped, recolored or folded in the same way as retained application data. With fullscreen rendering, the program is responsible for transcript layout, selection, search, copy and restoring the terminal on exit. The alternate screen is not an excuse to forget the history as soon as the user switches sessions.

The captures are consistent with an application-managed viewport where the bottom controls remain pinned. Still images cannot establish precisely which renderer was selected or how it is implemented internally. For a new Ratatui client, fullscreen is a reasonable baseline. Explicitly maintain a logical conversation and derive visible rows from it. If offering a classic mode later, acknowledge that its disclosure and navigation affordances will differ.

### 3.4 Wide terminals and the diff panel

The currently documented Claude Code diff panel requires fullscreen mode, Git, and at least 110 columns. Automatic opening on edits is documented at 144 columns; prior explicit user preference affects later opening. Closing the pane persists that choice. The fallback is a compact diff dialog. [C01]

These thresholds are useful design evidence, not mandatory values for Margarita. A wide view can support a reading pane and an independent review pane. Once the available width becomes inadequate, the review pane must disappear rather than turn the conversation into a 30-column sliver. For marg-rs, default the diff pane on when fullscreen and genuinely wide enough, following the intended workstation workflow. Preserve explicit hide preferences, active file selection and scroll position across temporary width-driven hiding.

A practical first layout policy (recommended, not measured from Claude):

| Available terminal columns | Suggested arrangement |
|---|---|
| Under 48 | Conversation only, compact footer, one-line labels, critical prompts first. |
| 48–79 | Conversation only; composer can wrap; most metadata accessible on demand. |
| 80–109 | Comfortable conversation; diff opens as a temporary full-width or nearly full-width view. |
| 110–143 | Optional split if both panes can retain useful text width; do not force it. |
| 144+ | Default split for marg-rs when there are changes; approximately two-thirds transcript, one-third review, adjusted to minimum widths. |

Use both width and height, not pixel size or a fullscreen OS flag. The same terminal window can have different columns after a font change. Resizing must not change sessions, submit drafts, terminate work or reset disclosure preferences.

## 4. Visual language and typography

### 4.1 Terminal-native palette

S06–S10 use an almost black terminal background with bright primary text and lower-contrast secondary text. The supplied captures from a translucent Windows terminal differ slightly in their apparent colors. The role relationships are more reliable than sampling pixels, so no purported exact Claude RGB values are specified.

| Role | Visual treatment in supplied captures | Meaning and use in a new client |
|---|---|---|
| Assistant body | Near-white, standard monospaced text | High-priority readable content; no card background. |
| User message | Full-width dark gray band, near-white text, subdued leading chevron | Identifies user-authored instructions immediately. |
| Quiet metadata | Medium gray | Counts, time, separators, auxiliary explanations. Avoid unreadably dark dim styling. |
| Accent / links | Blue to periwinkle | File paths, identifiers, selected session label, active goal. |
| Tool outcome | Small green marker in many completed actions | Use for confirmed successful actions, not an unconditional mark on every request. |
| Error / removal | Red or pink; red background for removed source rows | Distinguish execution problems from deleted code. |
| Addition | Green text or dark green full-row fill | Change semantics, separate from the syntax theme. |
| Attention / mode | Amber | Auto permission mode, waiting state, update notice. |
| Background work | Cyan in shell footer | A live count/control, not a decorative category label. |
| Active animation | Warm orange star-like marker/text in S05 | Ongoing agent activity. |
| Divider | Single thin gray line | Boundaries of the prompt or a temporary pane. |

One color should not simultaneously mean success, agent identity, selection and a permission mode. A selected failed task still needs its failure marker. Preserve non-color cues (markers, labels, `+` and `-`, counts). Support light, dark, ANSI-only and high-contrast palettes. A “transparent” background must use the terminal default background rather than assuming #000000. Theme values should be semantic tokens, not raw escapes dispersed through every component.

### 4.2 Alignment and rhythm

The compact transcript has a small leading gutter. Assistant prose starts with a filled dot and a space, continuation lines hang under the prose, and tool sublines shift a little farther inward. The exact number of terminal cells can vary with glyph width. Paragraphs and different semantic events usually have a blank row between them, but a tool header and its result belong together and should have no intervening blank row. A Markdown list uses a second, local indentation level without becoming a separate visual card.

Do not apply uniform padding around every event. If five file reads use five boxed widgets each with an empty row above and below, even perfectly aligned typography wastes more screen space than the file reads themselves. A folded group should occupy one line unless there is meaningful supplementary information. Blank space distinguishes turns and transitions, not every JSON record.

Text is rendered in the terminal host's monospace font. Bold or underlined text conveys emphasis and link affordance without headings that consume large amounts of space. File paths and code identifiers can be styled inline without literal Markdown delimiters in the final display (S06). Their unstyled copy must still be the real path. User prompts are not Markdown documents by default; preserve the literal text entered, including punctuation and leading spaces.

Use grapheme clusters and display-cell widths, not byte lengths or Unicode scalar counts, when calculating indentation, right alignment, wrapping and hit targets. A wide CJK character, an emoji sequence, a combining accent and an ANSI-colored code token have different relationships between storage and visible width. The terminal can also render an arrow or braille glyph differently from the selected font's fallback. Provide plain ASCII fallbacks for essential markers.

## 5. Anatomy of the ordinary transcript

### 5.1 User prompt blocks

Observed: S02, S05, S06–S10. A submitted user prompt is a strong but simple visual separator. The gray background spans the available transcript width, including the unused cells at the end of its final line. A short prompt takes exactly one content row. Longer prompts wrap with a hanging indent so the chevron is only on the first line. The user block does not print an additional `User:` header or timestamp. Adjacent submitted messages remain distinct even if one is only `continue`.

A gray band is a role cue, not a selection highlight. A selected transcript row or copied text should be distinguishable from its normal user-message background. Preserve hard newlines and word wrapping; the same prompt should remain readable after resize. Long pasted data can use a placeholder before send, but the original contents must remain accessible and must be what the server actually receives if the user sends them.

In S02 the message begins with an image reference and a second, indented, underlined reference sits below it. The underlying object is an attachment, not the text `[Image #5]`. For a similar client, render a short reference to the attachment and provide a preview or open action if supported; do not put base64, giant filesystem paths or terminal images into the ordinary transcript by default. Attachment-only messages must remain visible. Removing one attachment must not alter another or change the surrounding prompt content.

Slash-command records may use the same user-authored band when committed into the conversation (S10 `/compact`). A command which just opens settings need not add a synthetic conversational message. The relevant distinction is whether it changed the recorded conversation or only opened a client surface.

### 5.2 Assistant prose

Observed: S02 and S05–S10. The assistant body begins with a dot, does not repeat a sender label, and uses the terminal background. Wrapped lines hang under the first text character rather than starting beneath the dot. A single paragraph can be two lines; a longer answer can contain multiple paragraphs, lists, headings or fenced code within the same logical block. The dot identifies the start of an assistant contribution, not every line or Markdown list item.

The rendered prose is a semantic Markdown presentation. Inline source identifiers use a contrasting foreground. Lists are simple hyphens or numbers; bold runs convey emphasis. In a terminal renderer, tables and code fences need special width handling. Render bounded previews for enormous structured content while retaining the source, and give the user a way to copy the complete value. Never accidentally treat the content of a code block as Markdown formatting outside that block.

Assistant narration may be interspersed with tools: `I'll check the existing implementation` followed by a summary of the checks, then a new assistant paragraph and a file change. The conversation is not a succession of large answer bubbles. Retain the causal order. Streaming one assistant sentence in multiple chunks should still yield one paragraph, not a dot and an empty line for each delta. A very short final answer must be rendered even if no subsequent event arrives to flush it.

### 5.3 Routine activity summaries

Observed: `Ran 3 shell commands` in S06, mixed read-and-run summaries in S07/S10, and a failed-shell count in S05. Routine activity is shown in dim text, with numerals or important values brighter. There is usually no leading solid assistant dot. A compact row may have dim indented children for meaningful references. The goal is to preserve evidence of work without requiring the user to read every invocation.

```text
  Read 2 files, searched for 1 pattern, ran 3 shell commands
  └ Found 2 new diagnostic issues in 1 file (details available)
```

The row answers what kinds of operations took place and how many. The detailed view answers their precise arguments, order and results. The latter is essential for investigating unexpected behavior. Keep operation identities and order in the model even if visual grouping changes. A count is not a substitute for the original execution records.

### 5.4 Chronological boundaries

A compact renderer may coalesce contiguous routine calls, including several categories in one aggregate. In a new client, close or split the group at a meaningful boundary: new user input, assistant narrative, significant mutation, approval/question, failure requiring attention, or a new turn. Do not combine two hours of disconnected work merely because both used the same tool. Async process completion must be attributed to its original process and session, while appearing at the time of completion. An unrelated late notification should not move an earlier action to a new turn.

During an in-progress group, update its existing summary in place. A call is counted once, not once for every start, progress and completion event. Retries should remain distinguishable from the initial attempt. If the server provides a stable call ID, use it. On reconnect, reconcile with canonical history before publishing counts. Do not classify every nonzero exit as a disaster: some search tools deliberately return nonzero for no matches. Still expose the actual exit status in detail.

## 6. Tool presentation in detail

### 6.1 Classification

The screenshots distinguish quiet summary rows, explicit writes/updates, and notable lifecycle events. The supplied brief describes similar folding of repeated MCP calls. An effective implementation uses a presentation classification independent from the server's raw tool name:

| Class | Compact representation | Expanded representation |
|---|---|---|
| File reads / directory listings | Counts, optionally selected filenames | Paths, ranges, arguments, results and errors |
| Search / grep / glob | Counts by operation type | Search pattern, target, matches, status |
| Ordinary shell | Command count, failures noted | Exact invocation, cwd, output and exit state |
| File creation | Named tool and file, line count, short source preview | Complete source or actual available retained result |
| File edit / patch | Named tool and file, addition/removal counts, hunks | All hunks and relevant context |
| MCP calls | Group by server and meaningful activity | Tool name, structured arguments/results and errors |
| Background activity | Compact live summary and lifecycle entries | Running task detail and retained output |
| Approval / question | Visible actionable prompt | Command, paths, choices, scope and explanation |
| Diagnostics | Short labeled result, severity and count | Individual diagnostics with location and message |
| Unknown tool | Tool name and compact status | Safe generic structured payload viewer |

This is a recommended model inferred from the reference, not a claim that Claude internally uses this enumeration. Classification cannot rely on a shell command name alone. `cat` may be harmless reading; shell scripts can make thousands of edits. A tool's structured metadata is preferable to guesses based on its output. Unknown actions must not be described as successful edits just to fit a familiar display style.

### 6.2 File reads and exploration

The common case is a series of reads, searches and directory inspections. Show a live read target if the agent is currently busy and the operation has not yet been summarized (S05), then replace it with an accurate compact activity record when it settles. In a detailed view, keep file paths and ranges readable, with an explicit result status. Repeated reads of the same file can represent different ranges or attempts; do not deduplicate by filename when counting execution.

When a tool output itself is useful, allow a small preview or reveal a specific item. The default does not need to display hundreds of lines of source read only to inform the agent. A reference to a file touched elsewhere is not necessarily evidence that the file was read by a tool. S06 includes referenced-file annotations; preserve the distinction.

### 6.3 MCP and custom tools

MCP is an extensibility boundary. A frontend cannot anticipate all possible argument schemas, payloads or semantic outputs. The supplied notes give the example of a repeated `lotus` invocation folded into a server-level count; the public interactive guide confirms server-name/count grouping is supported for MCP. [C01]

The compact display should show the human-facing server/tool identity and state, plus notable results. In detail, show a structured object using indentation, typed scalar styling, folding for long arrays and a clear indication of omissions. Text, images, resources and binary references require different renderers. If a resource is an image, show its label/type and open it on demand rather than dumping encoded contents. JSON is data, not a prompt: prevent terminal escape injection and do not treat a string returned by a tool as an instruction to dispatch another client action.

A custom tool can affect files or external state. Permit a prominent action row when the server explicitly identifies the mutation or result. Do not assume that all MCP calls belong in an inconsequential read-only group. Conversely, do not elevate each RPC transport request to a large visible block. Keep server connection state and per-call state separate.

### 6.4 Tool lifecycle and error treatment

For every visible invocation distinguish requested, awaiting permission, actively executing, completed, failed, cancelled and unknown/interrupted. These states should not be inferred from the assistant's prose. An accepted request is not a completed action. A tool reported as interrupted after a network loss may have continued on the server; if the outcome cannot be reconciled, say so. A compact failed count should lead to the failing records directly, not make the user wade through every successful command to identify a failure.

Observed S05: a gray shell summary with a distinctly red failure suffix. S08: a diagnostic annotation below a summary. S10: explicit stopped task and an interruption note. These are separate event kinds. A language-server diagnostic is not the same as an exit failure; a cancellation is not a successful completion. Red can indicate failure, but user-requested cancellation should normally use a neutral stopped label unless additional errors occurred.

## 7. Writes, edits and diffs

### 7.1 New file / write presentation

S06–S08 show a prominent tool header, an indented result line and a short code sample. The typical sample is about ten source lines; omitted content is explicitly counted. S06 reports a 362-line write with a ten-line preview and 352 more lines. S07 shows an additional size indication on another write. The preview appears directly in the transcript and has no thick bounding box.

```text
● Write(src/runtime/worker.rs)
  └ Wrote 362 lines to src/runtime/worker.rs
       1 use std::path::PathBuf;
       2
       3 pub struct Worker {
       4     path: PathBuf,
       5 }
       ...
       … +352 lines
```

The header supplies identity; the result supplies an outcome. Use a neutral pending marker until a result has arrived. The visible source has line numbers in a subdued gutter and syntax highlighting. Omission is a specific, meaningful disclosure control rather than an arbitrary scrollbar inside the tool card. If total size is unknown or the server already truncated output, do not fabricate the exact omitted count. Use `additional output not retained` or a server-provided truncation notice.

A create, overwrite and append can have different semantics. If the tool overwrote an existing file and before/after data are available, a diff may be more useful than a preview of the entire new file. Do not report an overwrite as a new file creation.

### 7.2 Patch / update presentation

S09 shows an `Update` result with line counts, a deletion row, an addition row and a few unchanged lines. The second change contains a much larger added block. The left gutter contains line numbers and a sign; changed backgrounds extend across the width available to the diff, not merely to the end of the text. In unchanged rows the background returns to the normal terminal background. Syntax highlights remain visible in both the red and green rows.

S01 shows a different path to a diff: edits made by shell activity, with numbered hunks and a qualification that files may have changed during command execution due to another process. The removed lines are dimmer and the sign and number are red; added markers are green. This is evidence of more than one diff presentation, not a contradiction.

```diff
   122   assert!(finished.is_ready());
-  123   client.shutdown();
+  123   assert!(client.shutdown().is_empty());
   124   assert!(client.sessions().is_empty());
```

The example is illustrative. Old and new line numbers must be computed from the real patch, including insertions/deletions that shift later lines. A deleted line belongs to the old file, an inserted line to the new file, and a context line may have both positions. Do not assign one monotonically increasing counter to all rows. If displaying a single gutter, choose its number according to row kind. On narrow widths, retain one gutter and unified rows instead of forcing side-by-side comparison. On wrapped lines, continuation rows should preserve the background and indent the code, but must not appear to be new numbered source lines.

For a new renderer, distinguish actual file changes from proposed changes awaiting approval. A diff attached to a permission request is a proposal until execution has been confirmed. A command-level observation that a file changed is not proof of authorship. Never label all dirty worktree changes as agent edits when some predate the session or came from another program.

### 7.3 Diff scope and navigation

There are at least three different concepts:

1. **Tool-local diff:** what one tool action proposed or changed; attached to its historical position.
2. **Turn diff:** the net edits attributable to one user/assistant turn, using known before/after state.
3. **Review diff:** current changes relative to a selected baseline, potentially including pre-existing user work, unstaged/staged changes or a branch comparison.

Claude's documented diff surface supports per-turn selection and a current working-tree view, and its panel can change comparison basis. The dialog lets a user choose a file and inspect its patch without leaving the conversation. [C01]

Those scopes must not share an unlabeled `diff` counter. A historical patch stays stable even if a later action undoes it. The current view is recomputed and may be empty after commit even while historical actions remain present. If a turn's before-state is not available, don't pretend to reconstruct an exact per-turn diff from today's tree. Distinguish unavailable data from no changes.

### 7.4 Recommended diff side pane for marg-rs

Keep one compact file list with a clear comparison label, added/removed counts and a selected row. Under or alongside it, show the selected file's unified diff. Use one shared source model with the transcript's historical changes where applicable, while retaining separate scope and ownership. The review pane can expose staged/unstaged or branch basis explicitly without requiring permanent badges across the main conversation.

Keyboard navigation should support next/previous file and hunk, scrolling, open/copy path, and close. Mouse clicks may select rows. Focus must be explicit enough that arrows do not unexpectedly edit the draft. The user should be able to continue writing while the pane is open. Don't fetch or recompute every file on each spinner tick. Cache patches by revision and invalidate on actual server/file-state updates. Refresh errors should preserve the last known result with a stale indication.

Handle renamed files, paths containing spaces, CRLF vs LF, binary files, permission-only changes, deleted files, untracked files, symlinks and very large diffs. The correct display for a binary diff is a concise explicit description, not corrupt text. For a remote server, path resolution and diff retrieval must use the remote workspace identity rather than the local client's filesystem.

## 8. Shells and asynchronous execution

### 8.1 Ordinary foreground commands

A coding agent executes many tiny commands: `git status`, a directory listing, a one-file search, a formatter check, or a quick compilation probe. For a human, most of their output is redundant with the subsequent explanation. S06–S08 frequently show a single subdued count of such operations rather than command-by-command logs. While a command is active, a live label or running indication can be useful; after completion the compact transcript should settle into a stable summary.

The command record must retain exact invocation, working directory, shell or execution environment if known, start and finish state, output and exit status. A normal user-facing compact row can remain short even though the detail is extensive. For an unexpectedly failing build, provide a direct path to the last relevant error output, not merely `Ran 1 shell command`. Head/tail previews are useful when the important error is at the bottom; do not silently omit the failure because the first ten lines are boring.

Avoid artificially defining a short shell as one that runs for exactly N seconds. A one-second command can produce important output, and a two-minute command may be a routine check. Duration, significance, server lifecycle and user intent all matter. The observed interface uses a consistent representation of quiet work, not a stopwatch as its sole classification mechanism.

### 8.2 User-initiated shell mode

Claude documents the `!` prefix for shell execution from its prompt. [C01] This is distinct from asking the agent to run a command. The user is authoring the actual invocation; the client should clearly distinguish shell input mode from natural language or a slash command. There is no reason to make the user issue a model turn just to run `git status` if the harness already supports direct execution.

A shell-mode prompt needs its own indicator, shell-aware history if supported, exact escaping, and a documented way to return to chat. If execution occurs on a remote OpenCode server, clearly indicate that environment. A local PowerShell command is not interchangeable with a remote Bash invocation. A user typing an exclamation mark in the middle of an ordinary sentence should not inadvertently switch modes. Large pasted commands and multiline scripts must not execute before intentional submission.

### 8.3 Moving a long-running command into the background

Claude Code supports background execution and the `Ctrl+B` action. Its documentation describes output retention and background task termination rules, including distinctions between interactive and unattended sessions. [C01, C13]

A long build should not consume the entire conversation with continuously streaming compiler output. Backgrounding frees the foreground operation to proceed when the harness permits it; it does not declare the process successful or make the command independent of its owning session. The assistant may still be busy, and typing is not necessarily equivalent to starting a simultaneous model turn.

The transition should have a visible, auditable state change. Before backgrounding, the user sees a foreground call that is active. After successful backgrounding, the foreground presentation becomes compact and a background job appears in the session's task count. If the server refuses the action, leave the original state intact and explain the failure. Don't implement `Ctrl+B` by merely hiding an active tool and claiming it has been detached.

A background process can have a task ID distinct from its initiating call ID. Preserve their relation. Track the owner server, location, session, and optional parent agent. Multiple concurrent builds may have identical command strings; they are not the same process. A disconnected client should not automatically re-run a command on reconnect. First reconcile the server's known execution state.

### 8.4 Ambient indicators

S06 shows a turn completing while a shell remains active. The footer displays a small cyan shell count and a direction hint for management. S05 shows the user inspecting a running shell without leaving the current conversation. This is the strongest visual precedent for avoiding permanent shell panels.

There are two clocks: turn duration and process runtime. They start and stop independently. The turn's completion record can say a process was still running at that moment. A later process completion does not rewrite that historical fact. The live footer count, on the other hand, reflects current work and must update when the task exits. A turn that ends is not evidence that all session processes ended.

In a session with several jobs, a compact label like `3 shells` is enough most of the time. If one requires attention, elevate that state without printing three repeating job headers under every assistant response. Make the count directly navigable. Its purpose is to announce that work exists and provide entry to the work, not to function as a CPU monitoring widget.

### 8.5 Running shell detail pane

S05 is the principal reference. In the lower part of the terminal, a horizontal accent line marks a temporary inspection surface. Beneath it is a concise human-readable task title, followed by a muted `shell` type label. The pane presents aligned fields for status, elapsed runtime and command. The long command wraps with a hanging indent and is truncated rather than obscuring the viewport. A separate Output section shows the latest retained content or an explicit empty message. An italic or muted footer supplies relevant commands: go back, stop, close.

```text
──────────────────────────────────────────────────────────────
  Run workspace tests on current tree
  shell

  Status:   running
  Runtime:  12s
  Command:  cargo test --workspace --locked

  Output
  No output yet

  ← back · x stop · Enter/Space close · Esc close
```

This is a task detail surface, not a second permanent terminal emulator. It is acceptable for the inspector to replace the composer temporarily if that is the active focus. In the reference, the main transcript remains visible above the inspector and continues to establish context. A useful implementation should remember the prior transcript scroll position and the exact draft, restore them when closed, and keep the inspector open if the selected process finishes while the user is reading it.

The command and its output have different wrapping requirements. The command needs a faithful copy action even when its displayed text is abbreviated. Output should support independent scrolling, follow-tail when at the end, pause follow when reading earlier lines, and a visible indication of new output. Very large output may be paginated, stored in a bounded log or requested from the server; distinguish the displayed preview from actual retained data. Treat carriage-return progress bars and ANSI control codes carefully. Untrusted output must not be able to clear the application screen, change its input modes, inject clickable control actions or steal focus.

### 8.6 Completion, cancellation and failure

S07 shows a completed background command interrupting the ordinary chronological log only with a single short notification. S10 shows a stopped task with its command abbreviated. These are meaningful events, so they are not simply folded into the old execution count. An exit code is more useful than an optimistic generic `Done` label.

A completion event should be emitted once per process lifecycle. On success use a restrained completion marker and title. On failure retain the exit code, appropriate color, and direct access to output. User-requested stopping needs a separate stopped state and should be visibly distinct from a failed test. If the stop action is still waiting for confirmation from the server, report that it was requested rather than claim it finished. Never use a red error marker on a historical task just because its output contains the word `error` in a quoted string.

Do not automatically dismiss the task detail surface or force the parent transcript to jump to the bottom when completion arrives. The arrival can update the count, mark unread activity and replace the task's status in place. If the assistant chooses to react to the process outcome, that is a later assistant event and not the process completion itself.

### 8.7 Shell job versus terminal session

These concepts are frequently conflated in frontend design. A server-managed agent shell tool is generally a command execution with a lifecycle and captured output. A real interactive terminal requires a PTY or platform-equivalent, input forwarding, terminal modes, resize, alternate-screen support, a terminal parser, selection and independent lifecycle. A background job output pane is not a terminal emulator. If Margarita eventually embeds terminals through a reusable terminal component, present them as explicitly separate sessions or views. Do not fake interactivity by appending user input to a read-only job log.

## 9. Subagents, tasks and multi-session Agent View

### 9.1 Three different concepts

The supplied brief combines several related experiences. They need independent identities:

| Concept | Scope | Typical visible surface |
|---|---|---|
| Background shell | A process owned by a session or agent | Count, task list, process detail |
| Child subagent | A delegated agent run linked to a parent conversation | Parent transcript delegation record, subagent panel, child transcript |
| Independent background session | A full conversation that may belong to another project | Agent View, session switcher, attach/peek/reply |

There is also a fourth concept: a todo or plan item. A checklist item can describe intended work without any running process behind it. Do not treat it as a shell or child session merely because it has a running/completed label.

### 9.2 Child subagent execution

Claude's subagent documentation covers separately contextualized agents, configurable tool restrictions, foreground and background runs, and the handling of completed or failed runs in the task interface. [C04] The supplied screenshots do not show an opened child transcript or a full delegation card, so exact styling of those surfaces cannot be established from them. The behavior described in this section combines documented semantics with design recommendations.

In the parent transcript a delegation should be recognizable as an intentional action: the child title, purpose and status, not every read performed inside that child. The parent retains a reference to the child and receives its eventual reported result. The child needs its own chronological conversation, where its own reads, commands and mutations use the same compact/detailed presentation as a top-level session. Preserve separate context usage, model settings, working directory and access rules when they differ.

The child is not a hidden implementation thread. It is observable work with a user-facing identity. Give it a direct entry point from the delegation and from the current task list. While running, a short live activity description can be shown without injecting its entire transcript into the parent. A group of five children should result in five stable identities and perhaps a compact aggregate, not five permanent panes competing for width.

### 9.3 Subagent panel and detail

A recommended management view uses a small list of active tasks and delegated agents with title, type, state and duration. Selection opens a detail view; for a child this is a transcript or transcript preview rather than a shell output log. The child view should identify its parent and provide a predictable return action. If there are nested children, navigation must restore the actual previous session, not assume there is only one level.

The public documentation describes differing treatment of completed and unsuccessful subagents, including temporary visibility and retained transcript access through `/tasks`. [C04] A frontend should make equivalent lifecycle behavior explicit without deleting history when an item leaves a live list. Use stable parent-child links to restore finished work. A short success notification in the parent does not replace the child transcript.

A permission request originating in a child needs conspicuous routing. Display the child identity and the actual action requested; ensure the response goes to the correct request and scope. Do not accidentally send the parent's draft as a reply to a child question. If the server permits messaging or steering a child, expose it only in a clearly targeted input context. Reading a child transcript alone must not change the recipient of the main composer.

Foreground/background is a scheduling distinction. Backgrounding a child changes whether the parent waits, not whether its work belongs to the parent. Stopping a child should target that child, not stop all other concurrent jobs. If a parent is cancelled, child cancellation policy is a harness decision; the UI should present the actual result, including children that continue.

### 9.4 Agent View: full-session overview

S03 and S04 show a separate, full-terminal interface, not a modal over the transcript. It serves users working across many tasks. The wide view has a tiny header with product identity, model/effort defaults for new work, directory and a compact aggregate count. A subdued explanatory line follows. Then come group headings and aligned session rows. The bottom reuses the familiar rule-bounded composer, but its placeholder makes clear it is for dispatching new work.

S03 contains two sessions requiring input and numerous completed sessions. Each row has a state marker, a short title, a separate preview of the latest meaningful output, and a right-aligned age. The selected row is highlighted across the available width, with a chevron at the left. The highlighted title changes emphasis without turning the entire table into a brightly colored card. Group headings are brighter than subordinate rows. A failure can retain a distinct red marker even if the surrounding section is called Completed.

The current public documentation describes a cross-project list of background conversations with grouped states, peek/reply, attachment to a selected conversation and project filtering. It explicitly distinguishes those rows from child subagents. [C05]

A useful row model contains session identity, human title, project/location, current status, meaningful recent activity, timestamp/duration and any waiting request. A session title is not a unique key. A server machine is not the same as a project. For Margarita's multi-server workflow, store a compound identity (server and session, with workspace context) and offer filtering without concealing sessions that require user input.

### 9.5 Responsive overview

The large screenshot contains title, summary and age simultaneously. In the narrow S04 capture, the summary and age columns are removed, not compressed to meaningless fragments. The title becomes the primary row. The header wraps and the explanatory line spans several rows. Some completed rows are outside the available space. The group headings and new-session input remain identifiable.

A narrow layout should use a deliberate priority order: state marker, selected session title, critical action hint, then preview and age if space allows. Hide optional columns as entire columns rather than leaving their separators and showing only two characters. Do not hide the only clue to a pending input request. Make the full title and preview accessible in the peek view. The list should consume remaining height and scroll independently; the bottom composer remains reachable even with hundreds of sessions.

A recommended overview keyboard model: arrows move selection, Enter opens the selected session, Space peeks/replies, Escape returns to the previous context, typing into the new-session composer targets a new session. The reference has different hints depending on state, so display applicable actions rather than a universal menu of every shortcut. Preserve selection by identity when rows move between groups. Do not let background sorting move a selected row under a user's cursor just as they press Enter.

### 9.6 Session attach, detach and replies

When a session is attached, the main conversation takes over the terminal. When the user returns to the overview, running work remains running according to the harness. An attach action is not session creation. Opening a completed session is not automatically resuming a model turn. A peek reply is addressed to the selected existing session and must not accidentally dispatch a new one. The new-session composer needs defaults for model, agent, effort and location that do not overwrite settings in existing sessions.

The documented `claude agents` surface and `/bg` behavior provide this conceptual model. [C05] For OpenCode clients, do not assume equivalent server-side hosting or process lifetime just because the UI looks the same. If a server continues a session after the client exits, communicate that explicitly. If a local owned process will terminate when the frontend shuts down, give a truthful confirmation and appropriate alternatives. Preserve independent drafts and unread state across attaches.

## 10. Progressive disclosure and transcript navigation

### 10.1 A layered interface

The most important design property is not how much the compact transcript hides but how effectively it allows the user to recover detail. Four practical layers are apparent or implied:

1. **Compact transcript:** narrative, counts, important changes, outcomes, actionable requests.
2. **Local disclosure:** a specific preview, diff, diagnostics group, or selected event's detail.
3. **Detailed transcript:** a broad chronological audit with exact tool usage and the available full outputs and metadata.
4. **Specialized views:** task inspector, diff review, session overview, configuration, model selection and similar temporary contexts.

These layers should share one canonical conversation, not maintain separate inaccurate logs. Expanding a group should recover its member records; switching verbosity should not re-run tools or fetch a new model answer. The detailed transcript can show information the compact view never uses, such as actual call arguments and timing. The compact view remains the default because long conversations are normally read for intent and outcome.

### 10.2 Detailed transcript in Claude Code

The documented shortcut is `Ctrl+O`. Classic mode additionally supports `Ctrl+E` for expanding all content; fullscreen has different navigation and export actions. [C01] The supplied examples reference this shortcut in compaction and diagnostic annotations, which is an effective way to make a hidden feature discoverable at the point it matters.

Do not claim a detailed viewer can reveal private model reasoning that the backend never returned. It may show reasoning summaries or reasoning parts actually provided by the server, subject to the harness's policy. Missing information should be absent or explicitly unavailable. The same is true for tool output truncated or redacted before the frontend received it.

A well-designed detailed view preserves the user's location in the conversation. Opening it from a specific tool group should place the related records near the viewport, and closing it should restore the previous compact anchor. For global expansion, an anchor should be an event or message identity plus a local line offset, not a global visual row that changes whenever a group expands.

### 10.3 Scrolling and sticky follow

S07–S10 show a small centered button above the composer, labeled either with a jump-to-bottom hint or an unread message count. It is conditional. It appears because the user is no longer following the newest content. It does not replace the composer or take the full width. The distinction between `Jump to bottom` and `1 new message` is useful: one indicates location, the other indicates activity since leaving the latest view.

The correct state model has at least two modes: following the live tail, and reading history. When following, appended lines stay visible. When reading, appending an assistant delta or shell notification must not move the viewport. Scrolling downward to the real bottom or activating the jump action resumes follow. The counter should represent meaningful unread entries, not individual tokens or redraws. A single streamed answer should not increment it hundreds of times.

When content above the anchor grows or is prepended from history, compensate the viewport so the visible logical content remains stable. When a terminal resizes, rewrap the same content and restore its anchor. If a group collapses while the user is within it, place the anchor at the group header rather than an unrelated later turn. When switching sessions, store follow state independently. If session B streams, it must not scroll session A.

Keyboard navigation should include row/page scrolling, jump to end, and ideally jumps between user turns. Mouse wheel should work over the transcript independently of the diff or task pane. Terminal-owned selection and application-owned scrolling must be reconciled, particularly under tmux and over SSH. Native scrollback/export remains valuable even when the main interface is fullscreen. [C09]

### 10.4 Search, selection and copying

Search should operate on actual conversation content and report whether matches occur inside folded items. Selecting a hidden match should reveal the relevant record, not permanently enable verbose mode for the entire session. Copying code must exclude line-number gutters and diff markers unless the user explicitly requested a patch. Copying an assistant response should retain its actual Markdown or a well-defined plain-text representation rather than concatenating painted terminal rows and losing newlines. An exact command-copy action should use the command's source text.

Selection must not alter the input draft. Mouse dragging within the transcript should select content, not accidentally open several links. Clipboard fallbacks are necessary on remote terminals; an OSC 52 request is not proof that the OS clipboard was written. Provide a terminal-native selection or export path where appropriate. [C09]

## 11. The composer and command interaction

### 11.1 Visual structure

The composer in S01 and S06–S10 is an input region between two horizontal rules. The left chevron and cursor are the only mandatory elements in an empty prompt. The upper rule sometimes includes a right-aligned session title, with a short gap around the title. The rules are one terminal cell thick and have no vertical walls. This makes the prompt easy to locate without drawing a large card around it.

The composer should begin at a single row and grow by actual wrapped input rows, up to a useful cap. Beyond the cap, the editor scrolls internally with the cursor. This prevents a pasted document from consuming all transcript space. Distinguish logical newlines from soft wraps. There should be no empty fixed-height textarea when the user has not entered anything. Keep at least a small transcript viewport where the terminal height permits; on extremely short windows prioritize the input and active permission/question controls.

The session title belongs to identity, not draft text. At narrow widths truncate or omit it while preserving the divider. A long project path must not overwrite the cursor or cause the rule to exceed the viewport. A hidden title can be retrieved from `/status` or the session picker. For Margarita, a model/agent selection bar may be more useful than the Claude title alone, but keep it small and separate from the editor buffer.

### 11.2 Draft editing and history

A competent composer behaves like a small text editor. It needs character/word/line navigation, multiline insert/delete, selection or equivalent keyboard editing, undo where supported, reliable paste, prompt history, reverse search, and an external editor action for large messages. Claude documents Emacs-like controls and a Vim editing option; platform terminal key encoding affects which modifiers work. [C01, C06]

A multiline draft is not a sequence of individual queued prompts. Paste must be treated as data until explicit submission. Large paste may become a compact placeholder; its expanded content must be preserved. History navigation must save the current unsent draft and restore it when returning. Up and Down should edit multiline text before they navigate history unless the cursor is at an appropriate boundary. Escape should close completion or a modal before interrupting an unrelated live operation. Preserve draft text and attachments on connection errors, model selection, resizing, session switching and closing temporary views.

### 11.3 Sending, queueing and steering

Claude's queue semantics are more nuanced than “send only after the entire turn”: ordinary queued text can be delivered at a tool boundary within the current turn, whereas queued commands can wait for the turn to finish. [C01] OpenCode v2's documented defaults differ: Enter during work steers, and Ctrl+X then Enter queues. [O01] Margarita has a reason to retain its familiar configurable queue-first behavior, but that is a frontend choice, not a guarantee about the underlying harness.

A new client should distinguish three intentional operations: send into an idle session, enqueue a future instruction, and steer an active turn. The visible hints must reflect the configured behavior and current state. Queued entries should be visible above the editor in a bounded list, with a way to recall, edit, cancel, reorder if supported, or explicitly steer. The composer must not clear on local acceptance alone if the dispatch fails; restoration should preserve the exact draft and attachments. Acknowledged pending messages need their own identity to survive reconnect and avoid duplicate sends.

Do not report a queued entry as an accepted conversational turn until the server confirms the appropriate state. A new queued message should not be styled as a fully processed user message when it is still waiting. Equally, the UI must not keep a ghost queued entry after it has actually been admitted. Sending an empty draft should not create an empty user message unless an attachment-only submission is valid.

### 11.4 Interrupt, stop and cancel

S01 and S10 show an explicit interrupted marker, then a ready composer. The user should be able to redirect work without the frontend inventing a completed answer or losing the earlier transcript. An interrupt request must identify its target and distinguish it from cancelling a queued entry, stopping a shell, pausing a goal, closing a popup or quitting the program.

A single Escape key can be overloaded only with well-defined focus precedence: close active transient menus first; cancel current input mode when applicable; interrupt the active model turn when no local interaction consumes it. A long-running goal can remain enabled even when a turn is interrupted if the harness supports that distinction. A client must not implicitly disable the goal just because the user wants to intervene in a single response.

`Ctrl+C` commonly has special terminal and application meanings. Define behavior for selection, active work, nonempty draft and idle exit. Do not forward every keypress to both the frontend and a child process. Ensure a second press to exit is not triggered by key repeat from one held physical key. Any confirmatory destructive action should name the job or session affected.

### 11.5 Slash-command menu

Claude's documented menu uses a leading slash to discover commands, accepts a suffix as a search query, supports completion for skills and contributed commands, and distinguishes completion from execution. [C02]

A clean implementation opens a temporary filtered list near the composer. Each row contains a short command name and a muted description; the selected row is visibly highlighted. The menu displays only available commands and uses stable matching so selection does not unexpectedly jump on each keystroke. Escape dismisses it without submitting anything. Selecting an action can complete its token into the input for further arguments or invoke a client command, depending on the command definition; these behaviors should be explicit. Enter must not dispatch both a selected command and the surrounding draft.

Model command, harness command and client command are not synonyms. Some commands open local views and need no model turn. Some modify session state on the server. Some expand a skill or a user-defined workflow and intentionally produce a model input. Some must wait for current work to settle. Use a registry with metadata for name, aliases, description, availability, argument behavior, context, dispatch type and whether it is safe while busy. Avoid a giant series of conditional string comparisons spread across input rendering and network code.

### 11.6 Representative command families

The examples below are not an exhaustive or version-pinned command catalog; the public command reference is the source for the complete available set. [C02] Exact equivalents depend on the backend.

| Family | Examples in Claude Code | Interface consequence |
|---|---|---|
| Model controls | `/model`, `/effort`, `/fast` | Picker or immediate setting action; keep draft intact. |
| Context | `/context`, `/compact [instructions]`, `/clear` | Context inspection, explicit compaction, or new/reset conversation state. |
| Session operations | `/resume`, `/rename`, `/fork`, `/bg` | Navigate or change session identity/state; do not confuse with sending text. |
| Review | `/diff`, `/rewind` | Inspect changes or select a supported restore action; distinguish preview from destructive confirmation. |
| Parallel work | `/tasks`, `/agents` | Task inspection or agent configuration; not the same as independent Agent View. |
| Configuration | `/config`, `/status`, `/theme`, `/keybindings`, `/terminal-setup` | Open a focused UI or edit settings; no arbitrary model call. |
| Extension management | `/mcp`, `/permissions`, `/skills`, `/plugins` | Display capabilities, restrictions or installed extensions; show loading/errors. |
| Side question | `/btw` | Separate dismissible response surface, without adding a normal parent-turn exchange. |
| Help and diagnostics | `/help`, `/doctor`, `/usage`, `/copy` | Targeted help, health/usage, or copying output. |

Do not automatically queue a purely local inspector behind a long model turn. Conversely, do not execute a server-side context mutation during active work unless its contract permits it. The command menu should make the available action clear rather than simply list every imaginable string. If an unsupported slash command is typed, report it as unknown or offer an explicit send-as-text action, not silent fallback that might trigger an unintended model request.

### 11.7 Attachments and mentions

Claude documents path mentions with `@`; the supplied S02 shows an image attachment reference. [C01] A frontend should support a small inline attachment list or reference tokens with stable IDs. File autocomplete should show paths relative to the relevant workspace where possible, with enough directory context to disambiguate duplicates. Search completion results should be cancelled or ignored when they are stale. The UI must not read the local client's filesystem for remote path completion unless the user intentionally chooses a local upload.

Attachment preview, removal, clipboard paste and path expansion need their own error states. A missing file should not appear successfully attached. Multi-attachment prompts should preserve order. Avoid large permanently visible previews; most coding tasks need a name or short reference rather than a gallery. If terminal image protocol support exists, use it only in a deliberate preview surface with a fallback for unsupported terminals.

## 12. Footer, status and live motion

### 12.1 Bottom control stack

In S06 the upper status row contains an active goal on the right, followed by a yellow update notice. The title is embedded in the upper composer rule. Under the lower rule are permission mode, an agent navigation hint, shell count and management hint. S10 also has interrupt guidance. These are logically distinct from the live activity row inside the transcript.

Design the footer as a sequence of small semantic spans rather than a status dashboard. A separator such as `·` is sufficient. Each action should be displayed only when meaningful. An idle session with no jobs should not permanently show `0 shells`, `0 agents`, and disabled stop controls. A user-requested second status row can add model, context or server information, but do not force both rows when the user wants minimal presentation.

At narrow width, preserve critical active mode and interruption/approval guidance, then live background state, then model/session metadata if it fits. Abbreviate text with a meaningful ellipsis, wrap only when needed, and hide noncritical tips before reducing the composer to an unusable size. An update notification should not permanently displace task controls. The captures show Claude occasionally leaving a long update line in the narrow view; that is evidence of a tradeoff, not a desirable requirement to copy.

### 12.2 Activity indicator and elapsed time

S05 contains an orange star-like glyph and a whimsical verb, followed by gray elapsed time, output-token metadata and effort. S06–S10 contain quiet past-tense turn records with similar language. A live row tells the user that the agent is working and roughly what its current stage is, without showing a giant progress bar. Most agent tasks do not have a well-defined total duration, so a percentage would be misleading.

Observed wording includes `Zesting…`, `Baked`, `Churned`, `Cogitated` and `Worked`. The public settings reference confirms configurable spinner verbs. [C07] Still screenshots cannot establish exact animation frames, cadence, transition easing, color cycling or how the random verb is chosen. A recreated animation should use an original, consistent low-distraction design rather than present guessed frame timing as Claude's implementation.

A recommended activity row has a small fixed-width animated glyph, short activity label and quiet elapsed clock, optionally a token indicator or stage summary. Keep the animation within a stable cell range. Do not insert or remove whole transcript rows at every animation frame. Use a monotonic clock for duration and wall-clock time for a completed record. Stop animation when idle, disconnected, completed or when reduced motion is configured. A stalled or waiting request deserves a state label, not a spinner that implies work is necessarily advancing.

### 12.3 Motion and rendering policy

The visual effect in the screenshots suggests localized motion: a small busy indicator, an occasional label change, cursor blinking provided by the terminal, and updates to live text. There is no evidence of large panel-opening animations, sliding transcript cards, decorative gradients or animated progress charts. The small jump-to-bottom button may appear/disappear with state, but still images do not establish its animation.

For marg-rs, use restrained animation. A sequence of a few star or line glyphs updated on a modest timer is adequate. A subtle brightness shimmer over the activity label can be optional. Avoid a rapid full-screen pulse, gratuitous animated mascots during normal work, per-character typing effects that delay server text, or animation tied to expensive history re-layout. A terminal renderer can update the affected cells with the usual frame mechanism; it does not need to rebuild every diff and Markdown block on the animation clock. When reduced motion is enabled, a static marker and elapsed clock preserve all information.

The token count must be actual server data or clearly labeled estimation. In particular, a streamed token count is not synonymous with remaining context, total billable tokens or a progress percentage. The screenshot's downward-arrow token label is useful ambient metadata, but the interface should not manufacture a count from character length and label it as authoritative.

### 12.4 Turn completion records

A completed activity marker is a subdued historical separator, e.g. an elapsed duration and completion time, optionally surviving background work. S02, S06 and S07 establish that pattern. It replaces an active animation with static evidence of elapsed work. Use a past-tense verb or neutral `Worked` as appropriate. The turn boundary is server state, not the moment the last token happens to arrive. An interruption should have its own record; an aborted turn should not look like a normal completed turn.

The completion marker should not appear after every short local UI action. If the server cannot provide reliable elapsed duration for resumed history, omit it or label the value unavailable. Use consistent duration formatting across seconds, minutes and hours. Never let a wall-clock adjustment produce a negative duration. A very short assistant message should be visible even if its turn does not merit an elapsed marker.

### 12.5 Custom status line

Claude's documented status line is separately configurable and consumes structured session information, rather than replacing the built-in footer controls. [C08] This is a good conceptual separation for an OpenCode frontend: preserve the minimum controls that make the client operable while allowing a user to add context window, git branch, cost or connection state. A custom status line should have bounded update cost and sanitized output. Do not let it run expensive external commands every frame, block input, or introduce untrusted escape sequences. If a data source is absent, show no value or `unknown`, not zero.

## 13. Other transient surfaces

### 13.1 Permission and question prompts

These are exceptional because the user must act. A compact transcript cannot hide them in a tool count. Place the prompt near the composer or in a focused temporary pane with an unambiguous title, the actual target or requested operation, and choices with their scopes. For an edit request, present the proposed patch; for a shell command, show the exact invocation or make it accessible. The default selection should be safe and visible. Distinguish allow once from allow for session or persisted policy. Do not use color alone to imply a permission choice.

The permission mode indicator in S06 is amber and textual. It establishes the session's currently displayed mode, not proof that every request was allowed. An effective client separates the selected policy from the server's actual approval outcome. When a permission prompt is waiting in another session, the overview should make it discoverable. The user must know whether their input will answer the permission request, compose ordinary text, or dispatch a new session.

Questions from the agent need similarly explicit handling. If the harness supports several questions or multi-select answers, expose a concise selectable form with clear keyboard actions and the ability to enter custom text where supported. Preserve the pre-existing composer draft while the question is active. Do not conflate a question with a permission request: answering the former provides information; approving the latter authorizes an action.

### 13.2 Todo list, plan and goal

A checklist is a compact view of the agent's work plan. Claude documents task-list controls; the captures instead emphasize the goal indicator and ongoing work. [C01] A useful checklist is collapsible and appears only when the agent actually has structured tasks. Each task has a name and a status; one can be active while others are pending. Avoid manufacturing a plan from prose merely to fill a sidebar. The user can inspect it when needed without dedicating permanent screen space to a completed list.

An active goal is a persistent session state separate from the current assistant turn. The capture places a small colored goal indicator above the composer with elapsed time. The goal should have direct inspection and supported control actions. A turn interrupt, pause, goal completion and clearing the goal are different operations. If the underlying OpenCode version or shared core lacks native goal control, the client must not imitate this state with a decorative timer and an unverified boolean.

### 13.3 Context, compaction and usage

S10 shows an explicit compacted-conversation notice, a user `/compact` record and an indented result referencing the detailed summary. The purpose of compaction is to reduce model context while retaining enough information to continue. That is not the same as removing historical transcript content from the UI. Render a chronological compaction boundary and provide the actual summary where retained. Do not silently hide earlier messages or replace the user's full conversation with the model's compacted representation.

A compaction command can accept focus instructions. Show the state of the operation truthfully: requested, running, succeeded, failed, or unknown after disconnect. A request acknowledgment is not proof of context reduction. Do not reset the client token meter to an invented value. A `/context` or usage surface can present the actual context composition, model limit, usage, rate limits and any known caveats, but there is no need to put a permanent full usage chart in the ordinary transcript.

### 13.4 Model, agent and effort selection

Model selection belongs in a small searchable picker or a direct command. Show provider and model identity, availability, recently used entries and applicable variants/effort options. Do not display effort options that the chosen model does not support. Claude documents direct model and mode shortcuts; the screenshots show model/effort in the header. [C01] A multi-provider frontend needs stronger identity handling than Claude's default provider selection: two different providers may expose similar model names, and remote servers can expose different catalogs.

Selection must target the session intended by the user. If the user is configuring defaults for a new session, don't change an attached existing session. A model change should preserve the current draft. The label should reflect the selection that will actually be submitted; if the server rejects or overrides it, show that rather than leave a stale label. Distinguish model selection from changing an agent's permissions or toolset.

## 14. Configuration and discoverability

### 14.1 What the settings interface is for

Claude Code provides a compact personal configuration menu rather than an exhaustive visual editor for every server setting. The documented `/config` and `/status` commands open different tabs of the same interface; configuration choices can also be set directly with a key/value argument. [C10] No supplied screenshot shows these tabs open, so their exact contemporary borders, tab positions and row spacing are not established by the images.

A terminal settings view should favor a vertically navigable list of options and values over a graphical desktop preferences metaphor. Keep categories small and familiar: Appearance, Input, Session defaults, Connections, Permissions and Advanced. A setting row should name the property in human language, show its effective value, and offer a relevant editing control: boolean toggle, choice list, number or editable text. Explain unfamiliar settings in a small contextual description rather than fill the screen with help text. Show the change's scope and whether it requires restarting or reconnecting. Escape returns to the same draft and conversation.

A separate Status view is primarily read-only. It should answer: which server and workspace am I attached to, what model and variant are active, which session and client versions are involved, what permissions apply, what configuration source won, and whether any integrations or connections are unhealthy? The status view should not be just a JSON dump. Conversely, a read-only value should not be visually indistinguishable from an editable setting.

### 14.2 File-backed configuration

Claude distinguishes user preferences (`~/.claude/settings.json`), shared project settings (`.claude/settings.json`), private project settings (`.claude/settings.local.json`), managed policy and separate global configuration/state in `~/.claude.json`. Session-specific flags and environment controls can alter behavior. [C10, C07]

The usual precedence for settings files is managed policy, command-line overrides, local project, shared project and user settings, highest to lowest, subject to key-specific rules and list merging. Do not treat all settings as a single last-write-wins dictionary; particularly, authorization and policy rules can have security-specific merge semantics. The global config/state file is not simply one more universally interchangeable layer. Some integration configuration lives in separate files, such as MCP configuration. Always consult the individual key's documented scope.

The important design lesson is to distinguish what a setting *is* from where it *came from*. A project can specify a default model while the user's settings specify a theme. A temporary choice can apply to the active session without editing project configuration. A managed security policy cannot be overridden by a pretty toggle that changes only local state.

For a new frontend, keep local presentation preferences separate from OpenCode's harness configuration and per-session choices. A local theme does not belong in a remote server's config; a remote project's permissions should not be silently rewritten into a local client preferences file. Shared Sandcat and marg-rs server/runtime settings can use shared types or APIs, while UI-specific appearance and input choices remain owned by each frontend. Don't serialize volatile focus, viewport or animation state into permanent server settings.

Use a schema, validate before persistence, retain existing keys you do not own, and write changes atomically. A corrupted settings file should lead to a clear error and recovery path rather than an indiscriminate reset. Show the file location for advanced users. Never print secrets, provider keys or authentication tokens in `/status` or paste them into diagnostic reports.

### 14.3 Configuration inventory for a practical TUI

The following is a recommended inventory, inspired by the observed interface, Claude's settings reference and the two open-source clients. It is not a claim that Claude exposes every row in its own menu.

| Category | Settings worth exposing | Design constraint |
|---|---|---|
| Appearance | Theme, ANSI/truecolor mode, compact/detailed default, reasoning visibility, diff orientation, scrollbar, animations, spinner verbs | Themes use semantic colors; changing a setting must not reset conversation position. |
| Layout | Wide diff panel default, minimum width, optional second status row, composer cap, overview startup choice | Width-driven temporary hiding is distinct from an explicit preference. |
| Input | Keymap, Vim mode, Enter behavior while busy, newline shortcut, copy/paste behavior, external editor | Detect terminal conflicts; scope shortcuts to their current focus. |
| History | Prompt history, draft recovery, scroll follow, page size, search defaults | Never use a display history limit to delete canonical server history. |
| Session defaults | Agent, provider/model, effort or variant, working directory, permission policy where supported | Apply to new sessions unless specifically editing an existing session. |
| Servers | Local server startup, remote connection list, default server, reconnect and authentication state | Explicit server identity; do not accidentally change all sessions on switching. |
| Notifications | Completion bell, waiting input, background failure, terminal title, update checks | Avoid repetitive notices; do not require motion for awareness. |
| Advanced | MCP, hooks, plugins, custom status line, exports, diagnostic settings | Respect supported backend capabilities and trust boundaries. |

Some of these settings can be changed in a simple picker without a full settings screen. `/theme` should be usable independently, for example. A theme preview may be interactive, but cancelling it should restore the previous effective theme. The user should not need to edit JSON to change a commonly used display option. Conversely, avoid spending months creating complicated widgets for rare settings that advanced users are happy to edit in a file.

### 14.4 Keybindings and contextual dispatch

Claude's keybindings file defines actions in specific contexts and supports changes without restarting. [C06] Context is critical: `Ctrl+E` can move to the end of a line while editing, yet have another meaning in a classic transcript viewer. Arrow keys have different roles in autocomplete, text input, task manager, session picker, diff pane and overview. The same physical key cannot be dispatched indiscriminately to every active component.

A recommended focus stack resolves input from the topmost local context first, then the focused pane, then applicable global actions. Modal dismissal precedes general interruption. A binding may deliberately pass through if it did not handle the event. Define which events are reserved by the terminal, which can be remapped and what alternatives exist on Windows/Linux/macOS. Help text and shortcut hints should be generated from the effective keymap rather than hardcoded separately in twenty components.

For example, a `Ctrl+B` label should appear when a foreground operation is actually eligible for backgrounding. A `↓ to manage` action should appear only when that key can enter task management from the current state. If the user has a multiline draft, its Down key must still be able to reach the next logical line. Choose a separate management shortcut or require the relevant editor boundary rather than stealing normal navigation unexpectedly.

## 15. Comparison with OpenAI Codex CLI

### 15.1 Scope and current implementation

The public Codex comparison is based on `openai/codex`'s `main` branch, in particular its Rust TUI under `codex-rs/tui/src`. This is source inspection, not a controlled side-by-side recording of the same prompt running on all three products. It is useful because Codex's implementation exposes separation between protocol, transcript rendering, composer and temporary views. A moving branch may contain features not yet in a user's installed release.

Codex is a Ratatui/Crossterm application. The current `ChatWidget` source explicitly distinguishes committed history cells and a mutable active cell, and its transcript overlay has a cached live-tail representation. [X01] This is a particularly useful model for marg-rs: a streaming answer or an executing tool group can change without rebuilding all previous turns, while finalized cells can be retained and re-rendered for the available width.

Its architecture should not be mistaken for a guarantee that using Ratatui automatically yields the same experience. Ratatui supplies terminal-oriented drawing primitives, layout and buffers; the application's state, text editor, grouping, rendering caches, selection, command dispatch, networking and session lifecycle are still application responsibilities. Codex has implemented substantial machinery around those primitives.

### 15.2 Transcript grammar

The Codex `history_cell/messages.rs` implementation contains user prompt cells, reasoning cells, assistant Markdown cells and an active streaming tail. It sanitizes user text, retains attachment labels and re-renders consolidated Markdown from source when the available width changes. Completed reasoning may be kept in the expanded transcript while omitted from ordinary scrollback. [X02]

This shares much of Claude's underlying visual restraint: separate user and assistant treatments, no need for a permanently labeled sender card, and a difference between conversational text and operational activity. Codex's source uses a smaller bullet marker for assistant content in some renderers. The exact fill colors and relative visual weight depend on its theme and renderer. Do not transplant Claude's screenshots' colors onto Codex and call that a verified description.

The useful technical distinction is source-backed history rather than preformatted strings. If the application stores only the painted lines, a Markdown table or code block cannot adapt reliably when the terminal changes width. Storing the source and caching the rendering by width allows both a compact view and a detailed/export view to recover the actual content.

### 15.3 Exploration and shell commands

Codex is not an ungrouped command log. Its `exec_cell` modules separate command modeling, compact display, live output, rendering and transcript presentation. The exploration renderer emits an active or completed exploration heading and indented lists of classified read/search/list operations. Consecutive successful reads can combine into one list of filenames; the renderer considers exit outcomes. [X03, X04]

An illustrative comparison:

```text
Claude-style compact:
  Read 3 files, searched for 1 pattern

Codex-style exploration:
• Explored
  └ Read parser.rs, tests.rs, lib.rs
    Search parse_message
```

The Codex-style presentation spends an extra line or two to show *which* files or searches were involved without revealing their full bodies. This can be more useful for verifying the agent is exploring the correct files. Claude's count-first presentation is denser, especially during long exploratory phases. Neither representation is inherently correct for every turn; a useful verbosity control can offer both.

Codex also has bounded exec output rendering and a separate transcript representation, with an omitted-output hint. [X04] A compact error preview or explicit command result can therefore remain visible rather than forcing every command into an indiscriminate count. This is the behavior a Claude-inspired frontend should adopt for exceptions to quiet grouping. Grouping works best when it compresses redundant successful operations but preserves failures and significant actions.

### 15.4 Diffs and review

Codex has a dedicated `diff_render.rs`, separate from ordinary text cells, which is a useful boundary between patch semantics and Markdown. [X05] Its source demonstrates that diff display is application logic with its own rendering constraints, rather than treating a unified patch as ordinary colored console text. Codex also exposes diff-related commands through its command system. [X06]

The Claude screenshots provide a particularly good visual target for inline edits: high contrast in the changed lines, recognizable line numbers, small context ranges and minimal surrounding chrome. Codex's dedicated diff rendering is a useful engineering reference. An OpenCode-based client should implement its own renderer on the same principle, accepting structured or parsed patch data, but use the server's actual capabilities for fetching and attributing changes.

The current Codex app also includes side-pane and sidebar machinery. [X07] It should not be described as permanently restricted to a single column just because earlier versions were best known for their transcript-first presentation. The important comparison is whether optional panes support the current task and whether they disappear gracefully in narrow layouts.

### 15.5 Composer, approvals and slash commands

The Codex bottom pane is an explicit interactive footer surface. It coordinates the composer and other focused views, including requests that need user interaction. The composer implementation is distinct from the overall application; command definitions have a dedicated module. [X08, X09, X06] This is a strong precedent for avoiding an all-purpose controller that handles every key and server event in one file.

The current public source supports contextual interaction, draft/history concerns and pending-input handling. A composer should yield explicit actions to the surrounding session controller rather than make networking calls in its draw routine. Modal actions need a well-defined return path. Approval views must preserve the request identity, not just a boolean indicating that an approval is open.

Codex's expanded transcript shortcut is `Ctrl+T` according to the current ChatWidget source, distinct from Claude's `Ctrl+O`. [X01] Do not mix those shortcuts when building a reference keymap. A user familiar with both programs may value a configurable binding, but default behavior must be internally consistent.

### 15.6 Live status and animation

Codex's `status_indicator_widget.rs` explicitly separates status text, a timer, optional details and an animation frame scheduler. It also supports separately controlled visual effects and a slower timer-only refresh when animation is inactive. [X10] The visible structure is a small status line above the composer rather than an animated copy of the entire conversation.

That is a stronger implementation precedent than trying to reproduce an exact undocumented Claude spinner cadence. A new Ratatui frontend can schedule a redraw only as needed, compute the latest elapsed duration from a monotonic clock and cache static text/diff layouts. The animation scheduler should have no control over networking or tool lifetimes.

### 15.7 Agents and concurrency

The current Codex application source includes modules for agent navigation, agent picking, agent overview, agent status feed, background requests and thread routing. [X07] These modules establish that agent/session management is an active part of the current TUI, not absent from the open-source Codex implementation. The source also exposes structured request/event boundaries between frontend and app-server. This is especially relevant to a separate Margarita client consuming an existing shared OpenCode runtime.

The Claude reference supplies a compelling compact multi-session overview and shell inspector. Codex supplies a useful alternative implementation architecture for representing live execution, retained history, agent navigation and interactive requests. We did not run a live Codex session to validate the current exact agent overview layout or every shortcut, so those details should not be copied from assumptions based on file names alone.

### 15.8 Configuration

Codex uses TOML-backed configuration and dedicated UI modules for configuration persistence, permissions and model selection. Its public CLI guide describes how to use the program and its commands; its source separates local UI preferences from app-server requests and session state. [X07, X11] Codex's config format and permission semantics are not directly reusable for OpenCode; the useful lesson is to keep user preferences, runtime policy and per-thread selection separate.

## 16. Comparison with OpenCode v2's existing OpenTUI client

### 16.1 Version and source layout matter

This comparison targets the current OpenCode v2 source in `anomalyco/opencode`, branch `dev`, where the application is in `packages/tui`. The CLI entry points and current client imports distinguish this from the historical v1 monorepo path. The frontend uses OpenTUI and Solid, with an OpenCode client abstraction. [O02, O03] Do not build a new client against v1 examples simply because they still rank highly in search results.

The useful point of comparing against this TUI is not just visual. It consumes the same family of server functionality Margarita must represent, so it establishes existing concepts and edge cases. It is not proof that the separate shared Sandcat client core currently supports every one of them. That requires a separate audit of the actual shared crates and their target server version.

### 16.2 Existing layout and navigation

OpenCode's current session route has explicit width inputs, sidebar state, prompt muting, terminal-related state and session-specific layout controls. Its separate sidebar includes a title treatment, independent vertical scrolling and plugin-provided content/footer slots. Narrow sidebar behavior is handled separately from wide layout in the session route. [O04, O05]

This makes OpenCode's frontend naturally more workspace-oriented than the ordinary Claude transcript capture. It can allocate an independent sidebar to information which Claude often puts behind a command or a temporary view. The cost is that a permanent sidebar can make the transcript feel narrower and add secondary visual structure. The benefit is that ongoing context and controls can remain accessible when a user actually wants them.

For marg-rs, there is no need to reproduce every default workspace decoration from OpenCode. Keep the wide diff pane useful, and make other persistent surfaces opt-in. Do not remove or conceal functionality just because the default view is minimal; provide direct command and keyboard access.

### 16.3 Current transcript grouping and verbosity

This is the most significant correction to the original brief. OpenCode v2 already has a group projection model in `routes/session/grouping/session.ts`, with activity, reasoning, exploration and instruction groups. It defines low, medium and high verbosity, with low as the source default. The low projection can wrap adjacent tool activity and reasoning in a wider summary; question tools are kept separate. At high verbosity some exploration/instruction groups begin expanded. [O06, O04]

The current code also associates group expansion with session-specific state. This is the kind of data model Margarita needs independently of the precise appearance. It enables the same transcript to produce a compact summary, an expanded group or different detail levels without creating new server messages.

There is an interesting difference from Claude's supplied captures. The very low OpenCode projection may group a broader sequence of tool activity into a single activity summary. Claude's observed visual grammar regularly elevates individual writes and changes even while routine reads remain compact. A Margarita-specific projection can adopt the latter priority: keep writes and edits prominent in the default transcript, while surrounding exploration remains folded. That is a presentation decision, not a change to OpenCode's underlying events.

### 16.4 Typed tool and reasoning rendering

OpenCode's `message-parts.tsx` selects supported tool display types and falls back to a generic representation for unknown tools. It contains a reasoning view, theme/syntax styling integration, session-link handling and inline tool presentation. The session route imports output-collapse utilities. [O07, O04]

These are precedents for a new renderer that classifies tool activity before displaying it. There is no reason to simply dump all tool parts as Markdown, or to use the same panel for a grep result and a permission question. A generic fallback is still necessary for plugin-defined tools; the compact frontend must not crash when it receives a tool it has never seen before.

The exact v2 screen layout of every individual tool renderer was not independently exercised during this research. The comparison therefore does not assert that the current default OpenCode shell, edit or subagent row always uses a specific border/color/line count. Its verified projection and dispatch behavior are more useful than an outdated screenshot of v1.

### 16.5 History mounting, search and scrolling

The session route imports history prepend, transcript anchor, message navigation, find, grouping and mount-budget helpers. The inspected source includes a 40-row tail mounting budget and 60-row backfill chunk, with comments explaining that the budget counts projected entries rather than raw source lines. It also associates saved scroll anchors with session tabs. [O04]

This is concrete evidence that upstream v2 is already addressing long-history rendering. It would be inaccurate to claim that the current implementation simply renders an entire unbounded transcript with no mitigation. It also illustrates why bounded work must be based on rendered structure, not an arbitrary message count: a single enormous tool output may cost more than fifty short conversational rows.

For Ratatui, do not mechanically copy the exact 40/60 values. Ratatui and OpenTUI have different rendering and component lifecycles. The reusable idea is to project a stable logical history, cache layout, measure or index heights, render the visible range with sensible surrounding context, and preserve the user's anchor when older records arrive. Test both thousands of short entries and a handful of extremely long tool outputs.

### 16.6 Prompt behavior and background tools

The current OpenCode CLI docs specify steer-on-Enter during work and a leader sequence for queueing. The prompt source contains separate prompt submission and queue commands, pending queue management, draft stash/restore integration, autocomplete, image attachment handling and a background-blocking-tools action. [O01, O08] The session route also exposes operations for undoing or steering pending prompts. [O04]

Consequently, a new Margarita client is not inventing queueing and backgrounding as concepts that do not exist upstream. It needs to consume the actual v2 interfaces, reconcile their results and choose a user-friendly local keymap. Existing Margarita's configurable queue/steer convention is a valid choice; users should never need to guess which operation Enter will perform in the current configuration.

The current OpenCode keybind reference includes categories for sessions, prompt controls, diff viewing, terminal interaction and plugin commands. It documents bindings in `cli.json`, including leader sequences and disabling/rebinding actions. [O09] Do not confuse this with the old v1 keymap names or assume Claude shortcuts are server-level OpenCode commands.

### 16.7 Server/configuration separation

OpenCode v2 has a distinct harness configuration reference and CLI-specific interaction settings. [O10, O09] OpenCode's ability to act as a server and support multiple frontends is precisely why a reusable client core is valuable. The TUI should not need to implement model-provider logic, filesystem mutation, server-side permission policy, actual compaction or agent execution itself.

The frontend's responsibilities are to display the canonical state, preserve local drafts and preferences, and dispatch typed actions. If the OpenCode client or shared Sandcat core does not expose a particular capability, add or repair the shared capability rather than implement a parallel ad hoc HTTP client in marg-rs. In particular, background shells and subagent threads must be supported as actual server/runtime concepts; their UI should not invent lifecycles from strings found in assistant messages.

## 17. Comparative interaction summary

This table describes verified tendencies and implementation evidence, not a scorecard or a performance benchmark. Some features vary between classic/fullscreen rendering, flags, versions and user preferences.

| Area | Claude Code (captures + docs) | Codex CLI (Rust source) | OpenCode v2 (OpenTUI source) |
|---|---|---|---|
| Main surface | Quiet conversation column; optional wide diff pane | History-cell conversation with active mutable tail; optional workspace surfaces | Session route with configurable sidebar, prompt, grouped transcript and terminal-related surfaces |
| User prompt | Gray role band with chevron; hanging wrapping | Dedicated prompt cell with attachment-aware wrapping | Typed message/part presentation and dedicated prompt component |
| Assistant response | Small bullet; plain terminal background | Agent message/Markdown cells, consolidated source | Separate text and reasoning parts |
| Routine activity | Count-first mixed summaries | Classified exploration headings and concise target lists | Nested activity/exploration/instruction/reasoning groups |
| Mutation | Prominent inline write and update preview in captures | Dedicated diff and tool render machinery | Typed write/edit/patch tool display selection; verbosity affects grouping |
| Detailed transcript | `Ctrl+O`; classic/fullscreen differences | `Ctrl+T` overlay from committed cells and live tail | Per-group disclosure, verbosity, reasoning modes and search machinery |
| Background work | Compact count, task inspector, event on completion | Execution-cell lifecycle, background status and thread/agent machinery | Background-blocking-tools action, terminal/session controls |
| Child agents | Separate delegated context and task view | Agent navigation/status/overview modules | Subagent display type and session-link integration |
| Independent sessions | Dedicated responsive Agent View | Current app includes agent overview and thread/session routing | Sessions and session tabs with saved local state |
| Composer | Rule-bounded; minimal conditional footer | Explicit bottom-pane and separate composer | OpenTUI prompt, completion, history, attachment and draft components |
| Queueing | Queued text may enter current turn at tool boundaries | Separate interaction/turn handling; consult active version for specific shortcuts | Steer default while busy; explicit queue action documented |
| Animation | Small animated activity language; elapsed stamps | Separate activity row, shimmer and frame scheduler | Spinner/animation primitives and configurable title shimmer |
| Configuration | Curated config/status view, scoped JSON and keymap | TOML-backed configuration and config UI modules | Harness config plus CLI configuration/keybindings |
| Strength to retain | Attention hierarchy and dense normal workflow | Source-backed cells, focused components, explicit rendering and protocol boundaries | Existing v2 capabilities, grouping projection, server-aware session and input handling |

The major takeaway is that these are not three fundamentally different visual paradigms. All three have converged to some degree on a conversation with separately rendered tool activity, a dedicated editor and optional auxiliary views. Claude's particularly effective contribution in the supplied examples is the *default weighting*: prose and edits remain readable, routine operations occupy very little space, and parallel work surfaces only when it matters. Codex and OpenCode provide important engineering examples for realizing that weighting without building an unreliable display layer.

## 18. A concrete presentation contract for a Claude-inspired Margarita

This section distills the reference into implementable rules. It is intentionally a design contract rather than a claim that the current marg-rs or Sandcat tree already implements them.

### 18.1 Default surface

- One chronological transcript; no per-message rectangles for ordinary assistant text.
- Small historical startup header with original Margarita identity and concise connection/model/project metadata.
- Distinct user bands, assistant hanging indent, compact tool summaries, inline changes and subdued completion stamps.
- A wide review pane by default when fullscreen and usable, with an explicit toggle and narrow fallback.
- A pinned growing composer, optional queued-entry list and context-sensitive bottom controls.
- No mandatory permanently visible agent tree, todo list, usage chart, shell console or settings sidebar.

### 18.2 Event-to-display contract

Use stable source events and a derived presentation projection. At a conceptual level:

```text
Canonical server state / retained history
    -> session-specific transcript records
    -> compact or detailed grouping projection
    -> width-aware styled row layout
    -> visible viewport + transient input/control surfaces
```

The projection may reorder only when representing a server-authoritative ordering or explicitly grouping adjacent activity; it must not invent new chronology. A tool start and tool finish update the same invocation. An assistant stream is a growing text record until finalized. A background completion is a separate lifecycle event. A permission request is an interactive record, not just a transcript string. A compaction boundary is a historical record rather than a destructive truncation of display history.

Use separate local state for focus, drafts, disclosure preferences, scroll anchors and pane visibility. Persist only the local properties that should survive restart. Reconcile server state after reconnect, preserving local unsent content and distinguishing unknown outcomes from failed outcomes.

Avoid cloning the entire history or processing every session's full text for every token, keypress or timer tick. Do not keep raw JSON, decoded data, rendered Markdown and multiple full flattened copies of the same transcript indefinitely without a retention policy. Avoid building all tool views every frame just to hide most of them. Stable identities and render revisions make incremental updates tractable.

### 18.3 Component ownership

A reasonable decomposition for a Rust frontend would include a transcript projection, transcript layout/cache, Markdown renderer, tool summaries, patch renderer, scroll/selection controller, composer, slash-command registry, overlay manager, shell inspector, subagent navigation, session overview, diff review, theme and settings modules. The modules need narrowly defined interfaces and should be independently testable. The application-level controller owns coordination and focus, not every detail of every widget.

The shared OpenCode client core should own transport, server identity, session identity, canonical event ordering, request lifecycle, background jobs, pending input, permissions, server-backed history and reconnection semantics to the extent it supports those concepts. The TUI should consume those interfaces rather than parse terminal output from the existing OpenCode UI. The client core should not depend on Ratatui, and the TUI renderer should not know HTTP endpoint URLs. The exact crate and API names require inspection of the current project tree; they are deliberately not invented here.

### 18.4 Critical interaction guarantees

| Situation | Expected user experience |
|---|---|
| Assistant is streaming while user writes | Composer remains responsive and exact draft preserved. |
| User scrolls up during a large tool output | View stays anchored; unread/jump control appears. |
| User switches to a second active session | First session continues according to server state; drafts and anchors stay separate. |
| Background shell completes while its inspector is open | Inspector updates in place, exit state visible, no forced navigation. |
| Child requests permission | Parent or overview indicates the correct waiting child, response routed by request identity. |
| Server disconnects after a send | Pending/unknown state displayed; no blind duplicate send or lost draft. |
| Narrow resize with diff open | Diff pane hides or becomes temporary view, conversation and composer remain usable. |
| Detailed view opened from folded tool group | Related raw records available without changing server state. |
| Context compacts | Boundary visible; earlier retained conversation remains inspectable. |
| Cancelled or failed command | Explicit outcome, retrievable diagnostics, no fake success count. |
| Theme changes | Existing content re-styled, no transcript reset. |
| Unknown tool type | Safe generic display with identity, status and available details. |

### 18.5 What not to imitate

Do not duplicate the terracotta mascot, whimsical wording or exact color palette merely to imitate the brand. They are not what makes the underlying interaction reliable. Do not reproduce clipping from the screenshots as a design objective. Some captures have truncated long command paths and notices; the goal is to preserve access to the full data while keeping the compact representation useful.

Do not treat a single-column layout as a rule that forbids every panel. A useful diff pane in a large terminal is consistent with the current Claude documentation. Do not collapse every tool result into one count; permission requests, meaningful errors and actual changes need attention. Do not use green dots as a substitute for confirmed execution state. Do not present a throbber as proof of network progress, a context limit as a percentage of the current task, or an estimated clock as an actual model-reported metric.

Do not build all of the above as one enormous controller or a hierarchy of generic “card” components. The interface has a limited set of deliberately different row types. Use that small visual grammar, allow each row type to render its own semantics, and compose them through a common history/view model.

## 19. Manual acceptance scenarios

A meaningful visual evaluation must involve actual normal work. A perfectly rendered startup screen says almost nothing about whether an agent TUI is pleasant over four hours. The following scenarios are recommended acceptance cases, derived from the supplied captures and the documented interaction model.

1. **Ordinary exploration.** Start a session, make a request that triggers ten reads/searches and three short commands, then receive a two-paragraph response. The normal transcript should be compact, readable and ordered. Every operation must remain recoverable in detail. No duplicate counts or artificial blank gaps.
2. **Mutation followed by a build.** Create a large source file, edit several lines in another file and start a build. Check that new file preview and historical patch have distinct meaningful headers, line counts and truncation. The review pane must identify the comparison basis. A later edit must not mutate historical diffs.
3. **Background shell.** Background a long-running test, inspect the live output, close the inspector, send a new instruction and reopen it. When the test finishes, confirm that its exit event appears exactly once and its detail remains readable. Repeat with failed and user-stopped processes.
4. **Child agent.** Launch multiple child agents, inspect one, return to the parent and respond to a child permission request. The parent should not be flooded with child reads. Parent and child draft/context/working-directory identities must stay distinct. Confirm inspection of completed child output.
5. **Overview.** Have several projects with active, completed, failed and waiting sessions on different servers. Navigate while statuses change. Selection follows session identity rather than row index. Peek a question, reply, attach, detach, and dispatch a new task from the overview without mistakenly sending to an existing session.
6. **Narrowing and shortening.** Resize through wide, medium and very narrow terminal dimensions with a diff panel, long prompt and pending task. Optional columns disappear before primary content becomes useless. The draft survives; no negative widths, broken glyphs or lost actions.
7. **Long-session navigation.** Read older history while new messages, shell completions and diagnostic events arrive. Expand and collapse a group above the viewport, jump to the newest content, then search for an earlier code identifier. Check that the anchor stays meaningful and that a small new assistant message always becomes visible.
8. **Editing and queueing.** Paste multiline text and images, change model/agent, enter and cancel a slash menu, recall history, queue a prompt, cancel or steer it and inspect the server outcome. Text and attachments must not vanish or be submitted twice. Local commands must not accidentally be sent as model text.
9. **Reconnect.** Simulate disconnect during a streamed answer, queued prompt and shell operation. Reconnect without reissuing an uncertain action blindly. Preserve unsent drafts, reconcile canonical history, and accurately label unknown data.
10. **Theme and terminal interoperability.** Repeat basic tasks with light/dark themes, reduced motion, truecolor/limited-color terminals, Windows Terminal, SSH or tmux where applicable, Unicode filenames and wide/combining characters. Test copy, selection and external editor return. The interface must remain intelligible without its preferred font or exact colors.

These are behavior and quality gates, not synthetic frame-rate targets. Instrumentation can help diagnose a poor result, but passing a benchmark does not establish that a four-hour work session feels correct.

## 20. Sources and scope limits

Primary references were consulted on 28 November 2026. Links point to public documentation or moving source branches. The source paths and named implementation structures are included to make the comparisons independently checkable. This research did not build or execute any of the three applications, capture new screenshots, pin a specific commit SHA for the moving Codex/OpenCode source branches, measure pixel colors or animation timing, or audit Sandcat's current client-core implementation. The supplied screenshots are the authoritative visual baseline for Claude Code's observed presentation. Exact contemporary appearances of unpictured dialogs and child-agent detail views are not asserted; recommended layouts are identified as such. The source for OpenCode's `group-view.tsx` could not be retrieved; grouping behavior was verified via the session route and grouping projection instead. No v1 OpenCode source was used as evidence for the v2 comparison.

### Supplied material

- **S01–S10:** ten user-provided PNG screenshots, indexed in section 1.
- **B01:** user-provided `claude-code.txt`, 112 lines; sections on layout, transcript grammar, progressive disclosure, shells, subagents and configuration. Used as a starting description and checked against the sources below.

### Claude Code documentation

- **C01:** [Interactive mode](https://code.claude.com/docs/en/interactive-mode) — input, transcript viewer, queueing, background shells, diff dialog and side panel, task list.
- **C02:** [Commands](https://code.claude.com/docs/en/commands) — discovery, arguments, command dispatch and available commands.
- **C03:** [Terminal configuration](https://code.claude.com/docs/en/terminal-config) — rendering and terminal key/compatibility considerations.
- **C04:** [Create custom subagents](https://code.claude.com/docs/en/sub-agents) — scope, permissions, context, background/foreground operation and completed subagent handling.
- **C05:** [Manage multiple agents with Agent View](https://code.claude.com/docs/en/agent-view) — independent sessions, grouped overview, dispatch, attachment, filtering and hosting.
- **C06:** [Customize keyboard shortcuts](https://code.claude.com/docs/en/keybindings) — contexts, action bindings, keymap configuration and terminal conflicts.
- **C07:** [All settings](https://code.claude.com/docs/en/settings-reference) — individual configuration keys, scope and spinner customization.
- **C08:** [Customize your status line](https://code.claude.com/docs/en/statusline) — custom status output and its separation from built-in footer controls.
- **C09:** [Troubleshooting](https://code.claude.com/docs/en/troubleshooting) — fullscreen scroll behavior, large rendered content, copying and terminal integration.
- **C10:** [Settings files and precedence](https://code.claude.com/docs/en/settings) — configuration layers, config/status interaction and precedence.
- **C13:** [Tools reference](https://code.claude.com/docs/en/tools-reference) — shell execution, output retention, background behavior and agent tool semantics.

### OpenAI Codex CLI source and documentation

- **X01:** [`codex-rs/tui/src/chatwidget.rs`](https://github.com/openai/codex/blob/main/codex-rs/tui/src/chatwidget.rs) — module-level description of committed `HistoryCell`s, mutable `active_cell`, `Ctrl+T` transcript overlay and live tail.
- **X02:** [`history_cell/messages.rs`](https://github.com/openai/codex/blob/main/codex-rs/tui/src/history_cell/messages.rs) — `UserHistoryCell`, `AgentMarkdownCell`, `StreamingAgentTailCell`, reasoning retention, wrapping and sanitization.
- **X03:** [`exec_cell/mod.rs`](https://github.com/openai/codex/blob/main/codex-rs/tui/src/exec_cell/mod.rs) and [`exec_cell/model.rs`](https://github.com/openai/codex/blob/main/codex-rs/tui/src/exec_cell/model.rs) — execution model and modular boundaries.
- **X04:** [`exec_cell/render.rs`](https://github.com/openai/codex/blob/main/codex-rs/tui/src/exec_cell/render.rs) — `exploring_display_lines`, bounded output, active/completed presentation.
- **X05:** [`diff_render.rs`](https://github.com/openai/codex/blob/main/codex-rs/tui/src/diff_render.rs) — dedicated patch/diff rendering.
- **X06:** [`slash_command.rs`](https://github.com/openai/codex/blob/main/codex-rs/tui/src/slash_command.rs) — command definitions.
- **X07:** [`app.rs`](https://github.com/openai/codex/blob/main/codex-rs/tui/src/app.rs) — app-server integration, thread routing, agent overview/navigation, config and optional pane module declarations.
- **X08:** [`bottom_pane/mod.rs`](https://github.com/openai/codex/blob/main/codex-rs/tui/src/bottom_pane/mod.rs) — interactive footer and views.
- **X09:** [`bottom_pane/chat_composer.rs`](https://github.com/openai/codex/blob/main/codex-rs/tui/src/bottom_pane/chat_composer.rs) — composer implementation.
- **X10:** [`status_indicator_widget.rs`](https://github.com/openai/codex/blob/main/codex-rs/tui/src/status_indicator_widget.rs) — timer, activity effects and scheduled redraws.
- **X11:** [Codex CLI documentation](https://learn.chatgpt.com/docs/codex/cli) — public CLI interaction reference.

### OpenCode v2 source and documentation

- **O01:** [TUI documentation](https://opencode.ai/docs/cli/tui/) — current v2 input, session, shell and queue/steer conventions.
- **O02:** [`packages/tui/src/app.tsx`](https://github.com/anomalyco/opencode/blob/dev/packages/tui/src/app.tsx) — OpenTUI/Solid application and current client imports.
- **O03:** [`packages/opencode/src/cli/cmd/tui.ts`](https://github.com/anomalyco/opencode/blob/dev/packages/opencode/src/cli/cmd/tui.ts) — current TUI entry point.
- **O04:** [`packages/tui/src/routes/session/index.tsx`](https://github.com/anomalyco/opencode/blob/dev/packages/tui/src/routes/session/index.tsx) — `Session`, group expansion policy, layout, history mounting/backfill, anchors, pending prompts, collapse and find helpers.
- **O05:** [`packages/tui/src/routes/session/sidebar.tsx`](https://github.com/anomalyco/opencode/blob/dev/packages/tui/src/routes/session/sidebar.tsx) — sidebar title, scrolling, theme and plugin slots.
- **O06:** [`packages/tui/src/routes/session/grouping/session.ts`](https://github.com/anomalyco/opencode/blob/dev/packages/tui/src/routes/session/grouping/session.ts) — `GroupKind`, `Verbosity`, `defaultVerbosity`, `partPath`, `projectEntries`, grouping and boundary completion.
- **O07:** [`packages/tui/src/routes/session/message-parts.tsx`](https://github.com/anomalyco/opencode/blob/dev/packages/tui/src/routes/session/message-parts.tsx) — `toolDisplay`, `ReasoningPart`, supported tool names and generic fallback.
- **O08:** [`packages/tui/src/component/prompt/index.tsx`](https://github.com/anomalyco/opencode/blob/dev/packages/tui/src/component/prompt/index.tsx) — prompt submit/queue commands, background-blocking-tools action, autocomplete, attachments, drafts and keymap layers.
- **O09:** [OpenCode v2 keybinds](https://opencode.ai/docs/cli/keybinds/) — `cli.json`, context-specific bindings and available command categories.
- **O10:** [OpenCode v2 configuration](https://opencode.ai/docs/config/) — harness configuration and v1 migration navigation.
