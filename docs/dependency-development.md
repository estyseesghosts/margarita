# Shared dependency during local development

The three working copies are currently siblings beneath
`sandcat-workstation/`. Margarita's manifests point to `../openclient` so the
full local test suite can be exercised before OpenClient has a published,
reviewed revision. This is a development-only relationship, not a standalone
dependency pin.

Before publishing Margarita, replace every OpenClient path dependency with the
same immutable Git revision, verify a clean clone without adjacent workspaces,
and regenerate and test `Cargo.lock`. Do not use a floating branch.
