# Chunked transcript rows in Margarita

`docs/chunked-row.md` records the shared-core change that replaced the flat
`Arc<[Arc<TranscriptItem>]>` transcript with `projection::TranscriptRows`.
Margarita migrated in `77b8ac3`; this note maps each required site to the
current code so the contract does not silently regress.

## Field and snapshot

- `transcript::TranscriptView` stores `items: TranscriptRows`
  (`src/transcript.rs`). A published snapshot is consumed by cloning the
  handle (`conversation.items.clone()`), which is one `Arc` clone, not a row
  copy. The empty fallback is `TranscriptRows::new()`.
- `len`, indexing, `iter`, reverse iteration and `is_empty` keep their previous
  meanings; iteration still yields `&Arc<TranscriptItem>` with the same
  identity, order and content revision.
- Construction from a `Vec<Arc<TranscriptItem>>` uses the `From` implementation
  in tests and fixtures. Production snapshots are never rebuilt from rows.

## Sites that needed a genuine slice

`TranscriptRows` deliberately has no `Deref`, `as_ref` or range indexing. The
remaining flat conversions are all outside a render path and carry a comment:

| Site | Operation | Why the allocation is acceptable |
|---|---|---|
| `transcript.rs` `find_next` | `search_transcript(&self.items.to_vec(), query)` | Runs when the query changes, not per frame. |
| `app/shell/operations.rs` `copy_last_response` | `copy_candidates(&active.items.to_vec(), …)` | Explicit copy action; the result already allocates. |
| `app/shell/operations.rs` `steps_from_last_response` | `copy_candidates(&active.items.to_vec(), …)` | Plan proposal is user-triggered; the result already allocates. |
| `app/shell/operations.rs` `open_rewind` | `active.items.to_vec()` | User-triggered picker boundary collection. |
| `app/shell/open.rs` draft recovery | `active.items.to_vec()` | One-shot recovery decision at startup/reconnect. |

`nearest_row` takes `&TranscriptRows` and iterates it, so anchor restoration
does not flatten the transcript. `running_activity` in `app/shell/draw.rs` takes
`&TranscriptRows`; the draw path only iterates.

## Rules checked

- No client-side re-wrapping of chunks and no rebuild of a flat `Arc` slice.
- No `to_vec()` on a render path; `app/shell/draw.rs` uses `iter()`/indexing.
- No `Arc::ptr_eq` on row lists. Revision identity is `TranscriptRows::same`,
  which clients do not need for ordinary snapshot application.
- No helper assumes a slice; the five sites above are the only flat copies.
- `TranscriptRows` is `Clone + Debug + Default + Send + Sync`, so no client-side
  synchronization was added.

## Evidence

- `77b8ac3` migrated the field, draw helper, search, anchor restoration, copy
  paths and rewind picker.
- `cargo test --locked transcript::` passes 27 transcript tests, including the
  long-transcript bounded-cache and resize-anchor tests, and
  `applying_a_snapshot_keeps_the_published_chunked_revision` fails if a snapshot
  is flattened and rebuilt instead of cloned as one revision.
- The release performance run records draw p50 142.2 µs / p95 197.7 µs at
  200 rows (`docs/opencode-performance.md`); the draw path does not flatten the
  row list.
