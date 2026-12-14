# OpenClient dependency during local development

The OpenClient pin in `Cargo.toml` names `b91dade3`, the newest
revision on the OpenClient remote (`main@origin` at the last fetch).
That revision contains no Amaretto backend, no `fake-amaretto`, and
not the later APIs Margarita now uses. No published OpenClient
revision contains the local Amaretto work: local `main` carries it,
and it has not been pushed. The previous pin, `221ffa95`, was worse
than stale, because it was a local-only descendant of `b91dade3`
with no remote bookmark, so a clean clone could not fetch it as a
git revision at all.

So the `[patch]` table in `Cargo.toml` is required wiring, not a
development convenience. It redirects every pinned OpenClient crate
to the local OpenClient checkout at
`/home/terezi/workdir/opencode-stuff/openclient`, at its local
`main`. Two test-only dependencies cannot be patched that way,
because the pinned revision has no such crates to patch: `fake-amaretto`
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

First, OpenClient's local `main` (which carries `backend-amaretto`
and `fake-amaretto`) has to be pushed, so a published revision
contains the Amaretto work. Second, Amaretto has to publish its wire
crate under a non-colliding name, or gain a git remote to pin
against. Third, every OpenClient dependency here, normal and dev
alike including `fake-opencode`, `backend-codex`, `backend-opencode`,
and `protocol-v2`, becomes a git dependency on that one pushed
OpenClient revision, the `[patch]` table and the absolute paths go
away, and `Cargo.lock` is regenerated and committed. Fourth, verify
the result in a clean clone with no adjacent OpenClient or Amaretto
checkout, running the format check, Clippy with warnings denied, and
the locked workspace tests from the Margarita repository root.

Until the first step happens, the honest statement is the short one:
the pin is the newest published revision, and the local checkout does
the real work.
