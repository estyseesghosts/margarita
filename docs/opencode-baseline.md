# Margarita OpenCode baseline

The plan’s two reference IDs resolve to **commits** in the local checkouts.

| Checkout | Commit | Tree |
|---|---|---|
| Sandcat | `71ea4ef73397d34ae9decc740cea5df6128b503f` | `7a6d77a5121660138317349b378f35aed577a9a3` |
| TypeScript Margarita | `fe212134632c198b65c69b723a318c6e42823b9b` | `4db0f276c7b82a7e2d5ae0347ec41b61f2555d7d` |

Tracked files under `margarita/` matched Sandcat HEAD at baseline. The supplied
completion plan was untracked. Other projects contained pre-existing changes.

The active [OpenCode contract pin](../../openclient/fixtures/opencode-v2/PIN.json) pins
`@opencode/protocol` 2.4.3 at `4e517ca4987fd57daffef1b47dd16c31c165b114`.
The OpenAPI document’s `info.version` is independent of the package version.

## Windows verification before implementation

Commands ran from `margarita/`.

| Command | Result |
|---|---|
| `cargo fmt --all -- --check` | Passed |
| `cargo clippy --workspace --all-targets --locked -- -D warnings` | Passed after approval to access the configured Cargo build cache. The first attempt received Windows access error 5 opening `.cargo-build-lock`. |
| `cargo test --workspace --locked` | Passed. 92 unit tests, 4 corpus tests and 2 print tests. |

The integration tests used the fake OpenCode service. Linux, live behavior,
physical terminal interaction and performance remain unverified at baseline.

[Terminal buffers](opencode-baseline-buffers.txt) cover the disconnected
conversation at 120×36, 80×24, 60×18 and 24×8. The capture test is
`app::draw::tests::baseline_captures_cover_the_target_size_matrix`.
