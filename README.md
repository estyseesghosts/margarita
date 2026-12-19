# Margarita

Margarita is a terminal client for the OpenCode, Codex and Amaretto harnesses,
written in Rust.

![Margarita's terminal interface](docs/margarita.webp)

## What it is

Margarita is a terminal frontend for the OpenCode, Codex and Amaretto harnesses
through OpenClient. It makes them feel more like Claude or Codex: one terminal,
one transcript, one set of keys. It connects to services you already run and
leaves them alone. It is its own Cargo workspace and never depends on Sandcat.
A clean clone does not build standalone yet: `Cargo.toml` still patches
OpenClient to a local checkout and names absolute paths for several
OpenClient and Amaretto crates, so the checkout geometry described in
[BUILD.md](BUILD.md) is required.

## What it does

*   Conversation view with tool and diff rendering
*   Session overview across servers and projects
*   Searchable model and agent pickers
*   Prompt queue, including steering into the running turn
*   Session lifecycle commands: clear, reconnect, archive, unarchive and delete
*   Service commands: reload the server's configuration; restart it only when this client owns it
*   Prompt history and completion
*   Staged rewind and revert
*   Native goals and review, where the harness supports them
*   Usage and status popups
*   Background jobs and shell output
*   Print mode for one-shot responses

## What it doesn't do

Margarita never starts, stops or reconfigures OpenCode, Codex or Amaretto. If
a service is missing or signed out, it says so before the terminal opens. It
never depends on Sandcat, though it reads profiles Sandcat saved. Print mode is
OpenCode-only. Everything else varies by what the connected harness advertises,
so the [parity matrix](docs/opencode-parity.md) records exactly what appears on
each harness and why.

## Using marg

The installed command is `marg`. `margarita` remains available for existing
launchers. With no arguments, Margarita finds the existing local OpenCode
registration and opens a new session in the current directory.

```sh
marg                                  # new session in this directory
marg "fix the flaky test"             # ...starting with a prompt
marg --continue                       # pick up the latest session here
marg --resume ses_example             # open an exact session
marg --harness codex                  # narrow to the Codex profile family
marg --profile Work "my prompt here"  # open a saved profile
marg --print --json "print this response"  # print mode, OpenCode only
```

Use `--` before a prompt that starts with a dash. `--print` returns the
confirmed response without opening the TUI. [BUILD.md](BUILD.md) has every
key, command, flag and config path.

## Status

In development. Linux builds and tests were verified on Fedora with Rust
1.98.1 on 2026-12-09, with live receipts recorded against disposable OpenCode
and Codex services ([verification](docs/opencode-verification.md));
physical-terminal checks remain pending. The Windows CI job is advisory only
for now, and the [progress record](docs/ui-migration-progress.md) lists open
tasks.

## Documents

| Document | Contents |
| --- | --- |
| [BUILD.md](BUILD.md) | Build, run, keys and commands |
| [CODE-STYLE.md](CODE-STYLE.md) | Rust, terminal and test conventions |
| [PROJECT-RULES.md](PROJECT-RULES.md) | Runtime and persistence invariants |
| [Dependency wiring](docs/dependency-development.md) | OpenClient pin, vendored amaretto proto and CI geometry |
| [Verification](docs/opencode-verification.md) | Commands, evidence and unverified host limits |
| [Performance](docs/opencode-performance.md) | Measured draw and input latency |
| [Parity matrix](docs/opencode-parity.md) | Feature-by-feature coverage for OpenCode, Codex and Amaretto |
| [Progress record](docs/ui-migration-progress.md) | Work done against the plan |
| [Interface reference](docs/claudecode.md) | Terminal interface behaviour |
| [Test fixtures](tests/fixtures/README.md) | Transcript corpus format |

The original TypeScript implementation is a historical behavioural reference;
it is not a build dependency.
