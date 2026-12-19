# Margarita implementation package

This package turns the audit "Margarita audit: stability and reference-interface
gap" into work an implementer can pick up task by task. It has three
workstreams:

| Document | Workstream | Runs | Repository |
| --- | --- | --- | --- |
| `A-openclient.md` | A: add and repair OpenClient | First phase, in parallel with B | `estyseesghosts/openclient` |
| `B-margarita-functional.md` | B: fix Margarita's functional deficiencies | First phase, in parallel with A | `estyseesghosts/margarita` |
| `C1-ui-foundations.md` | C: UI refinement, part 1: theme, primitives, overlay slot | After A and B | `estyseesghosts/margarita` |
| `C2-ui-transcript.md` | C: UI refinement, part 2: everything inside the transcript | After C1 | `estyseesghosts/margarita` |
| `C3-ui-chrome.md` | C: UI refinement, part 3: composer, footer, agent list, menus, dialogs | After C1; may run beside C2 | `estyseesghosts/margarita` |

Every line reference in these documents is pinned to:

- Margarita at commit `80b019c` ("build: pin OpenClient revision").
- OpenClient at revision `b91dade34fa73c393a3fb71cbf916371df780493` (the
  revision Margarita's `Cargo.toml` pins).

Line numbers drift as soon as anything lands. Each reference also names the
function or constant, so search for the name if the line has moved.

## The owner's decisions

These were decided by the project owner. They are not open for
reinterpretation in any task.

1. **Supported platforms are Windows and Linux.** macOS is out of scope. Every
   keyboard and terminal fix must work in Windows Terminal and in common Linux
   terminals (GNOME Terminal, Konsole, Alacritty, kitty, WezTerm, and inside
   tmux).
2. **Keep the four-segment orbit throbber.** The spinner glyphs stay
   `◜ ◝ ◞ ◟` from `src/throbber.rs` (`ORBIT_FRAMES`, line 26). Do not replace
   them with an asterisk, a star, a sparkle or any other product's brand
   symbol. Do not change the frame count.
3. **No `▶▶` glyph in the footer.** The footer leads with the agent name as
   plain text.
4. **Keep model and cost in the footer.** Token counts move out of the footer
   to `/usage`.
   (Superseded 2026-12-19: the owner later ruled that token spend stays in
   the footer as width-tiered usage segments, and `/usage` keeps the full
   breakdown. Kept as history.)
5. **Keep Margarita's own identity.** The ASCII cat, the greetings and the verb
   list stay. Borrow the reference's layout, spacing, glyph grammar for rows
   (`●`, `└`, `⎿`, `❯`), and colour roles. Never copy another product's
   mascot, name, wording or brand colour values.
6. **The visual reference is the TUI interface report** (`01-ui-recreation-spec.md`
   and `02-ui-behaviour-and-interactions.md`) as modified by decisions 1-5.
   It replaces the old TypeScript Margarita as the visual reference. Task C1-00
   writes this into the repository's own plan.

## Order of work

```text
Phase 1 (parallel)                       Phase 2 (after phase 1 is merged)
--------------------------------------   ------------------------------------------
A  OpenClient: A1..A9  --pin bump-->  ┐
                                      ├─>  C1 foundations ─┬─> C2 transcript
B  Margarita functional: B0..B20  ────┘                    └─> C3 chrome
```

- A and B do not block each other. B only uses what OpenClient already
  offers at `b91dade`. Where a B task would benefit from an A change, the
  task says so and gives the interim behaviour.
- C starts only after B is merged and Margarita pins an OpenClient revision
  that contains A1-A8 (task A9). Several C tasks read fields that A adds.
- Inside C, C1 must land first: C2 and C3 both use its theme tokens,
  primitives and overlay slot. C2 and C3 touch different files and can run
  side by side.

## Task format

Every task has the same sections:

- **Why**: the deficiency, with the source location that proves it.
- **Instructions**: numbered steps. Follow them in order.
- **Deliverables**: what must exist when the task is done.
- **Avoid**: things that look reasonable but are wrong here.
- **Regression traps**: existing behaviour that this change can break, and
  how to notice.
- **Verify**: the tests and checks that prove it.

Task IDs are stable (`A3`, `B7`, `C2-05`). Use them in commit messages and in
`docs/ui-migration-progress.md`.

## Rules that apply to every task

These come from the repositories' own `AGENTS.md`, `CLAUDE.md`,
`CODE-STYLE.md` and `PROJECT-RULES.md`. Read those files first.

1. **One task, one focused commit series.** Do not mix tasks in a commit. Use
   the repository's configured git identity; do not add agent attribution.
2. **Run the full verification set before you call a task done.**

   ```sh
   cargo fmt --all -- --check
   cargo clippy --workspace --all-targets --locked -- -D warnings
   cargo test --workspace --locked
   ```

   On Linux, Margarita and OpenClient pin Rust 1.98.1 in
   `rust-toolchain.toml`. Install that toolchain; do not lower `rust-version`.
3. **Never start, stop or reconfigure the user's OpenCode or Codex service.**
   Use the fake server (`fake-opencode`) in tests. Live tests are opt-in with
   `MARGARITA_LIVE=1`.
4. **UI changes need the owner's sign-off before merge.** `CLAUDE.md` says
   agents never ship UI without confirming with the user. For every task in
   C1-C3, and for any B task that changes what is painted, attach the
   `TestBackend` captures described in its Verify section to the pull request
   and wait for approval.
5. **Never invent a figure.** Margarita's plan (contract 4) forbids showing a
   number the server did not report. If a value is missing, show nothing or
   an explicit "unknown", never zero or a guess. Several tasks below repeat
   this where it matters.
6. **Never write a colour literal outside `src/theme.rs`** once C1-01 has
   landed. Before C1-01 lands (workstream B), do not add new colour literals
   at all: reuse the existing constants in `src/theme.rs`.
7. **Keep both modes working.** Every transcript change must be checked in
   Compact and in Detailed (Ctrl+O) mode.
8. **Test at the size matrix.** Margarita already captures 40x12, 60x18,
   80x24, 100x30, 120x35 and 160x48
   (`baseline_captures_cover_the_target_size_matrix`, `src/app/draw.rs:1464`).
   Every layout task adds its own assertions at these sizes.

## How to write a TestBackend capture

Most Verify sections ask for one. The pattern already used in
`src/app/draw.rs` tests is:

```rust
let mut terminal = ratatui::Terminal::new(ratatui::backend::TestBackend::new(80, 24))
    .expect("test backend");
terminal.draw(|frame| app.render(frame)).expect("render");
let buffer = terminal.backend().buffer().clone();
// Read one painted row as text:
let row = |y: u16| (0..buffer.area.width)
    .map(|x| buffer[(x, y)].symbol())
    .collect::<String>();
assert_eq!(row(22).trim_end(), "expected text");
// Read a cell's colour:
assert_eq!(buffer[(2, 22)].fg, crate::theme::TEXT);
```

For a PR, also print every row of the buffer at 80x24 and 120x35 and paste the
text into the description, so the owner can review the layout without running
anything.

## Glossary

- **Transcript**: the scrolling conversation (`TranscriptView`,
  `src/transcript.rs`).
- **Composer**: the prompt input between two horizontal rules
  (`render_conversation`, `src/app/draw.rs:786`).
- **Footer**: the single status row under the composer (`render_footer`,
  `src/app/draw.rs:393`).
- **Route**: Margarita's current screen (`enum Route`, `src/app.rs:74`).
- **Overlay slot**: the bottom pane that C1-05 introduces, which replaces the
  composer and footer while a menu or dialog is open and pushes the transcript
  up.
- **Reference**: the TUI interface report, with the owner's decisions applied.
