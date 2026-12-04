# OpenClient dependency during local development

The current extraction checkouts use the sibling `../openclient` repository
through Cargo path dependencies. This allows local integration tests before
OpenClient has a reviewed and published revision. It does **not** make a
Margarita-only checkout independently buildable.

Before publishing or using a clean clone, replace all OpenClient normal and
development dependencies with Git dependencies to one reviewed immutable
OpenClient commit, then regenerate and commit `Cargo.lock`. In particular,
`fake-opencode` and the adapter/protocol dev-dependencies must resolve from that
same OpenClient revision. Do not leave one of these dependencies on a path or a
different Git revision.

Then run the required format, Clippy, locked test, and metadata checks from the
Margarita repository root and verify a clean clone with no adjacent OpenClient
checkout or Cargo path override.
