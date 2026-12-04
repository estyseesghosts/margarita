# Margarita project invariants

1. Margarita owns its terminal renderer and input loop. OpenClient owns harness
   contracts, server state, runtime, persistence, and shared transcript
   projections. Do not duplicate those responsibilities here.
2. Every operation targets an explicit server and qualified session/location.
   Never fall back to another server, project, model, or session when a captured
   target is stale.
3. OpenCode and Codex remain authoritative for their own sessions, permissions,
   messages, queues, and native actions. Local UI state must not claim
   admission or completion before the selected harness confirms it.
4. Do not blindly retry a mutation with an uncertain acknowledgement. Inspect
   authoritative state and preserve the draft if admission is unknown.
5. Preserve the shared `profiles.redb` location and credential references.
   Margarita's cache and draft state remain separate under its existing
   `margarita` data directory.
6. Ratatui and Crossterm are allowed in Margarita; GUI dependencies are not.
   Keep the dependency boundary enforced by
   `tests/dependency_boundary.rs`.
7. Do not change the canonical transcript corpus or its recorded digest to make
   an integrity test pass without reviewing and documenting the discrepancy.
8. Do not start, stop, or reconfigure a user's OpenCode or Codex service.
   Live tests are opt-in.

Exceptions require an ADR documenting alternatives, tradeoffs, rollback, and
tests.
