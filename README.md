# Margarita

Margarita is a terminal client written in Rust with Ratatui. It consumes the
OpenCode, Codex and Amaretto clients from OpenClient and is its own Cargo
workspace. It never depends on Sandcat.

From your working directory, attach to the registered local OpenCode service
and start an interactive conversation with a specific model and variant.

```sh
marg -m opencode/deepseek-4.1#high "my prompt here"
marg --harness codex
marg --harness amaretto
marg --profile Work --cwd C:\src\project
```

## Status

In development. The conversation view, tool and diff rendering, session overview,
searchable model and agent pickers, usage and status popups, request inbox,
both queue authorities, native goals and review, prompt history, staged
rewind/revert, local criteria and plan, completion, background jobs and
clipboard support work and are covered by tests that use a fake server and
in-memory terminal buffers. Saved profiles select an OpenCode, Codex or
Amaretto service before the terminal opens. With `--harness amaretto` and no
saved Amaretto profile, Margarita attaches to the Amaretto daemon that is
already running at its default socket. It never starts that daemon.

Known gaps:

- Live disposable OpenCode 2.4.3 and Codex receipts were recorded for pairing,
  prompts, an OpenCode staged rewind and a Codex history rollback. Linux
  builds and tests were verified 2026-12-09 on Fedora with Rust 1.98.1 (see
  [Verification](docs/opencode-verification.md)); physical-terminal checks
  remain pending the B9 matrix. The live runs used authorized
  scripted ConPTY input. Live performance is measured in
  [opencode-performance.md](docs/opencode-performance.md).
- A Codex history rollback removes turns only; it never reverts files. The
  picker says so before confirmation.
- `/plan propose` sends an ordinary visible prompt; it never starts work by
  itself.
- Amaretto advertises most of the harness surface, agents, diff, the
  server inbox, rewind and jobs included, so those panels appear there
  exactly as the reported capabilities allow and no harness name is
  hard-coded anywhere. History revert and usage limits are the notable
  absences: rewind arrives as a fork-checkpoint operation instead of
  turn removal, and the daemon carries token totals but never a
  rate-limit window to report. The queue follows the reported inbox
  either way. A harness without a server inbox gets the client-side
  durable local queue once a prompt sent while busy lands in it, and
  the panel then appears for what is actually there. The variant
  picker and effort keys likewise appear only for a model that
  actually has variants, on every harness.
- The [progress record](docs/ui-migration-progress.md) lists open migration
  tasks, and the [regression ledger](tests/fixtures/defects.md) lists open
  defects.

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
| [Controller map](docs/controller-responsibilities.md) | State ownership, captured targets and dependency boundary |
| [Migration plan](docs/marg-rs-ui-migration-plan.md) | Task plan for the UI rewrite |
| [Implementation package](docs/margarita-implementation-package/) | Workstreams A, B and C (including C1 UI foundations) |
| [Progress record](docs/ui-migration-progress.md) | Work done against the plan |
| [Interface reference](docs/claudecode.md) | Terminal interface behaviour |
| [Core and utility reference](docs/coreutil.md) | Core and utility notes |
| [Ratatui reference](docs/ratatui.md) | Ratatui notes |
| [Test fixtures](tests/fixtures/README.md) | Transcript corpus format |

The original TypeScript implementation is a historical behavioural reference;
it is not a build dependency.
