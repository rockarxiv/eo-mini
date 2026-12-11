# EO Mini — design

*December 11, 2026. The plan for EO Mini, a separate application and repository that tries EO's "instructions MCP" idea on its own. "EO Mini" and the command `eom` are working names. No code yet.*

## 1. The idea

EO Mini is **the control**, and the agent is **the engine**.

- **EO Mini decides.** It holds the pipeline, knows which step comes next, writes each step's brief, says exactly what the answer must look like (a JSON schema), checks the answer, verifies what it can for itself, and routes the item. Nothing moves an item but EO Mini.
- **The agent drives.** There is no EO Mini process running in the background. The agent session the person is already in (Claude Code or Codex) calls EO Mini's MCP tools in a loop: "what's next?", spawn the subagent it is told to spawn, hand the answer back, ask again. When the agent stops calling, nothing moves. Work that waits on the outside world, like a pull request review, comes back through a small watch the agent schedules for that item (§9).

So EO Mini is a library of decisions behind an MCP server plus a small CLI. It owns no agent processes, no sign-ins, no runtimes and no desktop window.

Because nothing runs between calls, every call also does EO Mini's own housekeeping first: run any script step that is due, expire leases that ran out, and notice watches that stopped ticking. Then it answers. It never holds a call open to wait.

## 2. What it is and isn't, compared with EO

| | EO | EO Mini |
|---|---|---|
| Who starts agents | EO spawns Claude Code / Codex | The person's agent spawns its own subagents |
| Who decides the next step, the schema, the route | EO | EO Mini |
| Background process | Desktop app with a scheduler tick | None. Work happens inside tool calls; waiting work comes back through a watch the agent schedules |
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
| `watch` | EO Mini runs a check script each time the agent's watch for that item ticks (§9) | watch PR |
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
    every: 10m                  # how often the agent's watch ticks (§9); 10m is the default
    give_up_after: never
    routes:
      merged: done
      closed: done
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
| `next(item?)` | Does due housekeeping, then leases the next order the driver should act on and returns an **instruction** (below). Never waits: if nothing is ready it says so at once. |
| `watch_registered(watch, host, host_id)` | Records the watch the driver just created for an item: EO Mini's watch token, where it runs (`watcher-thread` or `main-thread`, on `claude` or `codex`), and the scheduler's own id. Answers `ok`, or `remove_watch` if the item already has a live watch. |
| `watch_removed(watch)` | Confirms the driver deleted a watch EO Mini told it to remove. |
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

### For a watch tick

| Tool | What it does |
|---|---|
| `tick(watch)` | Called by the watch each time it fires. Runs the item's check if it is due, routes the item, and answers at once: `nothing` (stop now), an instruction for this item only (the tick acts on it like a driver, then calls `tick` again), or `remove_watch`. |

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

// the item now waits on something outside (a PR review): schedule a watch for it
{ "kind": "set_up_watch", "item": "EOM-12", "watch": "w_7", "every": "10m",
  "tick_prompt": "EO Mini watch w_7 for EOM-12. Call eom.tick(\"w_7\") and do what it returns. If it returns nothing, stop at once.",
  "then": "Create the watch with this host's scheduler, then call eom.watch_registered(\"w_7\", host, host_id)." }

// the watch is no longer needed (item done), or this one isn't the live watch
{ "kind": "remove_watch", "watch": "w_7", "host_id": "a1b2c3d4", "reason": "merged" }

// nothing for the driver now: stop calling; the watches will bring work back
{ "kind": "waiting", "items": [{ "item": "EOM-12", "on": "PR review", "watched_by": "w_7" }] }

// a tick's answer when there is nothing to do: end the tick
{ "kind": "nothing" }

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
6. Driver: `next()`. EO Mini runs `open-pr` inline (pushes, opens the PR through `gh`), routes to `watch-pr`, and returns `set_up_watch` for `EOM-12`: watch token `w_7`, every 10 minutes, with the prompt each tick runs.
7. The driver starts a small watcher thread for `EOM-12` with its own heartbeat (§9), calls `watch_registered("w_7", "claude/watcher-thread", "a1b2c3d4")`, then `next()` → `waiting`. It stops. Nothing sits waiting in the session.
8. Every 10 minutes the watch fires and calls `tick("w_7")`. EO Mini runs the PR check. Most ticks get `nothing` and end in one short turn.
9. A reviewer asks for changes. The tick's check routes the item to `plan-replies`, and the same `tick` call answers `spawn_subagent`. The tick does it as a driver would, then calls `tick` again.
10. The plan reaches `approve-plan` → `needs_person`. The tick puts the question where its host shows results and stops; later ticks get `nothing` while the item waits. The person answers in any session, which calls `decide`.
11. The PR is merged. The next tick routes the item to `done` and gets `remove_watch`. The agent deletes the watch and calls `watch_removed("w_7")`.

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

EO Mini never starts an agent on its own, never holds a call open to wait, and needs no stop hook. Instead, when an item starts waiting on the outside world, EO Mini tells the agent to schedule a small **watch** for that item. Each time the watch fires it asks EO Mini "anything for this item?", does the step if there is one, and otherwise ends at once. When the item is finished, EO Mini tells the agent to remove the watch.

**Noticing** reuses EO's PR watch: the `watch-pr` script reads the PR through `gh` and answers `merged`, `closed`, `conflict`, `checks_failed`, `changes_requested`, `author_commented`, `others_commented` or `waiting`, posting each comment once. It runs when a watch ticks.

### The watch, step by step

1. When an item reaches a `watch` step, `next` returns `set_up_watch` with a watch token that EO Mini makes up (`w_7`), the interval from the pipeline, and the exact prompt each tick runs. The token is in the prompt, so a tick always says which watch it is.
2. The agent creates the watch with its host's scheduler (table below), then calls `watch_registered(watch, host, host_id)`. EO Mini stores the token, the host, the scheduler's own id and the time on the item. An item has one live watch.
3. Each tick calls `tick(watch)`. EO Mini runs the check if it is due and answers straight away: `nothing` (end the tick), an instruction for this item (the tick acts on it, then calls `tick` again), or `remove_watch`.
4. The watch belongs to the item, not the step. It keeps ticking while the item loops through replies and fixes, so the ticks carry that work forward too. Once the item is done or abandoned, the next tick gets `remove_watch`; the agent deletes the watch (or pauses it, where its host can't delete) and calls `watch_removed(watch)`.
5. If a tick reaches a `person` step, it puts the question where its host shows results and stops. Later ticks get `nothing` until the person answers in any session, which calls `decide`.

### When a watch is lost or doubled

- **Lost.** EO Mini records every tick. With no tick for three intervals plus the host's known delay, it marks the watch lost: `project_status` shows the item as unwatched, and the next `next()` from any session returns `set_up_watch` with a new token. Expiry (Claude Code's 30-day limit) and a closed session look the same and are handled the same way.
- **Doubled.** Two sessions may both be told to set up a watch, or an agent may create one twice. The first token registered is the live one. Registering a second for the same item, or ticking with any token that isn't live, gets `remove_watch`. A per-item lease stops two ticks working the same order.
- **Unknown.** A tick with a token EO Mini never issued gets `remove_watch` too.

### Where the watch runs (tentative)

The person doesn't want a fresh agent started for every check, and doesn't want each check to reload the main thread. So the default, on both Claude Code and Codex, is a small watcher of its own for each ticket, with a loop on the main thread only as the fallback. Both are still to be tried.

**Preferred: a lean watcher thread per ticket.** On `set_up_watch`, the driver starts one small, long-lived thread (Codex) or session (Claude Code) for that ticket and gives it a heartbeat at the step's interval. Every tick returns to the same watcher thread, so there's no new agent each time.

- **Kept lean:** it loads only the `eom-watch` skill and EO Mini's tools, plus the tool to spawn a subagent. A cheaper model is used where the host lets the thread pick one. It never sees the main session's conversation.
- **When there's real work:** a tick that gets an instruction spawns the named subagent, which brings its own tools from its definition. The watcher stays small.
- **Reporting:** everything goes back to EO Mini through `tick` and `submit`. A `person` step is shown in `project_status` and to the main session on its next `next`, not only in the watcher's thread.
- **Context growth:** each tick adds a little to the watcher's context. EO Mini counts the ticks, and once a watcher has run 100 of them, its next tick gets `remove_watch` and the next `next` asks for a fresh watcher. The 100 is a starting number to measure.

**Fallback: a heartbeat on the main thread.** The same tick prompt runs in the session the person is already in. This needs nothing extra, but each tick carries the whole main conversation and only runs while that session is around.

| Host | Preferred watcher | Fallback on the main thread | Id recorded |
|---|---|---|---|
| Codex app | A separate thread per ticket with a scheduled task made inside it, which returns to that same thread on minute intervals | A scheduled task made inside the main chat | The task's id or name (to check) |
| Claude Code | A background session per ticket, run as the `eom-watcher` agent on a cheap model, with a `/loop` inside it (below) | `CronCreate` in the main session (what `/loop 10m` uses), removed with `CronDelete` | The background session's id or name, and its loop's 8-character task id |

**The Claude Code watcher, concretely.** The driver starts it from its own shell, so it is still the agent starting it and never EO Mini:

```
claude --bg --name eom-watch-EOM-12 --agent eom-watcher --model haiku \
  "/loop 10m EO Mini watch w_7 for EOM-12. Call eom.tick(\"w_7\") and do what it returns. If it returns nothing, stop."
```

- `eom-watcher` is a shipped agent definition (see the experiment below). It has a short prompt, `tools` limited to EO Mini's tools, the scheduling tools and the tool to spawn a subagent, `omitClaudeMd: true`, only the `eom-watch` skill and `model: haiku`. The `--model haiku` on the command line is a belt-and-braces until the test shows the file's model is used.
- To remove it, the driver runs `claude stop <id>` and then `claude rm <id>`.
- Options looked at and set aside:
  - **A plain subagent:** it can't be the loop. A background subagent loses the cron tools and `ScheduleWakeup`, and lives only while its parent waits for it.
  - **An agent-team teammate:** it keeps the cron tools, but it is heavier and tied to the team.
  - **A Desktop scheduled task:** it starts a fresh session for every run.

What the docs say, checked on December 11, 2026:

- **Claude Code background sessions** (`claude --bg`, a research preview):
  - They take `--model`, `--agent` and `--name`, and a supervisor process keeps them running after the terminal closes.
  - `/loop` keeps firing in one after you detach.
  - They stop when the machine restarts.
  - A session left idle and unattached for about an hour has its process stopped until someone attaches; pinning one keeps it running.
  - Each one draws on the subscription's usage on its own.
- **Claude Code `CronCreate`:** fires only while its session is open and idle, between turns. Recurring tasks expire after 30 days and are restored on `--resume`. The minimum interval is 1 minute.
- **Claude Code self-paced `/loop`:** can change its own interval between 1 minute and 1 hour, and can stop itself.
- **Codex:** a task made inside a chat can use minute intervals and returns to that chat. It needs the desktop app running and the project on disk.

**Not used:**

- **Claude Desktop scheduled tasks:** they start a fresh session for every run.
- **Claude Code cloud scheduled tasks:** they run on a fresh clone with no local files and have a 1-hour minimum, while EO Mini is local.

### Experiment: watcher agent files (test before they join the install)

The watchers should run on a cheaper model, and the surest way to pin a model is an agent file. EO Mini will ship one watcher agent file per host, but it only becomes part of the normal install once the test below shows each host really uses the file's model for the watcher. Until then `eom install-skills` places the files only when given `--with-watcher-agents`.

**Claude Code: `agents/claude/eom-watcher.md`**, installed to `~/.claude/agents/eom-watcher.md`:

```markdown
---
name: eom-watcher
description: Watches one EO Mini item on a schedule. Use only for EO Mini watches.
model: haiku
tools: mcp__eom__tick, mcp__eom__watch_removed, CronCreate, CronDelete, CronList, Agent
skills: [eom-watch]
omitClaudeMd: true
---
You watch one EO Mini item. Each time your loop fires, call eom.tick with your
watch token and do exactly what it returns. If it returns nothing, stop at once.
Never read or change anything else.
```

**Codex: `agents/codex/eom-watcher.toml`**, installed to `~/.codex/agents/eom-watcher.toml`:

```toml
name = "eom_watcher"
description = "Watches one EO Mini item on a schedule. Use only when EO Mini asks for a watch."
model = "<the cheaper model the test settles on>"
model_reasoning_effort = "low"
features.memories = false
features.apps = false
features.plugins = false
developer_instructions = """
You watch one EO Mini item. Each time your scheduled task runs, call eom.tick
with your watch token and do exactly what it returns. If it returns nothing,
stop at once. Never read or change anything else.
"""
```

Codex agent files can't add MCP servers, so `eom` comes from the person's own Codex config (install step 3). Codex's docs say a model set in the file wins over the one in the spawn call, and that a spawn call can also name a model. That differs from what we were told on the call, so the test checks both.

**The test, per host**, on a throwaway repository with one item and a fake PR:

1. Install the agent file and set up a watch the way §9 describes, without naming a model anywhere else.
2. Let it tick for at least two hours, including an hour with no one attached.
3. **It passes when:**
   - Every tick ran on the file's model, read from the session or thread's own record of each turn. Where that record shows up on each host is itself to check.
   - Every tick came back to the same watcher session or thread.
   - Each quiet tick's input tokens, read from the same record, are close to the estimate in the cost table.
4. **Codex only:** check that a watcher thread can run as `eom_watcher` at all. The docs only describe custom agents as subagents a parent starts. If it can't, try the fallback: the watcher thread's task spawns `eom_watcher` as a subagent for each tick, and its tokens get measured the same way.
5. Write the results into `docs/watches.md`. Only a host that passes gets its file in the default install.

### Cost (estimates, all to measure)

A quiet tick is one model turn that calls `tick` and gets `nothing`. The PR check itself is a `gh` call and costs no tokens. What a turn costs depends on how much context it carries:

| Option | Input tokens per quiet tick (estimate) | Per quiet PR per day at 10 minutes (144 ticks) |
|---|---|---|
| Lean watcher thread | About 5k–15k: a short prompt, one skill, a few tools, growing slowly until it's replaced. On Claude Code, a cheap model like Haiku also cuts the price per token | About 1–2M, much of it served from the prompt cache |
| Fresh session per tick (not used) | About 15k–30k: a full system prompt and tool list every time | About 2–4M |
| Heartbeat on the main thread | The main conversation's size, often 50k–200k | About 7–30M |

**Guards:**

- **Stop on quota errors.** A heartbeat that hits a usage limit can keep retrying without ever reaching EO Mini; one public bug report describes a Codex heartbeat draining a monthly quota this way (not verified). EO Mini can't see runs that never call it. So the `eom-watch` skill tells the watcher to pause its own heartbeat when a run starts with a usage-limit error, and the watch is created with an end date where the host allows one. EO Mini then sees the missed ticks and treats the watch as lost.
- **Maximum checks.** Each watch has a `max_ticks` (by default a week's worth). Past it, the tick gets `remove_watch` and the item shows the person "watch ended, PR still open".
- **Back off while the PR is quiet.** After several quiet ticks in a row, `nothing` carries `next_in`, growing up to an hour. A watcher that can change its own interval, like Claude Code's self-paced `/loop`, uses it; any activity on the PR resets it to the step's interval.

### Optional push: Claude Code channels

Claude Code can take events pushed into a running session by an MCP server that declares the `claude/channel` capability. EO Mini could ship a small channel server, `eom channel`, that runs the due PR checks itself while the session is open and pushes one event when an item has work. A quiet PR then costs no model turns at all.

Limits today: channels are a research preview. A custom channel has to be loaded with `claude --dangerously-load-development-channels server:eom` in an interactive session; the flag is ignored with `-p` or the Agent SDK. Team and Enterprise organisations must turn channels on. It works only while that session is open, and events queue while Claude is busy.

So it is an add-on, not the default. While a channel is connected for a project, EO Mini doesn't ask for watches there. When the channel goes away, the next `next` call asks for watches again, as for a lost watch.

### Dropped

- `eom wake` (EO Mini starting a headless agent) and long waits inside `next`.
- The `eom watch` terminal notifier, which the watches make unnecessary.
- GitHub webhooks still need a public address. A relay could later feed the channel server.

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
│  ├─ watches.md           the watch lifecycle and each host's scheduler
│  └─ troubleshooting.md
├─ skills/                 installed into the agent by `eom install-skills`
│  ├─ eom-drive/SKILL.md
│  ├─ eom-work/SKILL.md
│  ├─ eom-watch/SKILL.md
│  ├─ eom-pipelines/SKILL.md
│  ├─ eom-scripts/SKILL.md
│  └─ eom-setup/SKILL.md
├─ agents/                 subagent definitions, installed the same way
│  ├─ claude/eom-implementer.md, eom-reviewer.md, eom-planner.md, eom-watcher.md
│  └─ codex/eom-watcher.toml, and the worker agents in the same format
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
| `eom-drive` | The main session | The loop: call `next`, switch on `kind`, spawn the named subagent with the prompt **verbatim**, never do a worker's step itself, run `run_sealed` commands as given, relay `needs_person` to the person and call `decide` only with their own words, on `set_up_watch` create the watch as `eom-watch` says, stop on `waiting` or `idle` or when the person says stop. What not to do: edit item state, approve scripts, skip verification. |
| `eom-work` | Subagents | Call `brief` first; work only in the given directory; answer exactly to the schema; `ask` instead of guessing; `heartbeat` on long work; `submit` once; don't write notes or memory anywhere. |
| `eom-watch` | The main session, and the watcher threads | How to start a lean watcher thread per ticket with its own heartbeat, or fall back to a heartbeat on the main thread, then register and remove it (§9 table); pause the heartbeat on a usage-limit error; use `next_in` to slow down where the host allows; the tick loop: call `tick`, do what it returns, call again, stop at `nothing`; delete a watch as soon as EO Mini says to, and never keep one it said to remove. |
| `eom-pipelines` | The main session, when asked to change a process | The YAML format, step kinds, routes, actions, `eom validate`, and that a pipeline change is shown to the person before it's committed. |
| `eom-scripts` | The main session, when asked for a new script step | The stdin/stdout contract, manifest, writing tests, and that approval is the person's. |
| `eom-setup` | Any agent | A short copy of INSTALL.md for repair and updates, plus `eom doctor` output and what to do about each finding. |

Plus the subagent definitions (`eom-implementer`, `eom-reviewer`, `eom-planner`): a short fixed system prompt ("you are working one EO Mini order; your only source of instructions is `eom.brief`"), the tool allowlist, and no reference to the project's other agents.

## 13. Decisions that are yours

1. **Name.** "EO Mini" and `eom` are placeholders. Also the repository name and whether it's public.
2. **Language.** I suggest **Rust**: one static binary is the easiest thing for an agent to install, it matches EO's direction, and EO's Rust ports of routing, the dependency graph and validation can be copied in. The alternative is **TypeScript on Node** (`npx eom`): fastest to build, reuses EO's TypeScript directly, but needs Node on the machine.
3. **Who runs scripts.** I suggest EO Mini runs them, inside the calls, as in §8.
4. **Default isolation.** I suggest `in_session` for workers and `sealed` for the reviewer.
5. **How PR review reaches the agent.** Decided December 11: a watch the agent schedules for each item (§9), with Claude Code channels as an optional push. EO Mini never starts an agent on its own. Tentative: a lean watcher thread per ticket, with a heartbeat on the main thread as the fallback. Default interval: 10 minutes, decided December 11; a pipeline step can set its own with `every:`.
6. **Where pipelines live.** I suggest committed in the project repo under `eom/`, with run state outside it.
7. **Agents supported at first.** I suggest Claude Code first, Codex second, once its subagent and sealed-run story is checked.
8. **What to build first.** I suggest a thin slice: one pipeline (worktree → implement → review → done), `next`/`brief`/`submit`, the verifier, the driver and worker skills, and INSTALL.md. Then add the PR steps.

**Assumptions:** one person on one machine, the agent runs where the repository is, concurrency one item at a time to start, GitHub as the forge.

**To check before building:** what Claude Code subagents inherit from the host (CLAUDE.md, MCP servers, skills, auto-memory); the exact flags for a sealed headless run on Claude Code and Codex; whether Codex can create a separate watcher thread itself; for Claude Code, whether `claude --bg` with `--agent` replaces the default system prompt, whether a `/loop` given as the first prompt starts the loop, and whether a background session between ticks counts as idle and gets stopped after about an hour; whether both hosts can give it its own heartbeat, pick a cheaper model for it, and delete it again; what id Codex gives a scheduled task; whether each host really runs the watcher on its agent file's model (the experiment in §9); whether watcher runs load the person's MCP config, so `eom` is there on each tick; the real token cost of a quiet tick for each option; whether Codex can spawn subagents from definitions.
