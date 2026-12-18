# Replay traces

Wire-level traces for the replay harness in `tests/replay/mod.rs`. Each trace
goes through the real backend adapter, the real conversation store, projection
and the real transcript view, and the painted `TestBackend` buffer is
compared against a golden at 80x24 and 120x35. The corpus in the parent
directory is untouched: these are new files for a different job, and every
golden here is a baseline of current behavior, not a claim that current
behavior is right.

## OpenCode

`opencode/<case>.jsonl` is one `protocol_v2::EventEnvelope` per line,
exactly the shape `OPENCLIENT_RECORD_EVENTS` writes, so a real recorded
session can drop in unchanged.

`opencode/<case>.history.jsonl` is an optional companion: one raw server
message row per line, decoded by the real history decoder and applied before
the events. Recorded envelopes alone cannot materialize a user row or a turn
outcome, because the server only sends those in history. A trace with no
companion is events only.

## Amaretto

`amaretto/<case>.jsonl` holds daemon wire values, one per line. A line with
`seq` is an `amaretto_proto::events::Event`, served by the fake daemon's
history endpoint. Any other line is an `amaretto_proto::live::LiveFrame`,
broadcast to the attached client after the history read.

Streamed frames become transcript content (ADR-0007). `stream.start` opens
the in-flight message, `stream.delta` text, thinking and tool input fold into
identified parts, and `tool.output` lands on its tool call. The committed
`assistant-message` replaces the streamed parts in place, so a stream that
commits paints the same buffer as its committed history alone. Only activity
and task activity frames stay on the live snapshot, which the harness does not
paint. The harness applies each live frame to the store in order and waits for
a barrier frame sent after the trace's own frames, so no frame is counted and
dropped.

## Goldens

`golden/<harness>/<case>.<width>x<height>.txt` is the trimmed painted text,
one line per buffer row, trailing blank rows removed. Regenerate only for a
reviewed behavior change:

```sh
MARGARITA_UPDATE_GOLDENS=1 cargo test --test replay_golden
```

Without the variable a missing golden is a failure, never a silent write.
