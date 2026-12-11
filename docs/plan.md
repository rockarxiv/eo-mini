# EO Mini — design

*December 11, 2026. The plan for EO Mini, a separate application and repository that tries EO's "instructions MCP" idea on its own. "EO Mini" and the command `eom` are working names. No code yet.*

## 1. The idea

EO Mini is **the control**, and the agent is **the engine**.

- **EO Mini decides.** It holds the pipeline, knows which step comes next, writes each step's brief, says exactly what the answer must look like (a JSON schema), checks the answer, verifies what it can for itself, and routes the item. Nothing moves an item but EO Mini.
- **The agent drives.** There is no EO Mini process running in the background. The agent session the person is already in (Claude Code or Codex) calls EO Mini's MCP tools in a loop: "what's next?", spawn the subagent it is told to spawn, hand the answer back, ask again. When the agent stops calling, nothing moves.

So EO Mini is a library of decisions behind an MCP server plus a small CLI. It owns no agent processes, no sign-ins, no runtimes and no desktop window.

Because nothing runs between calls, every call also does EO Mini's own housekeeping first: run any script step that is due, run any pull-request check that is due, expire leases that ran out. Then it answers.

## 2. What it is and isn't, compared with EO

| | EO | EO Mini |
|---|---|---|
| Who starts agents | EO spawns Claude Code / Codex | The person's agent spawns its own subagents |
| Who decides the next step, the schema, the route | EO | EO Mini |
| Background process | Desktop app with a scheduler tick | None. Work happens inside tool calls |
| UI | Electron/Tauri app, board, chat | None at first. CLI `eom status` and the agent's chat |
| Memory | Selected per run, learning review, consolidation | None. Subagents get only their brief |
| Scripts | Approved JS modules in a Node host | Approved executables, any language, JSON in and out |
| Organisation mode, Jira, gallery, assistant | Yes | No |

**What it reuses from EO** (Apache 2.0, same owner, so copying is fine with the NOTICE kept):
- Routing rules: `packages/engine/src/routing.ts` (148 lines), or its Rust port `rust/routing-rs`.
- Dependency graph: `packages/engine/src/dag.ts` / `rust/dag-rs` (cycles, ready set).
- Pipeline validation ideas: `pipelineValidation.ts` / `rust/pipelinevalidation-rs`, cut down to the four step kinds below.
- The seeded-context shape from `context.ts` §7.5: item, newest comment per step, human comments since, a census of what was left out.
- The pull-request watch and reply logic: `packs/developer/forge/watchPullRequest.ts` (995 lines), `replyOnPullRequest.ts`, `openPullRequest.ts`, rewritten as shipped scripts.
- The verifier for `implement`: commits beyond base, clean tree, tests ran.
- Rules that proved themselves: only the engine writes an item's step, `run_events` is append-only, escalation ends the run, verify rather than trust, every guard ends in a comment.

## 3. Shape of the system

```
 Person's agent session (Claude Code / Codex)  ─── the engine
   │ MCP (stdio): next · submit · brief · decide …
   ▼
 eom mcp  (one process per agent session, started by the agent's MCP config)
   │
   ├─ control: pipeline YAML · routing · schemas · verification · leases
   ├─ scripts: runs approved script steps (worktree, open PR, watch PR, tests)
   └─ store: SQLite in ~/.local/share/eom/<project>.db (WAL, so several sessions can share it)
   ▲
   │ MCP (same server): brief · submit · ask · heartbeat   (by order id)
 Subagent (implementer, reviewer, planner …)  ─── a worker for one step
```

- **Transport:** stdio. The agent's MCP config starts `eom mcp`. No port, no token, nothing to keep running.
- **Where things live:** pipeline definitions are committed in the person's repository under `eom/` (so the agent can read and edit them and they travel with the code). Runtime state (items, runs, leases, events) is in a SQLite file per project in the user's data folder. Worktrees go to `~/.eom/worktrees/<KEY>`.
- **Several sessions at once:** each has its own `eom mcp` process; they share the database, and leases stop two sessions taking the same order.

## 4. Pipelines

A pipeline is a YAML file. Four step kinds, as in EO, with EO's "keep checking" folded in as a fifth for clarity:

| Kind | Who does it | Example |
|---|---|---|
| `agent` | A subagent the driver spawns | implement, review, plan replies |
| `script` | EO Mini runs an approved executable | create worktree, run tests, open PR |
| `watch` | EO Mini runs a script check every N minutes, on calls | watch PR |
| `person` | The person decides, through the driver | approve a plan, merge |
| `done` | Terminal | Done, Abandoned |

```yaml
# eom/pipelines/delivery.yaml
name: Delivery
steps:
  - id: worktree
    kind: script
    run: eom:worktree           # shipped script
    routes: { done: implement, failed: person-attention }

  - id: implement
    kind: agent
    role: implementer
    action: implement           # names a schema and a brief template
    verify: [commits, clean-tree, tests]
    routes: { done: review, needs_input: person-attention }

  - id: review
    kind: agent
    role: reviewer
    action: review
    isolation: sealed           # see §7
    routes: { approved: open-pr, changes_requested: implement }

  - id: open-pr
    kind: script
    run: eom:open-pr
    routes: { opened: watch-pr, failed: person-attention }

  - id: watch-pr
    kind: watch
    run: eom:watch-pr
    every: 5m
    give_up_after: never
    routes:
      merged: done
      changes_requested: plan-replies
      checks_failed: implement
      conflict: implement

  - id: plan-replies
    kind: agent
    role: implementer
    action: plan_comment_response
    routes: { planned: approve-plan }

  - id: approve-plan
    kind: person
    results: [approved, rejected]
    routes: { approved: implement, rejected: watch-pr }

  - id: done
    kind: done
```

`eom validate` checks it the way EO's validator does: every declared result is routed, every route points somewhere, no unapproved script, a schema exists for every action.

**Actions** (`implement`, `review`, …) live in `eom/actions/<name>.yaml`: the brief template, the JSON schema of the answer, and the results the answer maps to. EO Mini ships defaults; a project can override them.

## 5. The MCP tool surface

### For the driver

| Tool | What it does |
|---|---|
| `project_status()` | Items, the step each is on and what each is waiting on, in the same words the router uses. |
| `item_create(title, body, pipeline?, fields?)` | Files an item; returns its key. Refuses if the pipeline's entry rules aren't met. |
| `next(item?, wait_seconds?)` | Does due housekeeping, then leases the next order the driver should act on and returns an **instruction** (below). With `wait_seconds`, waits up to that long for one. |
| `decide(item, result, comment, said_by_person: true)` | Records a person's decision on a `person` step. The driver may only call it with the person's own words (the skill says so; §9 covers how much that can be enforced). |
| `release(order_id, reason)` | Gives an order back. |

### For the worker (scoped to one order)

| Tool | What it does |
|---|---|
| `brief(order_id)` | Instructions, the item's seeded context, working directory, and the answer schema. |
| `item_detail`, `comments_read`, `attachment_read` | Read more of the item on demand, as EO's `eo` server does. |
| `submit(order_id, answer)` | Validates against the schema. On errors, returns the list and keeps the order open. On success: runs the step's verification, posts the answer as a comment, routes the item, and returns where it went. |
| `ask(order_id, question)` | Ends the order as waiting on the person. The driver sees `needs_person` on its next call. |
| `heartbeat(order_id)` | Keeps the lease alive on long work. |

### What `next` returns

```jsonc
// spawn a worker
{ "kind": "spawn_subagent", "order_id": "o_81", "item": "EOM-12",
  "role": "implementer", "isolation": "in_session",
  "subagent_type": "eom-implementer",
  "prompt": "You are working order o_81. Call eom.brief(\"o_81\") first. Work only in the directory it names. Finish by calling eom.submit.",
  "lease_expires": "2026-12-11T09:15:00Z" }

// same, but run sealed (§7)
{ "kind": "run_sealed", "order_id": "o_82", "command": ["eom", "run-sealed", "o_82"] }

// EO Mini is doing its own part (a script still running)
{ "kind": "eom_working", "item": "EOM-12", "doing": "running tests", "retry_after_s": 30 }

// the person has to say something
{ "kind": "needs_person", "item": "EOM-12", "question": "…", "results": ["approved", "rejected"] }

// nothing to do yet
{ "kind": "waiting", "items": [{ "item": "EOM-12", "on": "PR review", "next_check": "…" }], "retry_after_s": 300 }

// everything finished
{ "kind": "idle" }
```

The driver's whole job is a `switch` on `kind`. That is what the driver skill teaches.

## 6. One lap, end to end

1. Person: "Add rate limiting to the upload endpoint." The driver calls `item_create` → `EOM-12`.
2. Driver: `next()`. EO Mini runs the `worktree` script inline, routes to `implement`, leases order `o_81`, returns `spawn_subagent`.
3. Driver spawns the `eom-implementer` subagent with the prompt verbatim. The subagent calls `brief`, works in the worktree, calls `submit`.
4. EO Mini validates the answer, checks commits, clean tree, and runs the test command itself. Passes → comment posted → routed to `review`.
5. Driver: `next()` → `run_sealed` for the reviewer. The driver runs the command; the sealed reviewer submits `approved`.
6. Driver: `next()`. EO Mini runs `open-pr` inline (pushes, opens the PR through `gh`), routes to `watch-pr`, returns `waiting`.
7. Driver: `next(wait_seconds=300)` repeatedly. Each call runs the PR check if due. A reviewer asks for changes → routed to `plan-replies` → `spawn_subagent`.
8. The plan reaches `approve-plan` → `needs_person`. The driver asks the person in chat and calls `decide` with their answer.

## 7. Subagents: keeping them clean

EO Mini has **no memory system**, so there is nothing of its own to keep out. A subagent's whole view of EO Mini is its brief and the item read tools.

What can still leak is the **host's** context: the project's `CLAUDE.md`, the person's own MCP servers, skills and hooks, and Claude Code's auto-memory. EO Mini offers two levels per step (`isolation:` in the pipeline):

| Level | How | What it keeps out | When |
|---|---|---|---|
| `in_session` (default) | The driver spawns a subagent from the shipped definition (`.claude/agents/eom-implementer.md`), passing only the order id. The subagent fetches its own brief. | The driver's conversation and any paraphrase of the brief. Tool list limited by the definition. Host config may still reach it (to measure). | Implementer, planner: fast, cheap, visible in the session. |
| `sealed` | The driver runs `eom run-sealed <order>`, which starts a fresh headless CLI with no setting sources, only EO Mini's MCP server, auto-memory off, in the item's worktree. | Everything but the brief and EO Mini's tools. | Reviewer (its value is a fresh read), or any step you want held to "it has only what EO gave it". |

`sealed` means EO Mini starts a process again, but only when the driver asks it to on that order, and only for that one turn. It is the opt-in exception, not the engine.

Whatever the level, the answer still goes through EO Mini's verification, so a subagent that cut corners on an `implement` step is caught.

## 8. Scripts

**EO Mini runs scripts, not the agent.** Control stays with EO Mini, and a script's result is something EO Mini can trust only if it ran it.

- **What a script is:** any executable (shell, Python, Node, a binary) in `eom/scripts/` or shipped as `eom:<name>`. It reads one JSON object on stdin (item, step inputs, worktree path, secrets it declared) and writes one JSON object on stdout: `{ "result": "opened", "comment": "…", "news": [...] }`. A `watch` script may answer `{ "result": "waiting", "news": [...] }`.
- **Manifest:** `eom/scripts/<name>.yaml` declares its results, inputs, secrets and a time limit.
- **Approval:** a script runs only once its exact content hash is approved, and any edit withdraws approval. Approving is the person's act: `eom script approve <name>` asks for confirmation on an interactive terminal, so an agent's non-interactive shell can't approve on its own. (A determined agent could get round this; it's a speed bump with a record, not a lock.)
- **Short or long:** a script with a limit under about 60 seconds runs inside the call. A longer one is started detached, its PID and output recorded, and `next` answers `eom_working` until it finishes.
- **Secrets** are stored by EO Mini (OS keychain where available) and passed only to the scripts that declare them. They never appear in a brief.
- **Shipped scripts:** `worktree`, `verify` (commits, clean tree, tests), `open-pr`, `watch-pr`, `reply-pr`, `cleanup-worktree`. They need `git` and `gh` (or `glab`).

Trade-off accepted: the agent and EO Mini must be on the same machine, because EO Mini needs to see the worktree. Cloud agents are out of scope for the first version.

## 9. How PR review reaches the agent

Two parts: **noticing** and **waking**.

**Noticing** is EO Mini's job, and it reuses EO's PR watch: the `watch-pr` script reads the PR through `gh` and answers `merged`, `closed`, `conflict`, `checks_failed`, `changes_requested`, `author_commented`, `others_commented` or `waiting`, posting each comment once. Since there's no background process, the check runs when it is due *and* someone calls EO Mini. Three ways to make sure someone calls:

| Option | How | Good | Bad |
|---|---|---|---|
| A. **Long-poll in the session** (default) | The driver keeps calling `next(wait_seconds=300)`. The call waits server-side and runs the PR check when due. | Nothing extra to install. Picks up a review within one check interval. | Only while a session is open. Each 5-minute cycle costs a short model turn. MCP tool timeouts limit how long one call can wait. |
| B. **`eom watch` in a terminal** | A tiny optional loop that only runs due checks and expiries, and prints or sends a desktop notification when an item needs an agent. | Notices while no agent is open. | Notices, doesn't wake: the person still opens a session and says "continue". |
| C. **`eom wake`** (opt-in) | Same loop, but when an agent order is queued and no session holds a lease, it starts a headless driver: `claude -p "/eom-drive"`. | Fully unattended, e.g. overnight. | EO Mini launches an agent session again, uses the person's sign-in, and spends without anyone watching. |

GitHub webhooks need a public address, which a local tool doesn't have, so they're left for later (a GitHub App or relay could feed `eom watch`). MCP server notifications don't make current clients start a turn, as far as I know, so they can't wake an agent today.

**Recommendation:** A by default, B documented, C behind an explicit setting with a spending cap.

## 10. Repository layout

```
eo-mini/
├─ README.md               for people: what it is, why, a 60-second demo
├─ INSTALL.md              for agents: the install procedure, step by step (§11)
├─ AGENTS.md               for agents working ON this repo; first line points installers to INSTALL.md
├─ CLAUDE.md               one line: see AGENTS.md
├─ docs/
│  ├─ concepts.md          control vs driver, orders, leases, steps
│  ├─ mcp-tools.md         every tool, arguments, returns, errors (generated from the code)
│  ├─ pipelines.md         YAML reference, validation rules, examples
│  ├─ scripts.md           the stdin/stdout contract, manifests, approval
│  ├─ isolation.md         in_session vs sealed, what each keeps out
│  └─ troubleshooting.md
├─ skills/                 installed into the agent by `eom install-skills`
│  ├─ eom-drive/SKILL.md
│  ├─ eom-work/SKILL.md
│  ├─ eom-pipelines/SKILL.md
│  ├─ eom-scripts/SKILL.md
│  └─ eom-setup/SKILL.md
├─ agents/                 subagent definitions, installed the same way
│  ├─ claude/eom-implementer.md, eom-reviewer.md, eom-planner.md
│  └─ codex/…              whatever Codex supports (to check)
├─ templates/
│  ├─ pipelines/delivery.yaml, minimal.yaml
│  └─ actions/implement.yaml, review.yaml, plan_comment_response.yaml
├─ scripts/                shipped script steps (eom:worktree, eom:open-pr, eom:watch-pr …)
├─ src/ or crates/         the server and CLI (§13 decision 2)
├─ tests/                  unit tests + an end-to-end test with a scripted fake driver
└─ .github/workflows/      ci.yml, release.yml (prebuilt binaries)
```

## 11. The agent-facing install guide (`INSTALL.md`)

Written as instructions to an agent, numbered, each step with a check. Outline:

1. **Check prerequisites.** `git --version`, `gh auth status` (or `glab`). If `gh` isn't signed in, stop and ask the person to sign in; don't do it for them.
2. **Install the binary.** Prebuilt release for the OS and CPU, checksum verified; or build from source. Put it on PATH. Check: `eom --version`.
3. **Register the MCP server** with the agent it is running in:
   - Claude Code: `claude mcp add eom --scope user -- eom mcp`
   - Codex: add `[mcp_servers.eom] command = "eom" args = ["mcp"]` to its config.
   Check: the agent lists `eom` tools (may need a session restart; tell the person).
4. **Install skills and subagent definitions:** `eom install-skills --agent claude|codex --scope user|project`. Check: the skills appear in the agent's list.
5. **Set up a project** (only if the person named a repository): `cd <repo> && eom init`, which writes `eom/pipelines/delivery.yaml`, `eom/actions/` and adds `eom/` to the repo, and asks for the test command. Check: `eom validate`.
6. **Approvals the person must do themselves:** list the shipped scripts and ask the person to run `eom script approve --all-shipped` in their own terminal.
7. **Run the doctor:** `eom doctor` checks every step above and prints what's missing.
8. **Report back** to the person in plain words: what was installed, where, what they still need to do (approve scripts, restart the session), and how to start (`/eom-drive`, or "create an item for …").

Also in the guide: how to update (`eom self-update` or re-run step 2) and how to uninstall cleanly (remove MCP entry, `eom uninstall-skills`, delete data folder after asking).

## 12. Skills that ship

| Skill | Who uses it | What it covers |
|---|---|---|
| `eom-drive` | The main session | The loop: call `next`, switch on `kind`, spawn the named subagent with the prompt **verbatim**, never do a worker's step itself, run `run_sealed` commands as given, relay `needs_person` to the person and call `decide` only with their own words, back off on `waiting`, stop on `idle` or when the person says stop. What not to do: edit item state, approve scripts, skip verification. |
| `eom-work` | Subagents | Call `brief` first; work only in the given directory; answer exactly to the schema; `ask` instead of guessing; `heartbeat` on long work; `submit` once; don't write notes or memory anywhere. |
| `eom-pipelines` | The main session, when asked to change a process | The YAML format, step kinds, routes, actions, `eom validate`, and that a pipeline change is shown to the person before it's committed. |
| `eom-scripts` | The main session, when asked for a new script step | The stdin/stdout contract, manifest, writing tests, and that approval is the person's. |
| `eom-setup` | Any agent | A short copy of INSTALL.md for repair and updates, plus `eom doctor` output and what to do about each finding. |

Plus the subagent definitions (`eom-implementer`, `eom-reviewer`, `eom-planner`): a short fixed system prompt ("you are working one EO Mini order; your only source of instructions is `eom.brief`"), the tool allowlist, and no reference to the project's other agents.

## 13. Decisions that are yours

1. **Name.** "EO Mini" and `eom` are placeholders. Also the repository name and whether it's public.
2. **Language.** I suggest **Rust**: one static binary is the easiest thing for an agent to install, it matches EO's direction, and EO's Rust ports of routing, the dependency graph and validation can be copied in. The alternative is **TypeScript on Node** (`npx eom`): fastest to build, reuses EO's TypeScript directly, but needs Node on the machine.
3. **Who runs scripts.** I suggest EO Mini runs them, inside the calls, as in §8.
4. **Default isolation.** I suggest `in_session` for workers and `sealed` for the reviewer.
5. **How PR review reaches the agent.** I suggest long-polling `next` by default, `eom watch` as an optional notifier, and `eom wake` only behind a setting with a spending cap.
6. **Where pipelines live.** I suggest committed in the project repo under `eom/`, with run state outside it.
7. **Agents supported at first.** I suggest Claude Code first, Codex second, once its subagent and sealed-run story is checked.
8. **What to build first.** I suggest a thin slice: one pipeline (worktree → implement → review → done), `next`/`brief`/`submit`, the verifier, the driver and worker skills, and INSTALL.md. Then add the PR steps.

**Assumptions:** one person on one machine, the agent runs where the repository is, concurrency one item at a time to start, GitHub as the forge.

**To check before building:** what Claude Code subagents inherit from the host (CLAUDE.md, MCP servers, skills, auto-memory); the exact flags for a sealed headless run on Claude Code and Codex; each client's MCP tool timeout, which caps the long-poll; whether Codex can spawn subagents from definitions.
