# How EO runs agents and scripts today

*A map of the parts of EO (github.com/rockarxiv/Engineering-Orchestrator) that EO Mini borrows ideas or code from, as of December 11, 2026. Section numbers (§) refer to EO's ARCHITECTURE.md.*


## The loop

| Stage | Where | What happens |
|---|---|---|
| Decide | `packages/engine/src/scheduler.ts` (`tick`), called from `apps/desktop/src/main/engine.ts` | Pure function over items, steps, agents, active runs and caps. Returns what may dispatch, or a named blocker (`open_dependency`, `awaiting_input`, `watching`, `run_active`, …). ARCHITECTURE.md §5.2. |
| Prepare | `apps/desktop/src/main/supervisor/runSupervisor.ts` (13,193 lines) | Resolves the workspace (git worktree per item), assembles the context, selects memory, builds the tool directory. §6.1. |
| Run | `packages/core/src/agent-provider.ts` → `providers/claude.ts` (Agent SDK) / `providers/codex.ts` (`codex app-server`) | `start(options)` / `resume(threadId, message)` return an event stream. Options carry instructions, context, cwd, output schema, tool surface, skills. Permission prompts are off; EO constrains by what it *gives*. §12.2. |
| Check | supervisor + the workspace kind's verifier | Answer validated against the action's schema (re-prompted on errors). For `implement`, the git kind checks commits exist, tree is clean, the test command ran, no file copied from another item. §6.1, §19.2. |
| Settle | `resolveRoute` (`packages/engine/src/routing.ts`) → `transitionItem` | The answer becomes a result key, the route table says where the item goes. Only the engine writes `items.stepId` (invariant 1). |

Everything is logged to the append-only `run_events` table, which is what makes crash recovery work (§6.2–6.3).

## What an agent gets

- **Seeded context** (`assembleContext`, §7.5): item title, body, fields, files; workspace; dependency keys; the newest comment from each step passed; human comments since this agent last ran; a census of what was left out. The rest is one tool call away.
- **The `eo` MCP server**, started per turn (§13.1; Rust version at `rust/eo-mcp-server`): `item_detail`, `comment_read`, `comment_search`, `attachment_read`, and by grant `comment` (posting and escalating), `memory_note`, `thread_read`.
- **Memory** (§7.5): EO's own `memories` table, selected per dispatch by a small-model side call, appended as a section; agents write with `memory_note`; a learning review forks the finished thread to propose notes; consolidation tidies scopes. Claude Code's own auto-memory is switched off (`CLAUDE_CODE_DISABLE_AUTO_MEMORY=1`, §12.4).
- **Lockdown** (§12.4–12.5): Claude gets only the project's settings, strict MCP config and EO's generated plugin directory; Codex gets its own `CODEX_HOME` per agent and item.
- **Thread reuse** (§6.4): the implementer keeps one conversation per item; the reviewer starts fresh each time.

## Scripts and EO's own steps

- **Builtins** run in the main process: `open_pull_request`, `watch_pull_request`, `reply_on_pull_request`, `index_repository` (`packs/developer/builtins.ts`, §19.2).
- **Modules** are person-approved JavaScript run in a child process, `modules/moduleHost.mjs` (4,760 lines), with a `ctx` of declared needs: item reads, `comment`, `attach`, `createItem`, `exec` limited to named binaries, secrets. Approval requires passing tests (§4.6).
- **Keep checking** is how a step waits on the outside world: a builtin or module runs a short check every N minutes, recorded on `item_watches`, answering `waiting` or a result key (§4.2).

## Escalation and waiting

An agent asks a person through the `comment` tool with `blocking` and a mention. The run ends as `awaiting_input` with its thread kept; a reply resumes the thread as a new attempt (§7.3, invariant 9). Nothing holds a process open waiting for a person.

## EO already has an outward MCP server

`apps/desktop/src/main/mcpHost/` (§13.2) serves another program on `127.0.0.1` with a bearer token: about 150 tools, including `items_list`, `item_get`, `item_decide`, `comment_post`, `work_submit_ticket`, `work_submit_plan`, `runs_list`, `run_events`, `pipeline_save`, and the `eo_guide` family. It drives EO the way the window does, through the same IPC handlers. What it cannot do today is *be the agent* for a step. That is the gap this design fills.

## Where the Rust port is heading

*Note (December 11): the `rust/` paths below are on EO's `rust` branch, not `main`. The crates there are generated bridges that copy JavaScript behaviour over JSON values, so EO Mini, written in Rust, uses EO's TypeScript as its reference rather than copying them (plan §2).*

`rust/CORE.md`: the end state is a Tauri shell hosting `eo-core` (a single-threaded actor that owns the database and state), `eo-providers` (both adapters, already in `rust/eo-provider-host`), `eo-mcp-host` and `eo-pack-developer`. Node survives only as `node moduleHost.mjs` per module run. This matters here: the provider boundary is already a process protocol (`eo-provider-host/PROTOCOL.md`), which is exactly the seam an `external` backend plugs into.

---

