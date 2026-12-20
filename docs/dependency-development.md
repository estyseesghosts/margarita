# OpenClient dependency during local development

The OpenClient pin in `Cargo.toml` names `429df67b4fddcdd32294ac893b478b83bd9beabc`, OpenClient
`main` with permission policies carried through sessions. That revision
contains the Amaretto backend, `fake-amaretto`, `fake-codex`, and every
API Margarita uses. The earlier pins were `4c6b8701` (the per-session
status model), `96062b24`, `56773d7b` (the xtask cleanup), `b91dade3`,
which predated the Amaretto work, and `221ffa95`, a local-only revision a
clean clone could not fetch.

The `[patch]` table in `Cargo.toml` is still required wiring, not a
development convenience, because of the path dependencies below. It redirects every pinned OpenClient crate
to the local OpenClient checkout at
`/home/terezi/workdir/opencode-stuff/openclient`, at its local
`main`. Two test-only dependencies are still plain paths: `fake-amaretto`
from that checkout's `tools/` directory, and `amaretto-proto`, the
Amaretto checkout's `proto` crate at `/home/terezi/workdir/amaretto`.
OpenClient declares that same wire crate exactly once in its
workspace root; Amaretto has no git remote and its `proto` crate is
not published (crates.io's `proto` is an unrelated crate), so there
is nothing to pin yet on either side.

This setup does **not** make a Margarita-only checkout independently
buildable. It builds in this checkout geometry, with those absolute
paths present, and fails loudly anywhere else.

## What a standalone release still needs

First, done: OpenClient `main` is pushed and pinned, so a published
revision contains the Amaretto work. Second, Amaretto has to publish its wire
crate under a non-colliding name, or gain a git remote to pin
against. Third, every OpenClient dependency here, normal and dev
alike including `fake-opencode`, `backend-codex`, `backend-opencode`,
and `protocol-v2`, becomes a git dependency on that one pushed
OpenClient revision, the `[patch]` table and the absolute paths go
away, and `Cargo.lock` is regenerated and committed. Fourth, verify
the result in a clean clone with no adjacent OpenClient or Amaretto
checkout, running the format check, Clippy with warnings denied, and
the locked workspace tests from the Margarita repository root.

Until the second step happens, the honest statement is the short one:
the pin is correct, and the local checkouts still do the real work.

## The vendored proto crate

CI cannot fetch Amaretto, so `vendor/amaretto-proto` holds a copy of
Amaretto's `proto` crate. It is verbatim except for a literal manifest
and a `#[cfg(unix)]` gate on the 0700 chmod, which keeps the Windows
target compiling. The copy keeps Amaretto's declared MIT OR Apache-2.0
license, matching both projects, and no license file ships with it. To
refresh it, copy `src/` and the dependency tables from
`/home/terezi/workdir/amaretto/crates/proto`, re-apply the manifest
literals and the cfg gate, and re-run the format check, Clippy, and the
Windows target check. A standalone Margarita clone still cannot build
until Amaretto publishes `proto` or gains a git remote to pin against;
the vendored copy is a CI input, not a build fix.
