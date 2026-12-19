# Controller responsibilities

Recorded 2026-12-04 for the shared-core repair branch. Line counts are from
`margarita/src` at the time of the `T6` commit and are descriptive, not a
budget.

The rule is: a controller owns the state it presents, and an asynchronous
completion carries the exact qualified target, revision or ticket that was
captured when the reader acted. A completion never looks up the current route
to decide what it was about.

## Current ownership

| Owner | State it owns | Effects it maps | Public surface |
|---|---|---|---|
| `app/shell.rs` shell | Session/route selection, drafts, pending models, notice, overlay base, parent link, selection and clipboard frame, permission policy view | Startup and navigation wiring; dispatch to the route modules | `App::new`, `run`, `open`, `refresh`, `complete` |
| `app/shell/input.rs` | No state; routes one key or mouse event by route | Navigation and overlay dispatch | `App::key` |
| `app/shell/update/*` | No state of their own; one leaf per domain | Composer, session, overview, overlay, permissions, jobs | Route-specific key handlers |
| `app/shell/draw.rs` | Cell layout, footer hit map, soft cursor | None | `App::render` |
| `app/shell/operations.rs` | New-session choice, submitted-draft correlation, new-location reads, retry/revert/compaction completions | Prompt, command, compaction, session mutation, interaction, goal, review, status policy, job, shell, rewind, diff, export | Route-specific key handlers and `complete` |
| `app/shell/queue.rs` + `queues.rs` | Queue selection/confirmation, pause label projection | Server inbox mutation and local queue read/remove/resume/recall | `open_queue`, `queue_key`, `queue_authority`, `render_queue` |
| `requests.rs` | Request inbox order, dismissal, retained editors, picker selection | None; the shell dispatches a prepared reply | `sync`, `pending`, `first_visible_for`, `needs_input` |
| `question.rs` | One form editor, field state and validation | None; returns a typed answer or cancel | `QuestionView` |
| `catalog.rs` | One captured model/agent picker over a server/session/location/epoch | None; returns a typed `CatalogChoice` | `CatalogPicker`, `selected_if_current` |
| `history.rs`, `plan.rs`, `rewind.rs`, `review.rs` | Their bounded picker/view state | None; the shell or operations dispatch | Small typed key/selection interfaces |
| `jobs.rs` | Job selection, output offset and freshness | None; the shell dispatches stop/open | `JobsView` |
| `transcript.rs` | Reading anchor, follow flag, expansion sets, child pages, bounded row-layout cache | None; it is projection + renderer | `TranscriptView::apply/scroll/render` |
| `session_overview.rs` | Group/selection/filter state | None | `SessionOverviewView` |
| `service.rs` + `startup.rs` | Registered servers, saved profile selection and startup policy | Registration, coordination and shutdown | `ClientService`, startup selection types |

## Captured identity

- Session actions capture `OperationTarget` (`SessionKey` + binding revision +
  connection epoch). Queue, prompt, interrupt, goal, review, job, shell, diff,
  rewind and history completions name that captured target, not the route.
- Catalog picks capture server, session/location and connection epoch and are
  revalidated with `selected_if_current` immediately before dispatch.
- Form/permission replies carry the exact request identity and its captured
  target; a session match alone never settles a different instance.
- Queue selection uses `QueueIdentity` (server `MessageId` or local
  `(id, revision)`), so the two authorities can reuse a raw ID.
- Request dismissal is keyed by the exact target plus the request identity.

## Deliberate remaining boundaries

- `app/shell/input.rs` is the terminal input router and owns no presentation
  state. The per-domain update leaves under `app/shell/update/` hold the key
  handling; `app/shell.rs` keeps the shell and the route wiring, and
  `app/shell/operations.rs` maps effects. The leaves are still `impl App`
  extensions: narrowing their signatures to the domains they touch depends on
  moving the operations they call first.
- `app/shell/operations.rs` is still one impl block of effect mapping. Its handlers
  are already grouped by feature (prompt/command, settings/goal, inspection,
  jobs, rewind, diff/export) and can be moved file-by-file with no public API
  change.
- The transcript module contains projection consumption, measurement and
  painting. Measurement is already isolated behind `row_lines` + `CachedLayout`
  (`LAYOUT_CACHE_ROWS = 128`, `MAX_CACHED_ROW_BYTES = 16 KiB`) and reading state
  is isolated behind `Anchor`/`follow_tail`; only the renderer remains coupled.
- No module owns a second copy of runtime truth. `App` keeps the latest
  `Arc<ServerSnapshot>` only for the paint path; actions go through
  `ClientService` and the shared coordinator.
- Ratatui is the only UI dependency in `Cargo.toml`; there is no backend client
  or HTTP stack in the client crate.

## Boundary proof and measurements

- `margarita/Cargo.toml` depends on shared core crates (`client-core`,
  `harness-api`, `identity`, `interactions`, `platform-api`, `presentation`,
  `projection`, `profiles`, `runtime`, `storage-redb`) and the terminal stack
  (`ratatui`, `crossterm`). It has no HTTP/RPC client, no desktop/GUI crate and
  no Codex SDK. `backend-codex`, `backend-opencode`, `protocol-v2` and
  `fake-opencode` are dev-dependencies only.
- The measured hot paths are recorded in
  [opencode-performance.md](opencode-performance.md). This pass did not change
  them: it added one status line, a bounded review picker and tests. The
  transcript cache bound stays at 128 rows / 16 KiB per row.

## Regression surface

The suite is organised by behaviour: `transcript::tests`, `app::tests`,
`app::draw::tests`, `queues::tests`, `requests::tests`, `jobs::tests`,
`catalog::tests`, `rewind::tests`, `review::tests`, plus the corpus and print
integration tests. Shared builders live beside their feature tests; no test
reaches the network.
