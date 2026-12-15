# Canonical marg-rs fixture corpus

This directory is the single canonical source for the deterministic
conversations used by the migration plan (Task 00). It is versioned and
byte-stabilised; do not hand-edit expected outcomes to make a test pass.

## Files

- `corpus.json` — 17 versioned cases, the baseline revisions they were captured
  against, the target size matrix, and the expected semantic markers.
- `defects.md` — the regression ledger: case, reference behaviour, actual
  behaviour, source, owning test, severity and task id.

## Version / integrity

- Schema: `margarita.fixture-corpus.v1`.
- Sandcat baseline: `1d3d1860282d81fb8e9eb2d3e1d6cebc4f66844f`.
- TypeScript reference: `fe212134632c198b65c69b723a318c6e42823b9b`.
- FNV-1a-64 of the raw bytes and the byte length are pinned in
  `tests/corpus.rs`. Any deliberate corpus change must review and update both.
- `tests/corpus.rs` also re-parses the file from disk and compares its
  normalised `cases` against the compiled-in copy, so identical bytes always
  produce equivalent canonical cases.

## Generator rules

A case's `items` array contains item specs. A spec may use:

```json
{ "repeat": 20, "of": { "kind": "AssistantText", "body": "short {index}" } }
```

`{index}` is replaced with a zero-padded two-digit index. Generators own their
own indices: a nested `repeat` is not substituted by its parent. Generation is
capped at 10,000 entries, and a repeat over the cap fails the loader loudly
rather than rendering a shorter transcript than the case describes. An item
spec may also carry `server` (the loader qualifies the item under that named
server while keeping the shared upstream id), `location` and `stale` (both
carried into the row heading), or, on a `Compaction` item,
`since_compaction_tokens` (the post-reset context figure reported in the
conversation usage). Unknown item kinds and statuses are loader errors, not
defaults.

## Mapping from fixture to Rust

`src/test_support.rs` loads the same `corpus.json` via `include_str!`, expands
the generators into `projection::TranscriptItem`s and captures real
`ratatui::backend::TestBackend` buffers through `TranscriptView::render`.

- `expected.compact` markers are asserted against the 120x35 Compact buffer.
- `expected.detailed` markers are asserted against the 120x35 Detailed buffer.
- `expected.absent` markers must appear in neither.
- `expected.max_rows` bounds the laid-out lines of the largest single
  presentation row at every size in the matrix, counted before viewport
  clipping; in Detailed listings it applies per child, since Detailed shows
  every child on purpose. This is what catches a 400-edit patch painting
  unbounded in Compact or a payload wrapping into hundreds of rows.

The captured strings are reconstructed from painted cells, not mock text. Wide
grapheme continuation cells are skipped so goldens do not gain phantom spaces.

## Size matrix

`40x12`, `60x18`, `80x24`, `100x30`, `120x35`, `160x48`. Every case is rendered
in both Compact and Detailed at every size. A size must not panic and must not
exceed its painted-row budget.

## Regenerating evidence

Do not regenerate goldens without a reviewed source or semantic change. When a
change is reviewed:

1. Update `expected` markers in `corpus.json` to match the new semantics.
2. Recompute the byte length and FNV-1a-64 digest and update `tests/corpus.rs`.
3. Run `cargo test --locked --target x86_64-pc-windows-gnu` from `margarita/`.
4. Record the reason in `defects.md` with the owning task and commit SHA.

The normal target is deliberately avoided while the user is running Margarita:
`target\\debug\\margarita.exe` is locked by their live process. The
target-qualified path links a separate binary and never replaces it. One
qualification matters: the Amaretto fake-daemon tests bind a Unix socket
and compile to zero tests on Windows, so a green Windows run covers the
corpus and transcript fixtures but says nothing about the Amaretto paths
(audit finding #77, also recorded in `docs/opencode-parity.md`).
