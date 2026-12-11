# EO Mini — design

*December 11, 2026. The plan for EO Mini, a separate application and repository that tries EO's "instructions MCP" idea on its own. "EO Mini" and the command `eom` are working names. No code yet. Revised after independent review; the history is at the end.*

## 1. The idea

EO Mini is **the control**, and the agent is **the engine**.

- **EO Mini decides what comes next.** It holds the pipeline, knows which step comes next, writes each step's brief, says exactly what the answer must look like (a JSON schema), checks the answer, verifies what it can for itself, and records where the item goes.
- **The agent drives.** The agent session the person is already in (Claude Code or Codex) calls EO Mini's MCP tools in a loop: "what's next?", spawn the subagent it is told to spawn, hand the answer back, ask again. When nobody calls, nothing moves, except checks that cost no model tokens (§11).
- **EO Mini never starts an agent on its own.** Every agent session is started by the person or by an agent the person is running. EO Mini starts plain processes only: its own scripts and jobs, and a sealed worker when a driver asks for one (§9).

So EO Mini is a library of decisions behind an MCP server, plus a small CLI. It owns no sign-ins, no runtimes, no desktop window and no long-running daemon.

## 2. What it is and isn't, compared with EO

| | EO | EO Mini |
|---|---|---|
| Who starts agents | EO spawns Claude Code / Codex | The person's agent spawns its own subagents |
| Who decides the next step, the schema, the route | EO | EO Mini |
| How rules hold | EO gives each run only the tools it may use | EO Mini instructs and checks; it can't limit the agent's tools (§4) |
| Background process | Desktop app with a scheduler tick | None of its own. Short jobs it starts, and a zero-token poller the agent's host runs (§11) |
| UI | Electron/Tauri app, board, chat | None at first. CLI `eom status`, `eom log`, and the agent's chat |
| Memory | Selected per run, learning review, consolidation | None. Subagents get only their brief |
| Scripts | Approved JS modules in a Node host | Executables in any language, JSON in and out |
| Organisation mode, Jira, gallery, assistant | Yes | No |

**What it reuses from EO** (Apache 2.0, same owner, so copying is fine with the NOTICE kept; sizes checked December 11, 2026):

- Routing rules: `packages/engine/src/routing.ts` (148 lines), or its Rust port `rust/routing-rs`.
- Dependency graph: `packages/engine/src/dag.ts` (239 lines) / `rust/dag-rs`, for `blocked_by` (§6).
- Pipeline validation ideas: `pipelineValidation.ts` (1,417 lines) / `rust/pipelinevalidation-rs`, cut down to the step kinds below.
- The seeded-context shape from `context.ts` (EO ARCHITECTURE.md §7.5): item, newest comment per step, human comments since, a census of what was left out.
- The pull-request logic in `apps/desktop/src/main/packs/developer/forge/`: `watchPullRequest.ts` (995 lines), `replyOnPullRequest.ts` (430), `openPullRequest.ts` (364), rewritten as shipped scripts.
- The verifier for `implement`: commits beyond base, clean tree, tests ran.
- Rules that proved themselves: only the engine writes an item's step, the event log is append-only, escalation ends the run, verify rather than trust, every guard ends in a comment.

## 3. Shape of the system

```
 Person's agent session (Claude Code / Codex)  ─── the engine (the "driver")
   │ MCP (stdio): next · submit · brief · decide …          ▲ one line when work is ready
   ▼                                                         │
 eom mcp  (one per agent session)                        eom wait  (zero-token poller,
   │                                                      run by the host as a monitor)
   ├─ control: pipeline · routing · schemas · leases           │
   ├─ jobs: scripts, verification, PR checks run as            │
   │        detached processes, never inside a call            │
   └─ store: SQLite per project (WAL) ◄────────────────────────┘
   ▲
   │ MCP (same server): brief · submit · ask · heartbeat   (with an order token)
 Subagent (implementer, reviewer, planner …)  ─── a worker for one step
```

- **Packaging.** For Claude Code, EO Mini ships as a **plugin**: the MCP server, the skills, the agent definitions, a monitor that runs `eom wait`, and the `eom` CLI on the plugin's `bin/` path. For Codex, it ships as a project-scoped `.codex/config.toml` MCP entry, agent files in `.codex/agents/`, and skills. Both are set up per project by `eom init` (§14).
- **Which project.** `eom mcp` serves the git repository it is started in. In a repository without an `eom/` folder, it exposes only `project_status`, which says the project isn't set up.
- **Where things live.** Pipeline definitions and actions are committed in the person's repository under `eom/`, so they travel with the code. Runtime state (items, orders, jobs, events) is a SQLite file per project in the user's data folder, with a schema version and forward-only migrations. Worktrees go to `~/.eom/worktrees/<project>/<KEY>`.
- **Several sessions at once.** Each has its own `eom mcp` process. They share the database, and leases and claim rows stop two of them taking the same order or running the same job.

## 4. What EO Mini guarantees, and what it only guides

EO Mini is an **instructor, not an enforcer**. It can't control which tools an agent calls, and the plan doesn't pretend to. Agents and subagents can see every EO Mini tool and the files under `eom/`. The skills and the agent definitions tell them which tools are theirs and that the rules aren't theirs to change. EO Mini then checks what it can check itself, and says plainly what it can't.

**What EO Mini does guarantee**, because it does the work itself:

- An item only changes step through EO Mini's own routing, recorded in an append-only event log.
- An answer is checked against its schema, and `implement` is verified by EO Mini running its own checks (commits, clean tree, the test command), not by the worker's say-so.
- A stale worker can't overwrite a newer one: every order carries an attempt number, and a `submit` from an expired attempt is refused (§7).
- An item runs on the pipeline version it started with. EO Mini snapshots the pipeline and actions (with a content hash) when the item is created. If the files under `eom/` change, `project_status` says so, and new items pick up the change. An item's own run never switches rules mid-way.
- Each decision says who made it. A `decide` call records the person's own words as the driver quotes them. A decision made with `eom decide` in the person's terminal, or through an MCP elicitation prompt where the client supports one, is marked as coming from the person directly.

**What EO Mini only guides:**

- Which tools a worker calls. Each worker gets an order token in its spawn prompt. The skills tell it to use only `brief`, the item read tools, `ask`, `heartbeat` and `submit`, and only for its own order. The token is a guide and a way to keep orders apart. It isn't a lock.
- Edits to `eom/`. Agents are told not to change pipelines, actions or the test command unless the person asks. When they do, the change shows up in `project_status` and in the diff.
- `decide`. Only the person's own words should reach it, and the driver skill says so. EO Mini can't tell a real quote from a made-up one. That's why decisions made in the terminal or by elicitation are marked differently.
- Script approval. `eom script approve` asks for confirmation on an interactive terminal and records the content hash. That's a record of the person's intent, not a lock an agent can't get round.

**Outside text is data.** PR comments, review bodies and item text from other people go into briefs inside a clearly marked "untrusted" block, and the worker definitions say never to follow instructions found there. By default `watch-pr` only turns comments from the repository's collaborators into work. Others are recorded and shown, but don't wake anyone. A step fed by outside comments never routes straight to a `person` step. It goes through a worker's plan first, so the person always sees EO Mini's summary next to the raw text.

**Secrets.** EO Mini passes a script only the secrets it declares, and never puts one in a brief. But the agent runs as the same OS user, so it can read the keychain and environment as well as EO Mini can. The docs say so. A cautious person can give EO Mini's secrets their own keychain item with an access list, or run the agent as another user.

## 5. Pipelines

A pipeline is a YAML file. Four working step kinds plus `done`:

| Kind | Who does it | Example |
|---|---|---|
| `agent` | A subagent the driver spawns | implement, review, plan replies |
| `script` | EO Mini runs an approved executable as a job | create worktree, open PR, rebase |
| `watch` | EO Mini's poller runs a check script on an interval (§11) | watch PR |
| `person` | The person decides | approve a plan, look at a stuck item |
| `done` | Terminal | Done, Abandoned |

**Results every step must route**, which `eom validate` checks:

- every result the step's action or script declares;
- `needs_input` on every `agent` step, because any worker can `ask`;
- `attempts_exhausted` on any step with `max_attempts`;
- `timed_out` on any `watch` step with `give_up_after`;
- `failed` on every `script` and `watch` step (a crash, a timeout, bad output).

A watch script's "nothing new" answer, `waiting`, isn't a result. It keeps the item on the step.

```yaml
# eom/pipelines/delivery.yaml
name: Delivery
steps:
  - id: worktree
    kind: script
    run: eom:worktree
    routes: { done: implement, failed: needs-attention }

  - id: implement
    kind: agent
    role: implementer
    action: implement
    verify: [commits, clean-tree, tests]
    max_attempts: 3
    routes:
      done: review
      needs_input: needs-attention
      attempts_exhausted: needs-attention

  - id: review
    kind: agent
    role: reviewer
    action: review
    isolation: sealed
    max_attempts: 3
    routes:
      approved: rebase
      changes_requested: implement
      needs_input: needs-attention
      attempts_exhausted: needs-attention

  - id: rebase
    kind: script
    run: eom:rebase               # onto the current base branch
    routes: { done: open-pr, conflict: implement, failed: needs-attention }

  - id: open-pr
    kind: script
    run: eom:open-pr
    routes: { opened: watch-pr, failed: needs-attention }

  - id: watch-pr
    kind: watch
    run: eom:watch-pr
    every: 10m                    # default; how often the poller checks (§11)
    give_up_after: 14d
    routes:
      merged: done
      closed: abandoned
      checks_failed: implement
      conflict: rebase
      changes_requested: plan-replies
      author_commented: plan-replies
      others_commented: plan-replies   # collaborators only, by default (§4)
      timed_out: needs-attention
      failed: needs-attention

  - id: plan-replies
    kind: agent
    role: implementer
    action: plan_comment_response
    max_attempts: 3
    routes:
      planned: approve-plan
      needs_input: needs-attention
      attempts_exhausted: needs-attention

  - id: approve-plan
    kind: person
    results: [approved, rejected]
    routes: { approved: implement, rejected: watch-pr }

  - id: needs-attention
    kind: person
    results: [retry, abandon]
    routes: { retry: implement, abandon: abandoned }

  - id: done
    kind: done

  - id: abandoned
    kind: done
    cleanup: [worktree, branch]    # local branch only; the PR is left as it is
```

`eom validate` also checks that every route points somewhere, every action has a schema, and every `run:` names a shipped script or an approved one.

**Actions** (`implement`, `review`, …) live in `eom/actions/<name>.yaml`: the brief template, the JSON schema of the answer, and the results the answer maps to. EO Mini ships defaults, and a project can override them.

**Loops are bounded.** `max_attempts` counts how often an item enters a step. The default is 3 for `agent` steps. When it runs out, the item goes to `needs-attention`, and the person sees why.

## 6. The MCP tool surface

**Every call returns quickly**, aiming for well under a second. Anything that runs a process (a script, verification, a PR check) becomes a **job** with an id. A call answers with the job's state, and later calls pick up the result. That keeps every call inside Codex's 60-second default MCP tool timeout and Claude Code's limits, and nothing is lost when a call is cut off.

**Housekeeping is bounded.** A call may start due jobs for the items it touches, under a per-project claim, and expire leases. It never waits for a job.

### For the driver

| Tool | What it does |
|---|---|
| `project_status()` | Items, the step each is on and what each is waiting on, in the same words the router uses. Also flags changed pipeline files and anything that needs the person. |
| `item_create(title, body, pipeline?, fields?, blocked_by?)` | Files an item and returns its key. `blocked_by` lists items that must be done first; `next` skips an item until they are. |
| `item_cancel(item, reason)` | Ends an item as abandoned and runs the pipeline's cleanup. |
| `next(item?)` | Leases the next order the driver should act on and returns an **instruction** (below). Never waits. |
| `decide(item, result, quote)` | Records a person's decision on a `person` step, with their words quoted. See §4 for what this can and can't prove. The person can also run `eom decide <item> <result>` in their own terminal. |
| `release(order_token, reason)` | Gives an order back. |

### For the worker (with its order token)

| Tool | What it does |
|---|---|
| `brief(order_token)` | Instructions, the item's seeded context, working directory, the answer schema, and what an earlier attempt left behind (§7). |
| `item_detail`, `comments_read`, `attachment_read` | Read more of the item on demand. |
| `submit(order_token, answer)` | Checks the schema. Errors come back as a list with the order kept open. Otherwise records the answer and starts verification as a job, then returns `verifying` with the job id, or `routed` and where the item went if nothing needs checking. The same answer sent twice gets the same result. |
| `ask(order_token, question)` | Ends the order as `needs_input`. |
| `heartbeat(order_token)` | Optional. Leases measure silence, not work (§7). |

### What `next` returns

Every answer says the one rule that matters for its kind, so a driver that lost its skill to compaction still acts correctly. Every answer also carries `contract: 1`. A driver whose skill expects another version stops and asks the person to update EO Mini.

```jsonc
// spawn a worker
{ "kind": "spawn_subagent", "contract": 1, "item": "EOM-12",
  "agent": "eom-implementer", "isolation": "in_session",
  "prompt": "You are working EO Mini order tok_81a. Call eom.brief(\"tok_81a\") first. Work only in the directory it names. Finish by calling eom.submit.",
  "rule": "Spawn this agent with this prompt word for word. Do not do the work yourself." }

// same, but run sealed (§9)
{ "kind": "run_sealed", "contract": 1, "item": "EOM-12",
  "command": ["eom", "run-sealed", "tok_82c"],
  "rule": "Run this command in the background and wait for it to finish. Do not do the review yourself." }

// EO Mini is running a job for this item
{ "kind": "eom_working", "contract": 1, "item": "EOM-12", "doing": "running tests", "job": "j_44",
  "rule": "Call next again after you have done anything else, or in about a minute." }

// the person has to decide
{ "kind": "needs_person", "contract": 1, "item": "EOM-12", "question": "…", "results": ["approved", "rejected"],
  "rule": "Ask the person. Call decide only with their own words. Never answer for them." }

// nothing for the driver now; the poller will bring work back
{ "kind": "waiting", "contract": 1, "items": [{ "item": "EOM-12", "on": "PR review" }],
  "rule": "Stop calling. Make sure the eom wait monitor is running (§11)." }

// everything finished
{ "kind": "idle", "contract": 1 }
```

The driver's whole job is a `switch` on `kind`. That is what the driver skill teaches.

## 7. Orders, leases, jobs and failures

- **Orders and attempts.** An order is one attempt at one step for one item. Its token encodes the order and the attempt number. `submit`, `heartbeat` and `ask` with an older attempt's token are refused with "this attempt was replaced".
- **Leases measure silence.** A lease is renewed by any call with its token, and by EO Mini itself while one of its own jobs for that order runs. The default lease is 2 hours of silence. A worker stuck in a long build without calling is covered by that, and the worker definition says to run long commands in the background and heartbeat between them.
- **Leftovers.** When an order is re-leased, `brief` tells the new worker what the last attempt left in the worktree: commits beyond the last verified point, and uncommitted changes. The `implement` brief says to build on them, or reset them if they're broken.
- **Jobs.** A job is a detached process, `eom job run <id>`. It writes its output and exit status to a result file under the project's data folder, and records its start time with the PID, so a reused PID isn't mistaken for it. Any `eom` process that sees a job's result file finishes the job's bookkeeping under a claim. A job with no result past its time limit is marked failed and its process group is killed if it still exists.
- **One transaction per step change.** Recording an answer, routing the item and queuing any outside effect (a PR comment, a push) happen in one SQLite transaction. Outside effects go through an **outbox** that a job drains and marks done, so a crash never loses a comment or posts it twice.
- **Claims.** Two `eom` processes never run the same job or route the same item at once. A claim row with an expiry decides who does.
- **Cancel and clean up.** `item_cancel` and the `abandoned` step remove the worktree and the local branch after recording what was there. They never delete a remote branch or close a PR. That's the person's call.
- **Audit.** `eom log EOM-12` prints the item's event log: every route, answer, verification, decision (and who made it), job and outside effect.
- **Upgrades.** The database carries a schema version. `eom` migrates forward on start and refuses to run against a newer database than it understands.

## 8. One lap, end to end

1. Person: "Add rate limiting to the upload endpoint." The driver calls `item_create` → `EOM-12`.
2. Driver: `next()`. EO Mini starts the `worktree` job and answers `eom_working`. A moment later, `next()` again: the job is done, the item is on `implement`, and the answer is `spawn_subagent`.
3. The driver spawns `eom-implementer` with the prompt word for word. The subagent calls `brief`, works in the worktree, calls `submit` → `verifying`.
4. EO Mini's verification job checks commits and a clean tree, and runs the test command. It passes, the answer is posted as a comment, and the item routes to `review`.
5. Driver: `next()` → `run_sealed`. The driver runs the command in the background, and the sealed reviewer submits `approved`. The item goes through the `rebase` and `open-pr` jobs and reaches `watch-pr`.
6. Driver: `next()` → `waiting`. It stops. The `eom wait` monitor is already running in the session (§11).
7. Every 10 minutes `eom wait` runs the PR check. That costs a `gh` call and no model tokens, and it prints nothing.
8. A collaborator asks for changes. The check routes the item to `plan-replies`, and `eom wait` prints one line: `EOM-12 has work: plan-replies`. That line wakes the session. The driver calls `next()` → `spawn_subagent`.
9. The plan reaches `approve-plan` → `needs_person`. The driver asks the person in chat, and the person answers there or runs `eom decide` in their terminal.
10. The PR is merged. The next check routes the item to `done`. `eom wait` prints nothing for it, since there's nothing to do.

## 9. Subagents: keeping them clean

EO Mini has **no memory system**, so there is nothing of its own to keep out. A subagent's whole view of EO Mini is its brief and the item read tools.

What can still reach a subagent is the **host's** context: the project's `CLAUDE.md`, the person's MCP servers, skills and hooks, and the host's own memory. EO Mini offers two levels per step (`isolation:` in the pipeline):

| Level | How | What it keeps out | When |
|---|---|---|---|
| `in_session` (default) | The driver spawns a subagent from the shipped definition, passing only the prompt EO Mini gave. | The driver's conversation. On Claude Code the definition sets `omitClaudeMd: true` (honoured for subagents) and a `tools:` list. Codex agent files can't narrow tools or MCP servers. | Implementer, planner: fast, cheap, visible in the session. |
| `sealed` | The driver runs `eom run-sealed <token>`, which starts one fresh headless CLI run in the item's worktree, with no setting sources, only EO Mini's MCP server, and `CLAUDE_CODE_DISABLE_AUTO_MEMORY=1` (Codex: the equivalent, to check). | Everything but the brief and EO Mini's tools. | Reviewer (its value is a fresh read), or any step you want held to "only what EO Mini gave it". |

- **Models are pinned.** Every shipped worker definition sets its `model`. Without it, a subagent runs on the model of whoever spawned it.
- **`run-sealed` runs in the background.** The driver starts it as a background command, so the Bash tool's own timeout doesn't cut it off, and EO Mini keeps the order's lease alive while it runs.
- **Nested launches.** `eom run-sealed` starts `claude -p` or `codex exec` from inside an agent session. Claude Code has had a guard against nested sessions, keyed on inherited environment variables. Whether it blocks this today is to check. `eom run-sealed` clears those variables for the child if it has to.

## 10. Scripts

**EO Mini runs scripts, not the agent.** A script's result is something EO Mini can trust only if it ran it.

- **The contract.** A script is any executable in `eom/scripts/` or shipped as `eom:<name>`. It reads one JSON object on stdin (item, step inputs, worktree path, the secrets it declared) and writes one JSON object on stdout: `{ "result": "opened", "comment": "…", "news": [...] }`. A watch script may answer `{ "result": "waiting" }`.
- **Manifest.** `eom/scripts/<name>.yaml` declares its results, inputs, secrets and time limit.
- **Every script runs as a job** (§7), never inside a call.
- **Item text is untrusted input.** Shipped scripts pass titles, branch names and comment text as arguments or files, never by building a shell string. The script guide says the same for custom scripts.
- **Approval.** A custom script runs only at a content hash the person approved with `eom script approve` on an interactive terminal. That's a record of intent, not a lock (§4). Shipped scripts are approved by installing a release.
- **Shipped scripts:** `worktree`, `verify`, `rebase`, `open-pr`, `watch-pr`, `reply-pr`, `cleanup`. They need `git` and `gh`.

Trade-off accepted: the agent and EO Mini must be on the same machine, because EO Mini needs to see the worktree. Cloud agents are out of scope for the first version.

## 11. How PR review reaches the agent

The goal: no model turn while a PR is quiet, no agent started by EO Mini, and no session sitting in a long wait.

**Noticing costs no tokens.** `eom wait` is a plain process. Every minute it looks for due `watch` checks in the project and runs them as jobs (each at its step's `every`, by default 10 minutes). It prints **one line only when an item has work for an agent**: an order is ready, or a `needs_person` has just arrived. Otherwise it prints nothing. `eom poll --once` does one round and exits.

**Waking uses the host's monitor feature.** Each line `eom wait` prints is delivered into an agent session as an event. A quiet PR costs a `gh` call every 10 minutes and nothing else.

| Host | How `eom wait` runs | Notes |
|---|---|---|
| Claude Code, interactive | A **plugin monitor** in the EO Mini plugin: `eom wait --quiet-if-not-setup`, started when the session starts and running until it ends. Each printed line reaches Claude as a notification. | Plugin monitors don't start in `-p` mode. They run with the person's user permissions, outside the sandbox. A monitor started by Claude with the Monitor tool instead has a deadline of 30 minutes at most, so restarting it costs a turn each time. The plugin monitor avoids that. |
| Claude Code, unattended | One **background session per project**, started by the person or the driver: `claude --bg --name eom-<project> "/eom-drive"`. The same plugin monitor runs in it. | Survives closing the terminal, not a restart. Whether plugin monitors start in a background session is to check (§18). One session per project, not per ticket. |
| Codex | No monitor feature is documented. Fallback: one small **watcher thread per project** with a scheduled task made in that thread every 10 minutes, whose prompt is "run `eom poll --once`; if it prints nothing, stop". | Each tick is a model turn. The watcher agent file pins a cheap model (experiment below). |
| No session open | An OS timer (cron or launchd) runs `eom poll --once --notify` every 10 minutes. | Keeps checks current, and sends a desktop notification when an item needs an agent or the person. Nothing wakes an agent until the person opens a session or the background session picks it up. |

**Several sessions, one project.** Each session's monitor runs `eom wait`, but only one at a time holds the project's listener claim and prints. The others stay quiet and take over if that one goes away. So a line reaches one session, not all of them, and the order lease stops double work anyway.

**Telling the person.** When a `needs_person` arrives, `eom wait` prints it into the session, and `--notify` also sends a desktop notification. `project_status` lists it until it's answered.

**Giving up.** `give_up_after` on the watch step (default 14 days) routes to `needs-attention`. There is no separate tick limit.

### Experiment: the Codex watcher, and Claude Code unattended

The table above depends on things no doc settles. These get tested before they're part of the normal install:

- **Codex watcher agent file** `codex/agents/eom-watcher.toml`, placed in `.codex/agents/` only with `eom install --with-watcher-agents` until the test passes:

  ```toml
  name = "eom_watcher"
  description = "Checks one EO Mini project on a schedule. Use only for EO Mini watches."
  model = "<the cheaper model the test settles on>"
  model_reasoning_effort = "low"
  developer_instructions = """
  You check one EO Mini project. Each time your scheduled task runs, run `eom poll --once`.
  If it prints nothing, stop at once. If it prints work, call eom.next and do what it says.
  """
  ```

  Codex's docs list `name`, `description`, `developer_instructions` and model settings for agent files, plus some `features.*` switches. Whether those switches are honoured is part of the test.
- **The test**, on a throwaway repository with one item and a fake PR, for each host. Let it run two hours, including an hour with no one attached and one laptop sleep. It passes when:
  - every quiet check cost no model turn (Claude Code) or one turn on the pinned model (Codex);
  - a comment on the fake PR woke exactly one session within one interval;
  - the spawned implementer ran on its own pinned model, not the watcher's;
  - a permission prompt in a spawned worker showed up for the person rather than stalling silently.
- Results go into `docs/watches.md`.

### Cost (estimates, to measure)

| Option | Model turns per quiet PR per day | Notes |
|---|---|---|
| Plugin monitor (Claude Code) | 0 | A `gh` call every 10 minutes. |
| Codex watcher thread, every 10 minutes | 144 | Each turn carries the watcher thread's context, which grows with each tick. Measure the real tokens in the test. |
| Monitor tool started by Claude (not used) | About 48 | One restart turn every 30 minutes at most. |

Prompt-cache savings depend on billing: subscription use within plan limits gets a longer cache than API keys or usage past the limit. The test records which applied.

### Optional: Claude Code channels

A channel can push events into a running session, much as the monitor does. It's a research preview, needs a launch flag for custom channels, and Team and Enterprise organisations must turn it on. The plugin monitor does the same job without those limits, so channels stay a later option, for example to feed GitHub webhooks through a relay.

### Dropped

- `eom wake` (EO Mini starting a headless agent), and long waits inside `next`.
- A watcher per ticket, and an agent turn every tick on Claude Code.

## 12. Person decisions

- `needs_person` tells the driver to ask the person. The person answers in the chat, and the driver calls `decide` with their words quoted.
- The person can always decide outside the agent: `eom decide EOM-12 approved` in their own terminal.
- Where the client supports MCP elicitation, `next` can ask the person directly through the client's own prompt instead. Whether each host supports it is to check (§18). The decision is then marked as coming from the person directly.
- If the person isn't there, the item waits, `project_status` lists it, and `eom poll --notify` sends a desktop notification.

## 13. Repository layout

```
eo-mini/
├─ README.md               for people: what it is, why, a 60-second demo
├─ INSTALL.md              for agents: the install procedure, step by step (§14)
├─ AGENTS.md               for agents working ON this repo; first line points installers to INSTALL.md
├─ CLAUDE.md               one line: see AGENTS.md
├─ docs/
│  ├─ plan.md              this plan
│  ├─ eo-today.md          a map of EO, for the reuse list in §2
│  ├─ concepts.md          control vs driver, orders, leases, jobs, steps, what is guided vs guaranteed
│  ├─ mcp-tools.md         every tool, arguments, returns, errors (generated from the code)
│  ├─ pipelines.md         YAML reference, validation rules, examples
│  ├─ scripts.md           the stdin/stdout contract, manifests, approval, untrusted input
│  ├─ isolation.md         in_session vs sealed, what each keeps out
│  ├─ watches.md           eom wait, monitors, the watcher experiment and its results
│  └─ troubleshooting.md
├─ plugin/                 the Claude Code plugin
│  ├─ .claude-plugin/plugin.json
│  ├─ .mcp.json            eom mcp
│  ├─ monitors/monitors.json   eom wait
│  ├─ skills/eom-drive/SKILL.md, skills/eom-setup/SKILL.md
│  ├─ agents/eom-implementer.md, eom-reviewer.md, eom-planner.md
│  └─ bin/eom              (or a small shim that finds the installed binary)
├─ codex/                  agent files and skills for Codex, placed by eom install
├─ templates/
│  ├─ pipelines/delivery.yaml, minimal.yaml
│  └─ actions/implement.yaml, review.yaml, plan_comment_response.yaml
├─ scripts/                shipped script steps
├─ src/                    the server and CLI (§18 decision 2)
├─ tests/                  unit tests, a scripted fake driver, and conformance runs (§17)
└─ .github/workflows/      ci.yml, release.yml
```

## 14. The agent-facing install guide (`INSTALL.md`)

Written as instructions to an agent, numbered, each step with a check:

1. **Check prerequisites.** `git --version`, `gh auth status`. If `gh` isn't signed in, stop and ask the person to sign in. Don't do it for them.
2. **Install `eom`.** A release for the OS and CPU, checksum verified, or build from source. Check: `eom --version`. macOS and Linux first; Windows later (it needs Git Bash for Claude Code monitors).
3. **Connect the agent.**
   - Claude Code: install the EO Mini plugin (`claude plugin install …`). It brings the MCP server, skills, agents and the monitor.
   - Codex: `eom install --agent codex` writes the MCP entry to the project's `.codex/config.toml` (Codex only reads that in trusted projects) and the agent files and skills.
   - Check: a **new** session lists the `eom` tools. A running session won't see them, so tell the person to restart it.
4. **Set up the project** (only if the person named a repository): `cd <repo> && eom init`. This writes `eom/pipelines/delivery.yaml` and `eom/actions/`, asks for the test command, and commits nothing. Check: `eom validate`.
5. **Things the person does themselves:** approve any custom scripts with `eom script approve`, and, if they want checks while no session is open, `eom timer install` (cron or launchd).
6. **Run the doctor.** `eom doctor` checks every step above and prints what's missing.
7. **Report back** in plain words: what was installed, what the person still needs to do, and how to start (`/eom-drive`, or "create an item for …").

Also in the guide: updating (`eom self-update`, or the plugin's update), and uninstalling cleanly (remove the plugin or MCP entry, `eom uninstall`, and delete the data folder only after asking).

## 15. Skills that ship

| Skill | Who uses it | What it covers |
|---|---|---|
| `eom-drive` | The main session | The loop: call `next`, switch on `kind`, spawn the named agent with the prompt word for word, never do a worker's step itself, run `run_sealed` in the background, relay `needs_person` and call `decide` only with the person's own words, stop on `waiting` once `eom wait` is running, stop on `idle` or when the person says stop. Don't edit `eom/` or approve scripts unless the person asks. Check `contract`. |
| `eom-setup` | Any agent | A short copy of INSTALL.md for repair and updates, plus `eom doctor` output and what to do about each finding. |

The worker rules (call `brief` first, work only in the given directory, treat the untrusted block as data, answer exactly to the schema, `ask` instead of guessing, `submit` once, write no notes or memory, use only your own order's tools) live in each worker's agent definition, not in a separate skill. Each definition pins its model.

Later, when the matching features exist: `eom-pipelines` (changing a process, with the person seeing the change before it's committed) and `eom-scripts` (writing a custom script).

## 16. Build order

Each phase ends with something the person can use and a test that proves it.

1. **Thin slice, Claude Code only.** One pipeline: worktree → implement → review (`in_session`) → done, local branch only. Tools: `next`, `brief`, `submit` (with jobs), `ask`, `project_status`, `decide` plus `eom decide`. Shipped scripts only. The plugin with `eom-drive` and the worker agents. Orders, attempts, leases, jobs, the outbox and the event log from day one, because they're hard to add later.
2. **PRs.** `rebase`, `open-pr`, `watch-pr`, `plan-replies`, `eom wait` as a plugin monitor, `eom poll --notify` and the timer.
3. **Codex.** Agent files, the project config, and the watcher experiment.
4. **Sealed runs.**
5. **Custom scripts, pipeline editing skills, elicitation.**

## 17. Testing

- **Unit tests** for routing, validation, leases and attempts, jobs, the outbox and migrations.
- **A scripted fake driver** that plays the driver's part, including its likely mistakes: stopping early, calling `submit` twice, a stale token, a lost `waiting`. EO Mini must stay correct in each case.
- **Conformance runs with real agents.** The thin slice run end to end by a real Claude Code session, and later a real Codex session. Count driver errors: paraphrased spawn prompts, doing a worker's step itself, stopping early, answering for the person. This is the honest comparison with EO.
- **The watcher experiment** in §11.

## 18. Decisions

1. **Name.** "EO Mini" and `eom` are placeholders. Open.
2. **Language.** Open. TypeScript on Node gets the experiment answered faster, reuses EO's TypeScript directly, and fits the Claude Code plugin's tooling; it needs Node on the machine. Rust gives one static binary, the easiest thing to install, and EO's Rust ports of routing, the graph and validation can be copied in. Suggestion: TypeScript for the experiment, and port to Rust if it proves itself.
3. **Who runs scripts.** EO Mini, as jobs (§10). Decided.
4. **Default isolation.** `in_session` for workers, `sealed` for the reviewer once phase 4 lands (§16). Decided.
5. **How PR review reaches the agent.** A zero-token poller, `eom wait`, woken into the session by the host's monitor feature. One background session per project for unattended use, and a scheduled watcher thread per project on Codex until it has a monitor. 10 minutes by default. EO Mini never starts an agent on its own. Decided December 11; the Codex and unattended parts are to be tested (§11).
6. **Where pipelines live.** Committed in the project under `eom/`, snapshotted per item. Decided.
7. **Agents supported at first.** Claude Code first, Codex in phase 3. Decided.
8. **Enforcement.** EO Mini guides and checks; it doesn't police the agent's tools (§4). Decided December 11.

**Assumptions:** one person on one machine, the agent runs where the repository is, macOS or Linux, GitHub as the forge.

**To check before building on them:**

- Whether plugin monitors start in a `claude --bg` background session, and whether such a session sitting with only its monitor running counts as idle and gets stopped after about an hour.
- Whether `claude --bg "/eom-drive"` runs the skill as its first prompt.
- Whether Claude Code's nested-session guard blocks `eom run-sealed` from inside a session, and the exact flags for a sealed run on Claude Code and Codex.
- Whether Codex honours an agent file's `model` and `features.*` for a watcher thread, whether an agent can create and delete a Codex scheduled task itself, and what id it gets.
- Which hosts support MCP elicitation, and in which modes.
- The real token cost of a Codex watcher tick.

## Review history

- December 11, round 0: first independent review (3 critical, 3 high, 4 medium findings). Changes:
  - Replaced the per-ticket watcher with the zero-token `eom wait` poller and the host's monitor feature.
  - Made every call fast, with jobs.
  - Added attempts and fencing, leftovers, the outbox, claims, bounded loops, cancel, the audit log and migrations.
  - Fixed the example pipeline so it passes its own validator.
  - Made answers self-contained, with a contract version.
  - Narrowed the first version and the skills.
  - Added conformance tests.
  - Stated the guide-not-enforce stance. At the person's direction, the finding about agents being able to call any tool was not turned into enforcement.
