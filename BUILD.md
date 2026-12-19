# Build and run Margarita

Margarita is an independent Rust workspace. Its OpenCode connection, session
state, and prompt admission use shared OpenClient crates.

From this directory, run:

```sh
cargo build --locked
cargo install --path . --locked
cargo run --locked
cargo run --locked -- --server https://opencode.example.test --cwd /server/worktree
cargo run --locked -- --resume <session-id>
```

Margarita does not build standalone from a clean clone yet. The OpenClient
pin in `Cargo.toml` is current: `91a68c4853710edaa2f5036bc325006171b5a519` is OpenClient `main` with the
Amaretto backend and every API this crate uses. The blocker is the wiring.
A `[patch]` table redirects every pinned OpenClient crate to the local
checkout at `/home/terezi/workdir/opencode-stuff/openclient`, and
`conversations`, `fake-amaretto`, `fake-codex`, `backend-amaretto` and
Amaretto's wire crate are direct absolute paths (the wire crate resolves to
`/home/terezi/workdir/amaretto/crates/proto`). That geometry builds only on
a machine with those checkouts. A standalone release needs Amaretto's wire
crate published or pinned by git, every OpenClient dependency switched to
the pushed revision, the `[patch]` table and absolute paths removed, and
`Cargo.lock` regenerated. See
[dependency-development.md](docs/dependency-development.md) for the full
sequence.

The installed command is `marg`. `margarita` remains available for existing
launchers. A single quoted positional prompt opens the interactive client.

```sh
marg -m opencode/deepseek-4.1#high "my prompt here"
marg --continue
marg --resume ses_example
marg --print --json "print this response"
```

Use `--` before a prompt that starts with a dash. `--continue` selects the most
recent eligible session at the exact directory on the selected server.

With no arguments, Margarita looks for the existing local OpenCode registration
in `$XDG_STATE_HOME/opencode` or `~/.local/state/opencode`. It tries
`service.json` first, then `service-local.json`. It uses the current directory
for new local sessions. Use `--cwd` to select a different directory.

Without a session ID, Margarita opens a blank new session in that directory. The
session is created on the server with its first prompt. Left or Esc on the empty
prompt goes to the overview.

Margarita can also open a profile saved by Sandcat:

```sh
marg --profile Work "my prompt here"
marg --profile Work --cwd C:\src\project
marg --harness codex
marg --harness amaretto
marg --harness amaretto --profile Daily
marg --pair https://host/auth/connect/abc123
marg --pair https://host.example --cwd /server/worktree
marg --unpair Work
```

`--profile` is repeatable and registers each saved server as an independent
service row. `--harness` narrows a `--profile`, or selects the only saved profile
of that family. Several profiles of one family without `--profile` is an error
that lists them: Margarita never guesses which server to use. A saved profile
supplies its own endpoint and credential; `--server` and `--also` are refused
with it, but `--cwd` is not. Profiles are stored in `profiles.redb` next to
Sandcat's data (`%LOCALAPPDATA%\sandcat` or
`${XDG_DATA_HOME:-$HOME/.local/share}/sandcat`); set `MARGARITA_PROFILE_DB` to
use another file. Codex profiles attach to the Codex app-server the person
already runs. Margarita never starts, signs in to or configures Codex; a missing
or signed-out app-server is reported as a setup reason before the terminal
opens.

An Amaretto profile is a saved daemon socket plus a working directory (see
the profile paragraph above for where profiles live). It is made in Sandcat
or through OpenClient's profile store, never by Margarita starting anything:
point the profile at a live daemon socket, then reconnect. With
`--harness amaretto` and no `--profile`, Margarita uses the one saved
Amaretto profile when exactly one exists, lists them all when several do,
and attaches to the running daemon when none does. That fallback is the one
exception to the saved-profile rule above: the daemon is found at its
default socket, `$XDG_RUNTIME_DIR/amaretto/amaretto-daemon.sock` when
`XDG_RUNTIME_DIR` is set and is a directory, otherwise
`<state dir>/run/amaretto-daemon.sock` (the state dir is
`${XDG_STATE_HOME:-$HOME/.local/state}/amaretto`). The attachment is
ephemeral: nothing is saved or selected for it. When no daemon is running,
the refusal names the socket that was checked and says to start the daemon
or create a saved profile first. Margarita never starts, stops or
configures the Amaretto daemon, exactly as with OpenCode and Codex.

For an explicit server, supply `--server <url> --cwd <directory>` with the path
as it is known to that server. Use `--resume <session-id>` to open it directly,
or select a session in the overview. The legacy URL, directory and optional
session ID positional form also works. Use the overview composer to start and
send a prompt in the selected project. F7 opens an empty session there. For an explicitly trusted HTTP endpoint, add
`--allow-plaintext` before the URL. Set `MARGARITA_PASSWORD` and optionally
`MARGARITA_USERNAME` for Basic authentication: the same environment
credential is attached to the primary endpoint and to every explicit
`--also` endpoint. Repeat `--also <url>` before the primary URL to include
additional servers alongside it.
The overview groups their sessions by project.

Use `--print "your prompt"` to print the confirmed response
without opening the TUI. Include a session ID to resume that exact session or
omit it to create a session in the supplied directory. Add `--json` to receive
one JSON object with `sessionID` and `text`. If OpenCode requests permission
or an answer, print mode exits with a diagnostic on stderr and leaves the
request for you to review interactively.

Margarita connects to an existing service. It stores its cache and saved drafts
under `%LOCALAPPDATA%\margarita` on Windows or under
`${XDG_STATE_HOME:-$HOME/.local/state}/margarita` on other platforms.
`MARGARITA_STATE_DIR` overrides that path. Drafts are keyed by connection endpoint
and session ID. Set `MARGARITA_REDUCED_MOTION=1` for a static activity marker.
Settings live in `config.json` in `$XDG_CONFIG_HOME/margarita`, or
`~/.config/margarita` when that variable is unset or relative. That is the
sibling of amaretto's `config.json` in its own directory, and the file is
created with defaults on first run. The only key so far is `accent`, a
`#RRGGBB` colour (default `#E4677E`) for the throbber, focus marker and
welcome cat. Margarita heals the file rather than refusing to start: a missing
key is filled with its default, an invalid value is replaced with the default,
and keys it does not know are kept. Unparseable JSON is moved to
`config.json.bak-<unix milliseconds>` beside it, and a fresh default file is
written. Each healed problem is shown as a notice at startup. After loading,
the file is rewritten pretty-printed (sorted keys, two-space indent, trailing
newline) only when its bytes differ from that form. The rewrite goes through a
temporary file and a rename, and the file is kept private (0600, directory
0700 on Unix).
Diagnostics go to `margarita.log` in the same directory (capped at 1 MB with
one rotated generation); it records panics, failed background operations and
why the event loop ended — never prompt or draft text.

## Keys

| Key | Action |
| --- | --- |
| Enter | Send or queue the prompt |
| Alt+Enter, Ctrl+Enter or F6 | Send into the running turn; F6 also submits a focused question |
| Shift+Enter or Ctrl+J | Insert a newline (where Shift+Enter is indistinguishable, use Ctrl+J or a trailing `\` + Enter) |
| Up / Down within the draft | Move between lines first |
| Up / Down or Ctrl+P / Ctrl+N | Browse prompt history |
| Ctrl+A / Ctrl+E | Start / end of the current line |
| Ctrl+K / Ctrl+U | Kill to line end / start |
| Ctrl+W, Alt+Backspace or Ctrl+Backspace | Delete the word before the caret |
| Alt+D or Ctrl+Delete | Delete the word after the caret |
| Alt+B / Alt+F or Ctrl+Left / Ctrl+Right | Move by word |
| Down past the newest prompt | List running shells and subagents |
| Enter / X in that list | Open the selected item / kill the shell or stop the subagent |
| Ctrl+Up / Ctrl+Down | Select a group, tool call or shell in the transcript |
| Enter on an empty prompt | Expand or collapse the selection |
| F8 | Toggle details for the transcript row at the reading position |
| [ / ] on an empty prompt | Page through nested tool calls |
| Ctrl+O or F3 | Toggle transcript detail |
| Page Up / Page Down | Scroll the transcript |
| Ctrl+Page Up | Ask the server for an older history page |
| Ctrl+End | Follow the live transcript |
| Ctrl+F | Find in the loaded transcript |
| Ctrl+G / Ctrl+Shift+G | Find the next or previous matching row |
| Shift+Tab / Alt+Shift+Tab | Next or previous agent |
| Alt+M / Ctrl+Shift+Tab | Cycle permission mode (Ctrl+Shift+Tab where the terminal reports it distinctly) |
| Alt+Shift+M | Cycle the sandbox policy where the harness offers one |
| Alt+P or F10 | Choose the model; type to filter, Right and Left show and hide its variants |
| F11 | Choose the agent; type to filter |
| Alt+E / Alt+Shift+E | Next or previous model variant (effort) |
| F2 | Switch between the session overview and conversation |
| Left on an empty prompt | Open the overview |
| Left / Right in the overview | Switch session filters |
| Tab in the overview | Switch between the list and the new-session prompt |
| F7 | Create an empty session from the overview |
| F4 or `/requests` | Review a pending permission or question |
| `/review` | Choose and start a native review target (where supported) |
| F9 | Open or close changes for the latest turn |
| F12 | Review jobs and shell output; X kills a shell or stops a subagent |
| Shift+F12 or Ctrl+B | Ask OpenCode to background tools in the current session (inside tmux, Ctrl+B is the tmux prefix: press it twice) |
| Enter in the job view | Open the selected job's child session |
| Esc | Close the focused panel or completion, interrupt a running session, or return from an idle child to its parent |
| Esc Esc | Clear the draft, or open rewind when idle |
| Up / Down in /history | Select an earlier accepted prompt; type to filter; Enter uses it |
| Up / Down in /rewind | Choose a turn; S stages the shown preview, C commits, X clears |
| Enter in /revert | Remove the selected and later turns after the preview |
| S in /queue | Steer the selected queued prompt into the running turn |
| X, then Y in /queue | Cancel the selected queued prompt |
| F1 or `?` on an empty prompt | Show command help |
| Ctrl+C | Interrupt a running turn, else clear the prompt, else press twice to exit |

A model or variant change applies when you send the next message. On the
overview, the agent, model and effort keys choose what a new session starts with.

Inside tmux, Shift+Enter needs `set -s extended-keys on` (and
`extended-keys-format csi-u` on tmux ≥ 3.5); otherwise use Ctrl+J.

## Mouse

Click a transcript item to expand it, and use the wheel to scroll. Dragging
selects text and copies it on release. Right click copies the selection, or
pastes when nothing is selected. Copying uses the desktop clipboard and falls
back to OSC 52.

## Commands and mentions

Typing `/` lists local commands and the server's published commands. Typing `@`
lists agents, files and folders to attach. In both lists, Up and Down move, Tab
or Enter accepts, and Esc dismisses.

The local commands that work are `/agent`, `/archive`, `/attach`, `/children`,
`/clear`, `/compact`, `/copy`, `/criteria`, `/delete`, `/diff`, `/effort`,
`/export`, `/fork`, `/help`, `/history`, `/info`, `/interrupt`, `/model`,
`/new`, `/parent`, `/permissions`, `/plan`, `/queue`, `/reconnect`, `/redo`,
`/reload`, `/rename`, `/restart`, `/revert`, `/rewind`, `/sessions`,
`/status`, `/steer`, `/transcript`, `/unarchive`, `/undo` and `/usage`.

`/clear` opens a new session in the same directory with the same model and
agent. The old session stays in the overview; nothing is deleted. `/delete`
asks once more and names the session before it deletes. `/archive` hides a
session from the overview until `/unarchive` restores it. `/reconnect`
replaces the connection to the server under the same identity. `/reload`
asks the server to re-read its configuration; a successful reload reconciles
sessions, the active conversation, interactions and catalogs, and a refusal
names its reason. `/restart` restarts the service only when this client
owns it; OpenCode's server is external, so it refuses with that reason.
`/reconnect` is never aliased to either service command.
`!<command>` runs a shell command through OpenCode, and `//` sends a
literal slash.

The TypeScript conveniences `/keys`, `/quit`, `/servers` and a `/copy` selector
are not local commands here. They are absent from help and completion. `/copy`
and `/copy last` both copy the latest whole response.
Saved profiles are shared with Sandcat. Use `marg --profile <name|id>` to open
one, `marg --harness <opencode|codex|amaretto>` when exactly one profile of
that family exists (or, for Amaretto alone, to attach to the running daemon
when none does), and `marg --pair <link-or-url>` or
`marg --unpair <name|id>` to manage OpenCode profiles from the terminal. The backend family comes from the saved
profile, never from a model or provider name. `--print` and `--json` remain
OpenCode-only. See [docs/opencode-parity.md](docs/opencode-parity.md) for the
exact reasons.

The terminal only shows what the connected harness advertises. The queue
panel and its steer, recall and remove actions appear under the server
inbox feature, or from the client-side durable local queue when that is
what is published. Amaretto advertises the server inbox, so its queue
uses that authority; the durable local queue is generic to every
harness without one, so on such a harness a prompt sent while the
session is busy can land in that local queue, and the panel then
appears for what is actually there. Until a prompt has queued that
way, `/queue` explains itself in one line and no queue preview or
footer count is painted. `/rewind` appears only under the rewind
feature (a fork-checkpoint rewind on Amaretto) and `/revert` only
under history-only turn removal, which Amaretto does not advertise,
so turn removal stays hidden there. The jobs panel behind F12 and the footer counts
appears only under the jobs feature. The effort keys and a bare `/effort`
open the variant picker only when the current model actually has variants;
a model without any says so instead of showing a one-row picker. `/status`
shows the harness's own permission policy exactly as reported, approval
and sandbox independently, with an unrecognized half shown as `unknown`
rather than filled in. Margarita attaches no local file bytes and imposes
no attachment limit of its own: byte admission is the harness's prompt
policy inside OpenClient (Amaretto reports 32 MiB for PNG, JPEG, GIF,
WebP and PDF; Codex reports none admitted), and typed `@` references are
sent through the shared reference builder.

`/model default` shows, sets or clears a project or application model pin:
`/model default [show|set|clear] [user|project]`. A project pin outranks the
application pin, an inherited model and the server default; an explicit CLI or
picker choice is never replaced. Confirmed model choices are also appended to
the shared per-server recent list, though Margarita does not bind a separate key
to cycle it. A bare `/effort` opens the existing model picker on the current
model's variants. A bare `/diff` reads the server's newest turn; `/diff turn`
starts at the newest loaded user message and falls back to the newest turn
with a notice when there is none. `/diff working` and `/diff all` ask the
server for that named scope instead.

`/model` and `/agent` open bounded, searchable popups over the conversation.
Typing narrows by provider, model, display name or variant; Enter applies only
a visible, still-valid choice. `/usage` is a separate bounded popup with the
shared projection's context, lifetime, cost, latest-step and activity figures,
plus the account's own usage windows. It never substitutes zero for a missing
figure, an unknown window length or reset, and labels partial history.

`/status` shows the session's server spelling as its directory, the pending
next-turn model, the harness's approval and sandbox policy, and the configured
MCP servers for that location with their connection state and reported
failure.

`/history` lists accepted prompts from the loaded canonical conversation.
`/rewind` previews the files changed after a user turn and stages them only on
`S`; `C` commits and `X` clears. `/revert` removes the selected and later turns
after confirmation and leaves files untouched; the picker says so before you
confirm, because a history-only removal looks like a file rewrite. `/criteria`
and `/plan` read or write a device-local document; they are not the server's
native goal and never change tasks on their own.

`/goal` reads the selected session's native goal; `/goal <objective>`,
`/goal pause`, `/goal resume` and `/goal clear` dispatch one prepared native
action on the captured session. A harness whose snapshot says goals are
unsupported explains why before anything is sent. The goal badge follows the
harness's published state. After an interrupt, resume a paused goal explicitly
with `/goal resume` when supported. The portable snapshot exposes the goal ID
and reason, but has no goal-specific read revision or frontend refresh request
with which to verify a fresh pause after follow-up admission.

`/review` opens a bounded target picker for a harness-native review of the
working tree, a base branch or one commit. It is offered only where the
harness reports native review support; otherwise an advertised `review`
command is used or the reason is shown. Starting a review never admits a
prompt.

`/compact` requests context compaction for the open session. The notice shows
when the request is pending or running, and reports completion after OpenCode
confirms it. If the request result is unknown, check the conversation before
asking again. Margarita keeps the command draft when admission is uncertain.

Use `/export` and enter a local path to save the selected session. The shared
exporter chooses the format from the file extension. Existing files are preserved.

Routine verification uses an isolated fake service:

```sh
cargo fmt --all -- --check
cargo clippy --workspace --all-targets --locked -- -D warnings
cargo test --workspace --locked
```
