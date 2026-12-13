# Margarita responsiveness measurements

These are measurements from the fake OpenCode fixture, not live-service
claims. They were recorded on the Windows host with both the debug test profile
and the release test profile.

- Recorded: 2026-12-03
- Host: Windows (`win32`)
- Terminal: 120×36 in-memory `TestBackend`
- Draw fixture: `FakeConfig::long(300)` (200 projected transcript rows)
- Session-switch fixture: `FakeConfig::long(60)` plus a second session
  (120 projected transcript rows)

## Draw and keyboard latency

Reproduce with:

```sh
cargo test --bin marg measure_long_session_draw_latency -- --ignored --nocapture
cargo test --release --bin marg measure_long_session_draw_latency -- --ignored --nocapture
```

| Path | Debug p50 | Debug p95 | Release p50 | Release p95 |
|---|---|---|---|---|
| Full frame render (200 rows) | 1.487 ms | 2.177 ms | 134.5 µs | 174.7 µs |
| One composer edit key (insert then backspace) | 3.2 µs | 5.0 µs | 400 ns | 900 ns |

## Session switching, memory and operation counts

Reproduce with:

```sh
cargo test --bin marg measure_session_switch_memory_and_operations -- --ignored --nocapture
cargo test --release --bin marg measure_session_switch_memory_and_operations -- --ignored --nocapture
```

The fixture opens the long session, paints it once, then performs 20 round
trips to a second session and back. Each round trip opens, refreshes and draws
both conversations.

| Measure | Debug | Release |
|---|---|---|
| First paint (120 rows, cold view) | 3.718 ms | 1.002 ms |
| 20 switch round trips | 535.0 ms | 128.4 ms |
| Resident bytes before switches | 29,057,024 | 19,853,312 |
| Resident bytes after switches | 33,247,232 | 23,080,960 |
| Resident delta | +4,190,208 B | +3,227,648 B |
| Refreshes / projections / renders | 45 / 42 / 41 | 45 / 42 / 41 |

Resident bytes are sampled from the test process with `Get-Process` (the Linux
helper reads `/proc/self/statm`). A second debug run measured a +3,231,744 B
delta, so the observed growth is roughly 3.2–4.2 MB and varies with allocator
state. It is consistent with retained per-session snapshots, caches and
allocator high-water marks; one run does not prove the process is leak-free or
that memory plateaus. A longer soak, repeated eviction and a live event stream
would be needed for that claim.

The refresh/projection/render counts record the operations actually performed by
the 40 session opens and 41 paints. They are test-only counters in `App`
(`RuntimeCounters`); they are compiled out of the shipped binary.

## 2026-12-04 final acceptance run

Re-run after the input-router split, the `/revert` capability gate and the
chunked-row audit, release profile only, at revision `be52d74` (shared core
`7e7ea80`):

| Path | Release p50 | Release p95 |
|---|---|---|
| Full frame render (200 rows, 120×36) | 142.2 µs | 197.7 µs |
| One composer edit key (insert then backspace) | 500 ns | 1.2 µs |

| Measure | Release |
|---|---|
| First paint (120 rows, cold view) | 734.1 µs |
| 20 switch round trips | 84.003 ms |
| Resident bytes before switches | 19,423,232 |
| Resident bytes after switches | 22,994,944 |
| Resident delta | +3,571,712 B |
| Refreshes / projections / renders | 45 / 42 / 41 |

Run-to-run variation dominates these differences; no optimisation is claimed.
The transcript layout cache is still bounded at 128 rows and 16 KiB per row, and
`transcript::tests::a_long_transcript_keeps_a_bounded_cache_and_its_anchor_across_resize`
proves re-measuring the same rows does not grow it. The shared chunked-row
migration is audited in [chunked-rows.md](chunked-rows.md): publication clones
one `Arc` and the draw path iterates rather than flattening the rows.

## 2026-12-04 repair pass

The same fixtures were re-run on the `repair/shared-core` branch at sandcat
revision `ed131f0`, release profile only:

| Path | Release p50 | Release p95 |
|---|---|---|
| Full frame render (200 rows, 120×36) | 136.0 µs | 179.8 µs |
| One composer edit key (insert then backspace) | 300 ns | 500 ns |

| Measure | Release |
|---|---|
| First paint (120 rows, cold view) | 1.0479 ms |
| 20 switch round trips | 90.6486 ms |
| Resident bytes before switches | 19,402,752 |
| Resident bytes after switches | 21,626,880 |
| Resident delta | +2,224,128 B |
| Refreshes / projections / renders | 45 / 42 / 41 |

These are the same code paths as the earlier release run; this pass added one
status line and a bounded review picker, so the differences are run-to-run
variation, not a claimed optimisation. The transcript layout cache is still
bounded at 128 rows and 16 KiB per row, and a new test proves re-measuring the
same rows does not grow it.

## Algorithmic behavior

The input loop drains queued server updates before refreshing, so a streaming
burst performs one refresh per frame rather than one per delta. Catalog reads
are coalesced per `(server, location, epoch)` and completed stale reads are
ignored. The numbers above use a static loaded conversation and do not include
network latency or a live event burst.

## 2026-12-09 Linux verification baseline (B0)

Re-run on Linux (Fedora, kernel 7.3.6, Rust 1.98.1), release profile, at the
pre-B1 baseline. The earlier figures excluded storage: they were measured with
`App::new(None, None)`, so no durable draft write ran on any keystroke. The
storage figure below is the real per-keystroke cost B1 must remove.

| Path | Release p50 | Release p95 | Max |
|---|---|---|---|
| Full frame render (200 rows, 120×36) | 84.0 µs | 141.5 µs | — |
| One composer edit key, no storage (insert then backspace) | 210 ns | 370 ns | — |
| One composer key, with storage (`measure_key_latency_with_storage`, single `Char('a')`) | 49–56 µs | 97–128 µs | 0.96–1.11 ms |

The storage runs vary with commit batching; three runs gave p50 55.5 µs /
55.1 µs / 49.4 µs. Windows figures for the storage benchmark are pending; no
Windows run was performed for this baseline. The pre-B1 baseline on this host
(the audit's SSD run) was p50 318 µs, p95 686 µs, max 1.14 ms for keystrokes
with storage.

Post-B1 (debounced background saves, same host): with storage p50 771 ns,
p95 1.282 µs, max 8.256 µs — within 2× of the no-storage figure (p50 210 ns,
p95 391 ns), satisfying the B0 verify criterion.

## 2026-12-12 renderer repair baseline

Re-run on Linux (Fedora, kernel 7.3.6, Rust 1.98.1), release and debug
profiles, after the frame-planning, text-fitting, and render-path repair. The
benchmark methodology changed with the repair: earlier "full frame render"
samples drew the same warm frame repeatedly, and the keystroke samples timed
the key handler without the draw it triggers. The figures below supersede
those interpretations (the older tables remain as historical record).
`measure_long_session_draw_latency` now reports a streaming frame (scroll
mutated between draws), a cold frame (fresh backend per draw), and key plus
draw together.

| Path | Debug p50 | Debug p95 | Release p50 | Release p95 |
|---|---|---|---|---|
| Streaming draw (200 rows, 120x36) | 778.6 µs | 1.026 ms | 111.0 µs | 160.6 µs |
| Cold draw (200 rows, 120x36) | 737.2 µs | 852.3 µs | 108.3 µs | 110.9 µs |
| Key + draw latency | 685.0 µs | 886.2 µs | 83.0 µs | 90.2 µs |

## Still not measured

- Live-service frame cadence and network delay.
- Per-frame allocation counts. No allocator instrumentation was added.
- Long-soak memory behaviour across process restarts or many distinct sessions.
- Linux figures were recorded 2026-12-09 (see the B0 section above); Windows
  figures for the storage-inclusive key-latency benchmark are pending.
