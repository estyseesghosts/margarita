# Margarita session markdown files

**Session ID:** ses_d88ce0f50ffeRZ0QtYMd0d1LkC
**Created:** 12/14/2026, 7:54:51 PM
**Updated:** 12/14/2026, 8:40:20 PM

---

## User

/home/terezi/workdir/opencode-stuff/margarita/session-f6d3701a-a8e9-4700-9552-9be1671aab34.md /home/terezi/workdir/opencode-stuff/margarita/session-0d0494ee-179d-4f48-ab71-3a2f9a83d642.md read the both of these files, and synthesize them into one coherent answer - what is amaretto missing, where is it broken, and where does it have gaps compared to other agent harnesses? 

---

## Assistant

Both files start identically; I need the rest of each to see where they diverge.



---

## Assistant

The first two pages are identical between the files. Reading the remainder to find the divergence.



---

## Assistant

Still identical. Continuing to the end of both.



---

## Assistant

Both files are one conversation for most of their length, then fork: one tail goes broad (the whole agent loop, then everything except subagents), the other goes deep on subagents and ends on a live failure. Here is the combined picture.

**Verdict:** amaretto's core is not the problem. The turn loop, interrupt, recovery and permissions are solid, in places ahead of both references. What is missing is the layer around the loop: a subagent workflow shaped like a blocking function call, a client-side child lifecycle that loses track of its own children, an incomplete MCP client, and the product periphery.

## Where it is actually broken

**False child-death reports.** The error you pasted (`agent core exited unexpectedly`) is confirmed. The daemon queries a child actor for live info with a 500 ms timeout (`children.rs:1173-1183`). On a miss it silently substitutes a fallback record with no core and no last turn (`children.rs:1154-1170`). The Lisp result path reads that as an exit (`core-agents.lisp:1409-1422`), and one bad poll ends the wait. Your three explore agents were alive and working when the TUI declared them dead, and one was parked on a question to you. The likely cause of the slow actor is store contention across four cores, not a crash. This is unfixed.

**Checkpoint snapshots fail.** Every 5-6 seconds, all three child cores fail a snapshot with `git stdout exceeded 67108864 bytes`. Separate defect, unfixed.

**Children can vanish from the client catalog.** The root session query excludes subagents by design (`connection.rs:1424-1438`), and reconciliation keeps only root-list entries plus ones with a recent creation observation (`sessions.rs:591-606`). A child admitted through `list_children` records no such observation, so the next root refresh can drop it, taking its watch eligibility, ancestry proof and job matching with it. On top of that, `watch_children` has no caller outside tests, only 8 children get watched, the job list caps at 64 with no pagination, a subagent job carries no prompt or result, and cancellation is reconnect-fragile.

**The TUI misreports children.** A failed child can be relabeled "completed" (`jobs.rs:126-130`). Esc inside a child returns instead of stopping it, the F5 "interrupt" help row has no handler, a running agent gets no inline output while shells get a tail, and finished children disappear from the list.

**The spawn contract itself.** The `agent` tool is not parallel-safe, so five calls serialize. Background is off by default outside orchestrate mode, and the foreground wait blocks up to ten minutes then returns "still running" as if it were an answer. `agent_send` refuses a busy child. The result is only the last assistant text. The spawn replies OK before the child core is up, so a boot failure is just a log line. With `auto_resume_parent: false`, a finishing background child does not wake an idle parent. This is design, not a bug, and it is the main reason subagents feel useless.

## What was broken and got fixed

History dispatch (`session.history` refused by the daemon whitelist), sid8 collisions across burst-spawned children, `max_concurrent` defaulting to 3 while the stress test used 50, interrupt frames dropped on a full core channel, script cancellation, queued input after an interrupt, the steer-loss window at the step gate, nested skill rescan, `/model` mid-turn provider mismatch, the queue count regression, and the turn-note ordering behind the e2e teardown panics. Still open by choice or inheritance: the full e2e was never rerun at the final tip, one eval red (`requests_reconstruct_fresh_session`) is inherited, the kernel line budget is red, and the local patch wiring stays until OpenClient with the amaretto backend is published.

## What it is missing

**MCP is the clear weak spot.** Amaretto has stdio and HTTP, tools listing and calling, bounded restarts, static auth headers. It has no resources, prompts, roots, sampling, elicitation or OAuth. Both references have the full client, so an OAuth server or one publishing resources is unusable to you. That hurts doubly because MCP is your natural path to the tools you lack.

**The reference standard tool set beyond MCP:** no todo tool, no web search, no LSP, no headless or print mode. Claude Code ships all four in this checkout, OpenCode most of them. There is also no sandbox, preemption only at safe points, one core per session, and depth 1 (which is honest parity, nobody expects grandchildren).

**Smaller gaps:** skills are at parity with OpenCode but behind Claude Code (no per-skill tools, model, hooks, `paths:`, or `context: fork` skills). Instruction files are the most flexible policy of the three but never reload mid-session and silently drop the tail past 65,536 characters. Margarita has no theme switching, no keybinds, no notifications. Media blocks become text placeholders inside code mode.

## Where it stands against the references

Ahead: interrupt semantics (cancels HTTP, cancels scripts, kills only request-owned procs while promoting detachable ones, retries delivery, holds queued input, claims nothing until confirmed), recovery (log replay, idempotent, never re-executes a tool, versus OpenCode's at-least-once which can repeat side effects), permission layering (the only one fail-closed at every layer), code mode as the default tool path, checkpoints with diff/undo/redo/rewind, compaction that rehydrates real context, and the plugin architecture.

At parity: parallel tool batching, depth 1, and queue/steer only at step boundaries. That last one is a shared ceiling, not a gap: none of the three can steer inside a running step.

Behind: the subagent mailbox model (OpenCode spawns in background and delivers results as a message that wakes the parent; Claude Code makes the tool concurrency-safe and delivers completion as a conversation event with receipts), MCP, todo, web search, LSP, and headless.

## If you fix one thing

Three seams, in order. Make the spawn background-first and parallel-safe with a parent wake on completion, and let the parent steer a running child. Make the child survive catalog reconciliation with live activity and job metadata carrying prompt and result. Then make the TUI show the child inline, keep it after it finishes, and make stop reachable from inside it.

OpenCode's spawn is about fifty lines. The other two thousand are about not losing work, not lying about completion, and not letting a child outlive the parent's interest. That ratio is the whole diagnosis.

---

## User

note that when i say amaretto i am also including margarita/openclient, which now serves as the main frontend to amaretto. 

---

## Assistant

Noted. Under that framing the synthesis holds, and the useful adjustment is attribution: which layer of the stack owns each gap.

- **Amaretto core and daemon:** the spawn contract (foreground default, serialized calls, no parent wake, no steering a busy child, last-text-only results), the 500 ms child query fallback that fakes an exit, the checkpoint snapshot failures, the incomplete MCP client, and the missing tool periphery (todo, web search, LSP, headless).
- **OpenClient adapter and runtime:** child catalog survival across root refresh, the unwired `watch_children`, the 8-watch cap, the unpaginated 64-job list, job rows without prompt or result, and reconnect-fragile cancellation.
- **Margarita TUI:** failed children relabeled completed, Esc returning instead of stopping, the dead F5 help row, no inline output for running agents, vanishing finished children, and the five-row discovery.

So "amaretto is missing" in your sense means the stack is missing: the core has the machinery, and the frontend chain is where it leaks. My earlier verdict stands, with the caveat that the subagent problem is not fixable in one repo. The spawn contract fix is core, the durability fix is OpenClient, and the visibility fix is Margarita, and doing only one of the three leaves it feeling broken.

---

## User

now give me a deeper analysis into amaretto itself. instead of focusing on whats missing, focus on what is already there but might not work the way i expect it to. compare against ~/workdir/claude-code and ~/workdir/opencode-stuff/opencode. you will need to fan out subagents. @delegate-well 

---

## Assistant

All five checkouts are present. Launching six read-only investigators: three into the amaretto stack (Lisp core, Rust daemon, OpenClient, Margarita), two into the references, one per repo with no overlap.



---

## Assistant

Six investigators are out, one per repo, all read-only:

- **Amaretto Lisp core** and **amaretto Rust daemon/proto**, split by directory so they don't overlap.
- **OpenClient** and **Margarita**, the two halves of the frontend.
- **OpenCode** and **Claude Code**, mapped as yardsticks.

Each brief walks the same stage list (queue and steer, turn loop, approvals, subagents, compaction, interrupt, recovery, client surface, tools/MCP/skills/memory) and hunts for the specific failure shape you asked about: something that exists, looks finished, and quietly behaves differently than you'd expect. Silent fallbacks, defaults that contradict the docs, state lost on replay, races, error paths that report success.

Each must cite file:line, mark anything inferred, and rank by user impact. When the six reports land I'll cross-check the stack findings against the two reference maps and give you one ranked list, split by which layer actually owns each behavior.

---

## Assistant

The Lisp core report is in, and it found exactly the shape you asked about: finished features with quiet edge semantics.

The three that matter most:

- **A failing permission subject disables pattern denies.** If the subject function signals, the subject is NIL, pattern rules can't match, and only the default policy applies, with a WARN in the log (`core-permissions.lisp:223-235`). A deny rule you wrote can silently stop applying.
- **A subagent's permission ceiling is absent until its first CONFIG-CHANGED is replayed** (`core-permissions.lisp:585-619`). Children created before that event have no ceiling.
- **Background child completion does not wake the parent by default.** `auto_resume_parent` is false, so the note waits for the parent's next turn (`core-wait.lisp:936-947`). Related: a wake arriving mid-turn is dropped rather than queued (`inbox.lisp:623-625`).

Also worth keeping: `write_file` create is a TOCTOU overwrite (acknowledged in code), and shell detach semantics silently change when `core-resources` isn't mounted.

Five reports still out. I'll hold the synthesis until they land.

---

## Assistant

The Claude Code map is in. The yardstick is more nuanced than its reputation.

Three semantics worth noting for the comparison:

- **Subagent foreground/async is not really the caller's choice.** Agent calls are concurrency-safe, so several overlap in one block, and coordinator mode, fork experiments or assistant mode force all spawns async regardless of the parameter. With auto-backgrounding on, a foreground run can be promoted after 120 seconds (`AgentTool.tsx:553-567`, `1273-1275`).
- **Steering is boundary-drained, not immediate.** Queued input is drained at tool-round boundaries, slash commands wait for turn end, subagents never see user prompts, and a submit-interrupt suppresses the "Interrupted by user" marker because the queued message is deemed sufficient context (`query.ts:1044-1051`, `1555-1578`).
- **Stop and compact are weaker than they look.** Interrupt is cooperative: the abort signal is checked before a tool starts, and running tools must observe it themselves (`toolExecution.ts:415-444`). Autocompact can be disabled or suppressed into a reactive mode that only compacts after the API rejects the prompt (`autoCompact.ts:147-199`). And a Bash timeout often means "still running, detached", not killed.

Four reports still out: amaretto daemon, OpenClient, Margarita, OpenCode.

---

## Assistant

Two more in: amaretto daemon and OpenClient.

**Daemon** (`crates/daemon`):

- **Timeout does not mean the action didn't happen.** Queue cancel/update are sent to the core before the 10 s timer is armed, so a reported Timeout can still have taken effect (`session.rs:1867-1887`).
- **Absence of evidence is treated as evidence of absence.** A child actor that misses the 500 ms query, or a DB error in the child list, becomes a clean success with NoCore/Idle or zero children (`children.rs:948-958`, `1075-1091`).
- **Best-effort seams reply success anyway.** An interrupt frame dropped on a full core writer still returns `{}` success, boot-queued inputs can be dropped on flush failure with no error to the client, and core-exit events can be lost on a store error (`session.rs:3665-3688`, `core_proc.rs:550-566`, `713-755`).

**OpenClient** (`backend-amaretto`):

- **Reconnect can report success while leaving sessions unsubscribed.** A failed re-attach is swallowed (`Err(_) => {}`) and a transport is returned (`connection.rs:586-603`).
- **Advertised features can fail at call time.** `Feature::Commands` is true but the catalog errors until a daemon push; pending compactions always read as an empty list (`connection.rs:1812`, `2174-2195`).
- **Creation-time agent choice is in-memory only**, sent lazily at the first message, so a reconnect or app restart loses it after creation already reported success (`connection.rs:1550-1575`).
- Message lookup only covers a 2000-event replay window, so older messages are NotFound despite existing (`connection.rs:128`, `1653-1673`).

Two reports left: Margarita and OpenCode.

---

## Assistant

The OpenCode map is in. Its surprises mostly cut in the stack's favor.

- **Restart recovery is budgeted, not unbounded.** An interrupted turn resumes at most 10 counted times, then is terminalized as Failed (`restart.ts:109`, `181-189`).
- **Subagent result delivery is best-effort after commit.** The report is durable in the outbox, but post-commit delivery errors are ignored and silently skipped when the parent is gone or an ancestor is stopping (`subagent-report.ts:90-99`, `131-148`).
- **Prompts default to steer, not queue.** Mid-turn input joins the current turn at the next step boundary unless explicitly queued, and queued prompts stay parked behind it (`prompt.ts:52`, `inbox.ts:67-78`).
- **Pending permission asks are process-local.** If the service closes they are denied immediately, and unattended asks convert to deny (`permission.ts:268-293`).
- **The SSE feed is volatile and dropping.** A subscriber that overflows its 4096-event queue is failed rather than backpressured (`bus.ts:147-185`).
- Model selection silently falls back through session, agent, last-used and resolver before erroring (`runner/model.ts:98-136`).

One report left: Margarita. Then I'll do the cross-repo synthesis.

---

## Assistant

All six reports are in. Verdict first: the stack's loop is sound, but three classes of behavior are weaker than their names: guarantees that are actually best-effort, failures that are reported as clean states, and deferrals that are actually immediate. The references have the same diseases, but usually fail closed where the stack fails open.

## The ranked list

| # | Finding | Layer | Why it bites |
|---|---|---|---|
| 1 | A 500 ms child query miss, busy actor or closed actor becomes a NoCore/Idle record, indistinguishable from a real exit (`children.rs:922-958`) | daemon | This is the exact `agent core exited unexpectedly` you hit, and one bad poll ends the wait |
| 2 | A child list DB error becomes an empty list reported as success (`children.rs:1075-1091`) | daemon | A broken store looks like "you have no children" |
| 3 | Interrupt is a `try_send`, dropped on a full writer, yet the handler replies success (`session.rs:3665-3688`) | daemon | STOP can silently not reach the core |
| 4 | Queue cancel/update are sent before the 10 s timer, so Timeout can still mean "it happened" (`session.rs:1867-1887`) | daemon | You are told the wrong thing about your own queued text |
| 5 | Reconnect swallows attach errors (`Err(_) => {}`) and returns a transport (`connection.rs:586-603`) | OpenClient | Connected-looking session that is silently unsubscribed |
| 6 | Input accepted while a core is Starting can be dropped on flush failure with no reply to the client (`core_proc.rs:550-566`) | daemon | Accepted prompt vanishes |
| 7 | A mid-turn steer applies the pending model/effort switch (`operations.rs:845`) | Margarita | "Deferred to your next message" fires on the one send that isn't a next message |
| 8 | A failing permission subject disables pattern deny rules; a child's ceiling is absent until its CONFIG-CHANGED replays (`core-permissions.lisp:223-235`, `585-619`) | Lisp core | Deny rules you wrote can stop applying, quietly |
| 9 | Creation-time agent choice lives in an in-memory map, sent lazily at the first message (`connection.rs:1550-1575`) | OpenClient | Creation reports success, reconnect loses the choice |
| 10 | Message lookup only covers a 2000-event replay; catalog paging caps at 10000 with a false end (`connection.rs:128`, `1421-1480`) | OpenClient | Old sessions are partially unreachable without any error |

## Pattern 1: absence of evidence read as success

This is the deepest shared cause, and it appears at every layer: slow child becomes exited, DB error becomes zero children, attach error becomes reconnect success, missing provider auth becomes enabled (`connection.rs:1880-1893`), no snapshot becomes "feature available" (`operations.rs:1971-1975`), stale saved profile beats the live daemon with no liveness probe (`startup.rs:266-285`), no visible snapshot still authorizes queue keys (`queue.rs:52-62`).

The references handle the same class more conservatively. OpenCode fails a subscriber with an explicit `SubscriberOverflowError` rather than dropping silently (`bus.ts:147-185`), terminalizes a restart-limited turn as Failed with a notice (`restart.ts:109`, `181-189`), and denies pending asks when the service closes instead of leaving them (`permission.ts:268-293`). Claude Code still prompts for content-specific asks even in bypass mode and refuses bypass entirely under root or sudo (`permissions.ts:1238-1260`). The stack's instinct is to substitute a plausible default, and the default is almost always "fine".

## Pattern 2: reported success for best-effort work

Interrupt success despite a dropped frame, queue Timeout despite an applied action, queue cancel returning Ok after discarding the daemon's `false` (`connection.rs:2120-2171`), boot-queued input dropped silently, `Feature::Commands` advertised while the catalog errors until a push (`connection.rs:1812`), pending compactions always reading as empty (`connection.rs:2174-2183`), the Margarita steer key consumed while dispatching nothing (`queue.rs:177-240`), `/goal` clearing the composer before the server agreed (`operations.rs:961-988`), and an `Unknown` acknowledgement orphaning the durable submission record (`operations.rs:1046-1082`).

The references share the ack-versus-settlement disease: Claude Code's submit-interrupt hides the "Interrupted by user" marker, and OpenCode's interrupt resolves when accepted, not when settled. The difference is what surrounds it. OpenCode has a durable outbox and a write-ahead execution claim, Claude Code has completion events with receipts, and both expose explicit states for "accepted but not done". The stack often has only a boolean.

## Pattern 3: names that overpromise

`Timeout` may have taken effect. `interrupt` may not have reached the core. `reconnect` may not be reconnected. `auto_resume_parent` defaults false, so a background child's completion waits for the parent's next turn (`core-wait.lisp:936-947`), and a wake arriving mid-turn is dropped rather than queued (`inbox.lisp:623-625`). The child idle reap is 60 seconds regardless of a larger configured timeout (`core_proc.rs:30-33`), which is a deliberate OOM tradeoff, not a bug, but it makes a follow-up pay a cold restart. A goal with `achieved` state and no text maps to `None` and vanishes (`catalog.rs:352-368`).

The references have their own version of this: OpenCode prompts default to steer, not queue (`prompt.ts:52`), restart resumes are budgeted at 10, and model selection falls back through four candidates before erroring (`runner/model.ts:98-136`). Claude Code's subagent sync/async is forced by modes and env, not the caller's parameter, and a Bash timeout often means "backgrounded, still running" (`AgentTool.tsx:553-567`, `BashTool.tsx:965-983`). So this pattern is universal. The stack's difference is that more of its surprises are silent rather than surfaced.

## Pattern 4: durability narrower than it looks

In-memory state that resets on restart: the crash-loop guard (`session.rs:966`, `core_proc.rs:230-241`), pending creation agent, permission ceilings until replay, watchdog counters. Bounded state without a truncation signal: 2000-event message lookup, 10000-session catalog, 64 child jobs, 8 watched children. OpenCode's restart claim is durable and counted; Claude Code's transcripts are durable but retention-deleted by default. The stack's event log is its strongest durability asset, and several of these findings are places where code bypasses it.

## What I would fix first

The first four in the table are one coherent repair: make the daemon's child and interrupt paths distinguish "unknown" from "exited", and make every success reply mean the action happened, or return a typed outcome that says it might not have. That closes the false death reports, the silent STOP failure, and the lying Timeout. The OpenClient reconnect swallow and the Margarita steer-applies-model bug are one-line-shaped and high value. The two permission findings are the only ones in the list that are safety-relevant, and they deserve a review even though they are quiet.

The good news: unlike the subagent spawn contract, these are narrow, localizable and testable. The bad news: every one of them is a place where the system currently tells you it worked.

---

## User

give me a deeper and more technical analysis, make sure your findings are correct, and make sure you aren't missing anything

---

## Assistant

Launching six verifiers, one per repo, each checking the first pass's claims against the code and sweeping for what it missed. In parallel I'm checking the top findings myself, so the ranking doesn't rest on subagent testimony alone.



---

## Assistant

I checked the top findings myself against the code, and most hold with one detail corrected.

Confirmed directly:
- `children.rs:948-958`: `query_info` collapses a failed `try_send`, a timeout and a closed reply channel into `None`, and `handle_children` substitutes `fallback_child_info` (NoCore, Idle, no last turn) at `:1084`. A live-but-slow child is indistinguishable from a dead one.
- `children.rs:1075-1080`: `list_sessions(...).unwrap_or_default()` turns a store error into an empty child list.
- `session.rs:3665-3688`: interrupt is `try_send` with a warn on failure, then an unconditional success reply.
- `core_proc.rs:560-566`: boot-queued inputs are popped and dropped on send failure, warn only, no client reply.
- `connection.rs:586-603` (OpenClient): `Err(_) => {}` for a failed re-attach, then `Ok(transport)`.
- `connection.rs:1812` advertises `Feature::Commands` while `commands()` errors at `:1900-1904` when no catalog was pushed.
- `operations.rs:845` (Margarita): `apply_pending_model` runs before the steer check, so a steer applies a pending model switch.
- `queue.rs:228-240`: a non-paused Local entry returns `true` without dispatching anything.

One correction: the queue-timeout claim is slightly off on mechanism. The 10 s timer is armed before the frame is sent (`session.rs:1876-1882`), not after. The consequence still stands: the core can act on the request after the daemon has already replied Timeout, because the reply races the core's processing rather than confirming it.

Also worth noting: the permission-subject behavior is not an accident. The docstring at `core-permissions.lisp:223-228` documents that a signalling subject yields NIL so pattern denies cannot match. It is fail-open by design, which makes it a policy decision to revisit rather than a bug to patch.

All six verifiers are still out. When they return I'll give you the full technical write-up with confirmed, refuted and corrected findings, plus whatever they caught that the first pass missed.

---

## Assistant

The OpenCode verifier is back, and it corrected three of the five claims I passed on to you.

Corrections:
- **Restart budget.** The resume notice and the terminalization were conflated. Resumes carry the "Continuing after restart" notice while attempts stay within the budget (default 10). The 11th count publishes a Failed/RESUME_EXHAUSTED state with no notice at all (`restart.ts:109`, `169-197`; `store.ts:100-104`).
- **Subagent report durability.** Not always durable first. At commit time, a missing parent, a stopping child or an inactive worker ancestor causes the background row to be deleted instead of written to the outbox. Delivery is best-effort only once the row exists, and a delivered report gets skip-and-acknowledged under those same conditions (`subagent-report.ts:90-99`, `131-148`, `184-225`).
- **Permission asks.** They live in a per-Location service map, not merely in process memory. Closing the service rejects them explicitly. The unattended ask-to-deny conversion only applies when the Unattended context is set; with it unset (the default), an ask pends indefinitely (`permission.ts:198`, `267-293`, `325-349`).

Confirmed as stated: the volatile SSE feed with overflow-to-failure, interrupt resolving at acceptance, and the compaction window handling. The MCP idempotency claim was narrowed: server hints only shape the Code Mode declaration, not the actual MCP call path. The model fallback claim was also narrowed: an unavailable session model errors immediately with no fallback.

One new finding worth carrying into the comparison: `Bus.configured` defaults to `persist: false`, so durable events advance sequences and run projectors but store no payload unless the embedder opts in (`bus.ts:205-206`, `395-445`). OpenCode's event log is durable by design only when configured.

Five verifiers still out: Lisp, daemon, OpenClient, Margarita, Claude Code.

---

## Assistant

Five of the six verifiers are back. The picture mostly holds, with these corrections and additions.

**Corrected, weaker than I said:**
- Claude Code queueing (`CC3`): ordinary queued user prompts are priority `later` and typically do not drain mid-turn at all. They wait for turn-end processing. Only `next`-priority attachments drain at tool-round boundaries.
- Margarita `M3`: the orphaned submission record is not permanent. Reopening the session runs `decide_recovery`, which settles or recovers it.
- Margarita `M6`: the no-snapshot hole is at the help and requests surface; several dispatch paths recheck a fresh snapshot.
- OpenClient `O4`: a reconnect through the same connector preserves the deferred agent via a shared `Arc`. It is lost on process restart, not on every reconnect.
- Daemon `D6`: the unarmed-timer hang is not reachable in production, because `spawn_session` always installs the self-channel. It is a test-actor path.
- Claude Code `CC7`: there is no root or non-sandbox refusal for bypass. Availability is a gate plus settings, while content-specific asks and safety checks still prompt.

**Corrected, worse than I said:**
- Daemon `D8`: the client is already told success before its input is queued, so a flush failure leaves a false success, not merely an unanswered request (`session.rs:3183-3191`, `core_proc.rs:560-566`).

**New findings worth the deep dive:**
- **Child approval relay can silently lose prompts.** `forward_prompt_to_parent` is an unlogged `try_send`; a full parent channel means the approval never appears (`children.rs:1182-1201`). High.
- **OpenClient caps pending prompts at 16 and silently drains the oldest**, which then can never be answered (`transport.rs:106`, `156-159`). High.
- **Margarita's permission dialog labels a prompt with the viewed session, not the request's session** (`draw.rs:1152-1159`). Medium, inferred.
- **OpenCode's bus persistence is opt-in**, and a single SSE encoding failure fails every subscriber (`bus.ts:205-206`, `event-feed.ts:59-70`).

The highest-risk untested areas the verifiers named: amaretto's core-to-daemon tool execution trust boundary (`fsops`, `resources`, `procs`, `fetch`), OpenClient's wire transport, and Claude Code's CONTEXT_COLLAPSE subsystem.

The Lisp verifier is the last one out. When it lands I'll write the consolidated technical analysis, with each finding marked confirmed, partial or refuted, and the corrections folded in rather than appended.

---

## Assistant

All six verifiers are back. Sixty-five claims were checked independently against the code: none was refuted outright, 46 were confirmed as stated, and 19 were partially wrong, mostly in details rather than mechanism. Two corrections raise severity, several lower it. Here is the consolidated account with the corrections folded in.

## The verdict

The stack's real failure shape is not missing features. It is state that is inferred rather than observed, and replies that acknowledge rather than settle. Every high-severity finding sits on one of those two, or on a replay boundary where in-memory state and the event log disagree.

## Where my earlier account was wrong

- **Claude Code queueing.** Ordinary queued user prompts are priority `later` and normally wait for turn-end processing. Only `next`-priority items drain at tool-round boundaries. I overstated how much mid-turn input joins.
- **Daemon boot input.** Worse than I said: the client is replied success before the frame is even queued (`session.rs:3183-3191`). A flush failure is a false success, not an unanswered request.
- **OpenClient deferred agent.** It survives a reconnect through the same connector via a shared `Arc<DeferredAgents>`. It is lost on process restart or a new connector.
- **Margarita orphaned submission.** Not permanent. Reopening the session runs `decide_recovery`, which settles it if the transcript already shows it or recovers it for review.
- **Permission subject failure.** Narrower than I said. A signalling subject stops only rules with a glob match; match-less rules still match, and never-prompt, always, classifier, grants, allow rules and auto are still evaluated before the default (`core-permissions.lisp:237-248`, `652-710`).
- **Shell fallback without `core-resources`.** Still passes `:detachable t`, so interrupt promotes rather than kills. The divergence is narrower than "different detach semantics".
- **Compaction failure.** It also emits a live `compaction.failed` event, not just a warn notice, and non-overflow reasons retry once with the plain-text fallback (`core-compaction.lisp:1018-1020`, `1124-1125`).
- **Daemon unarmed prompt timer.** The hang is a test-actor path; production always installs the self-channel.
- **OpenCode reference.** Seven of its ten claims needed narrowing: the resume notice and the terminal failure were conflated, the subagent outbox is skipped entirely under some commit conditions, permission asks are per-Location rather than process-local, and the unattended ask-to-deny conversion only applies when the Unattended context is set.

## What survives, grouped by mechanism

### Inference in place of observation

`query_info` maps a failed `try_send`, a timeout, a closed channel and an error reply all to `None` (`children.rs:948-958`). `handle_children` then substitutes a NoCore/Idle record with no last turn (`:1084`). A `query_state` function that does distinguish busy exists at `:907-919` and is not used here. The Lisp result path reads "no core, no last turn" as an exit, so one 500 ms miss ends the wait and prints `agent core exited unexpectedly` for a live child.

The same pattern repeats: `list_sessions(...).unwrap_or_default()` (`:1075-1080`), `Err(_) => {}` on re-attach (`connection.rs:586-603`), `unwrap_or(true)` for provider auth (`:1880-1893`), `is_none_or` for queue visibility (`queue.rs:56-62`), a stale saved profile preferred over the live daemon (`startup.rs:266-285`), and `goal_state` returning `None` via `value.text.as_ref()?` before it reaches the Achieved arm (`catalog.rs:352-368`). In each case a failure is converted into a plausible normal state.

### Acknowledgement mistaken for settlement

Interrupt is a `try_send`; the failure is logged and the handler still replies success (`session.rs:3665-3688`). Queue cancel and update hand the frame to the core, arm a 10 s timer, and on Timeout drop the pending entry with no retraction; a late core effect is discarded while the client was told Timeout (`:1867-1887`, `2200-2211`). OpenClient binds the daemon's `false` replies to `let _:` and returns `Ok(())` (`connection.rs:2120-2171`). `Feature::Commands` is advertised while the catalog errors until a push (`:1812`, `1900-1904`), and `pending_compactions` fabricates an empty queue (`:2174-2184`). Margarita consumes the steer key and dispatches nothing for a non-paused Local entry (`queue.rs:228-240`).

### Replay and durability boundaries

A subagent's permission ceiling is set only by the first replayed `CONFIG-CHANGED`. Before it, `set-mode`'s rank check is skipped entirely, so a child can raise its mode above its creation mode in that window (`core-permissions.lisp:585-588`, `607-619`, `950-957`). This one is more serious than the first pass said: it is a privilege window, not just a missing ceiling.

Other boundaries: the crash-loop guard is an in-memory `VecDeque` that resets on restart (`session.rs:966`, `core_proc.rs:231-241`); the watchdog is live-only and its counters reset per turn (`core-watchdog.lisp:389-419`); a failed plugin event during replay is logged, but the dispatch watermark advances anyway, so it is never retried (`mount.lisp:255-279`, `641-649`); attach replay silently clamps to 2000 events and 6 MiB with a best-effort notice (`session.rs:1483`, `1510-1534`); message lookup only sees that same 2000-event window; catalog paging caps at 10,000 and reports a false end; subagent jobs cap at 64; watches at 8; the inbox at 1024, dropping the newest; and OpenClient's transport holds at most 16 pending prompts, silently draining the oldest, after which they can never be answered (`transport.rs:106`, `156-159`).

### Trust boundaries

Three new findings matter here, all read-only static evidence:

- **Child approval relay can lose prompts.** `forward_prompt_to_parent` is an unlogged `try_send` on a 256-deep channel (`children.rs:1182-1201`). A full or closed parent channel means the approval never appears, and its resolution is lost too.
- **The reader's dispatch is unguarded.** `pump` tail-calls `dispatch-frame` inside the same `handler-case` that guards `read-frame`, but the helpers it calls are not individually guarded (`reader.lisp:100-123`, `239-262`). A signal in one frame's handling can terminate the reader and shut the session down as a protocol error instead of dropping one frame. Inferred, not executed.
- **Partial plugin loads can mount.** Changed system plugins load per file with failures caught and boot continuing; nothing rolls back definitions from a file that signalled part-way (`loader.lisp:925-972`). A half-loaded plugin can change every downstream guarantee with only a warn notice. Inferred.

And one scope gap that matters more than any single item: the core-to-daemon tool execution surface (`fsops`, `resources`, `procs`, `fetch`) was never audited. The daemon executes core tool calls with the user's privileges, and root-cwd confinement there is the real trust boundary. OpenClient's wire transport (`transport.rs`) is the equivalent blind spot on the client side, Margarita's cross-session attribution is the TUI's, and Claude Code's CONTEXT_COLLAPSE and OpenCode's Code Mode execution are the references'.

## Against the references, corrected

- **Subagents.** OpenCode spawns in background and hands back an id; Claude Code's Agent tool is concurrency-safe and backgroundable. The stack defaults to a foreground call, serializes spawn calls, and does not wake the parent by default. This remains the largest product gap, and it is a design choice in `core-agents.lisp`.
- **Interrupt.** The stack has the broadest cancellation when the frame lands: it cancels provider HTTP, cancels scripts, kills only request-owned procs while promoting detachable ones, and holds queued input. Claude Code's is cooperative at tool start; OpenCode's resolves at acceptance.
- **Recovery.** The stack replays the log idempotently and never re-executes a tool. OpenCode resumes with a 10-attempt budget and at-least-once side effects. Claude Code has no automatic in-flight recovery.
- **Permissions.** The stack is the most layered on paper, but the ceiling window and the glob-rule blind spot are real fail-open paths. Claude Code still prompts for content-specific asks even in bypass, and refusals are settings-driven, not root-driven as I said. OpenCode denies pending asks when the service closes, and only converts unattended asks to deny when configured.

## If you fix five things

1. Child liveness: use the busy-aware query and propagate the store error. It closes the false death reports.
2. Prompt delivery: the approval relay `try_send` and the 16-prompt transport cap. A prompt must never be silently lost.
3. Success semantics: interrupt, queue timeout, boot input and reconnect should return typed outcomes, not unconditional success.
4. The subagent ceiling window: apply the creation ceiling from session metadata, not from replay order.
5. Replay watermark: do not advance past a plugin event that failed.

The good news is these are narrow and testable. The bad news is each one is a place where the system currently tells you it worked.
