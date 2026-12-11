# EO Mini — design

*December 11, 2026. The plan for EO Mini, a separate application and repository that tries EO's "instructions MCP" idea on its own. "EO Mini" and the command `eom` are working names. No code yet. Revised after independent reviews; the history is at the end.*

## 1. The idea

EO Mini is **the control**, and the agent is **the engine**.

- **EO Mini decides what comes next.** It holds the pipeline, knows which step comes next, writes each step's brief, says exactly what the answer must look like (a JSON schema), checks the answer, verifies what it can for itself, and records where the item goes.
- **The agent drives.** The agent session the person is already in (Claude Code or Codex) calls EO Mini's MCP tools in a loop: "what's next?", spawn the subagent it is told to spawn, hand the answer back, ask again. When nobody calls, nothing moves, except checks that cost no model tokens (§11).
- **EO Mini never starts an agent on its own.** Every agent session is started by the person, by an agent the person is running, or, for a sealed step, by EO Mini at the driver's explicit request (§9). Otherwise EO Mini starts plain processes only: its own scripts and jobs.

So EO Mini is a library of decisions behind an MCP server, plus a small CLI. It owns no sign-ins, no runtimes, no desktop window and no long-running daemon.

## 2. What it is and isn't, compared with EO

| | EO | EO Mini |
|---|---|---|
| Who starts agents | EO spawns Claude Code / Codex | The person's agent spawns its own subagents |
| Who decides the next step, the schema, the route | EO | EO Mini |
| How rules hold | EO gives each run only the tools it may use | EO Mini instructs and checks; it can't limit the agent's tools (§4) |
| Background process | Desktop app with a scheduler tick | None of its own. Short jobs it starts, and a zero-token poller the agent's host runs (§11) |
| UI | Electron/Tauri app, board, chat | None at first. CLI `eom status`, `eom log`, and the agent's chat |
| Memory | Selected per run, learning review, consolidation | EO Mini adds none. Host context still reaches `in_session` workers (§9) |
| Scripts | Approved JS modules in a Node host | Executables in any language, JSON in and out |
| Organisation mode, Jira, gallery, assistant | Yes | No |

**What it reuses from EO** (Apache 2.0, same owner, so copying is fine with the NOTICE kept; sizes checked December 11, 2026):

- Routing rules: `packages/engine/src/routing.ts` (148 lines), or its Rust port `rust/routing-rs`.
- Dependency graph: `packages/engine/src/dag.ts` (239 lines) / `rust/dag-rs`, for `blocked_by` (§6).
- Pipeline validation ideas: `pipelineValidation.ts` (1,417 lines) / `rust/pipelinevalidation-rs`, cut down to the step kinds below.
- The seeded-context shape from `context.ts` (EO ARCHITECTURE.md §7.5): item, newest comment per step, human comments since, a census of what was left out.
- The pull-request logic in `apps/desktop/src/main/packs/developer/forge/`: `watchPullRequest.ts` (995 lines), `replyOnPullRequest.ts` (430), `openPullRequest.ts` (364), rewritten as shipped scripts.
- The verifier for `implement`: commits beyond base, clean tree, tests ran.
- Rules that proved themselves: only the engine writes an item's step, the event log is append-only, escalation ends the run, verify rather than trust, every guard ends in a comment, a reply to a question resumes the work as a new attempt.

## 3. Shape of the system

```
 Person's agent session (Claude Code / Codex)  ─── the engine (the "driver")
   │ MCP (stdio): next · submit · brief · decide · poll …   ▲ one line when work is ready
   ▼                                                         │
 eom mcp  (one per agent session, outside the host sandbox) eom wait  (zero-token poller,
   │                                                         run by the host as a monitor)
   ├─ control: pipeline · routing · schemas · leases           │
   ├─ jobs: scripts, verification, PR checks, sealed runs      │
   │        as detached processes, never inside a call         │
   └─ store: SQLite per project (WAL) ◄────────────────────────┘
   ▲
   │ MCP (same server): brief · submit · ask · heartbeat   (with an order token)
 Subagent (implementer, reviewer …)  ─── a worker for one step
```

- **One binary.** The `eom` binary is installed once per machine (§14 step 2) and is the only real copy. Everything else calls it.
- **Claude Code** gets a **plugin**: the MCP server, the skills, the agent definitions and a monitor. The plugin's `.mcp.json` and `monitors.json` call `${CLAUDE_PLUGIN_ROOT}/bin/eom`, a shim that runs the installed binary and refuses to start if the versions don't match. The plugin is installed once per user; a project becomes an EO Mini project with `eom init`.
- **Codex** gets an MCP entry in the project's `.codex/config.toml`, agent files in `.codex/agents/`, and skills, all written by `eom install --agent codex`.
- **Which project.** `eom mcp` finds the repository with `git rev-parse --git-common-dir`, so a linked worktree of the same repository is the same project. `eom init` writes `eom/project.yaml` with a stable project id, which names the database and the worktree folder. In a repository without it, the server exposes only `project_status`, which says the project isn't set up.
- **Where things live.**
  - Pipeline definitions and actions are committed in the repository under `eom/`, so they travel with the code.
  - Runtime state (items, orders, jobs, events) is a SQLite file per project in the user's data folder, created `0600` in a `0700` folder, with a schema version and forward-only migrations.
  - Worktrees go **inside the repository**, in `.eom/worktrees/<KEY>`, which `eom init` adds to `.git/info/exclude`. That keeps them inside the folder both hosts already let the session and its subagents write to (§9).
- **Several sessions at once.** Each has its own `eom mcp` process. They share the database, and leases and claim rows stop two of them taking the same order or running the same job.

## 4. What EO Mini guarantees, and what it only guides

EO Mini is an **instructor, not an enforcer**. It can't control which tools an agent calls, and the plan doesn't pretend to. Agents and subagents can see every EO Mini tool, the `eom` CLI and the files under `eom/`. The skills and the agent definitions tell them which tools are theirs and that the rules aren't theirs to change. EO Mini then checks what it can check itself, and says plainly what it can't.

**What EO Mini does guarantee**, because it does the work itself:

- An item only changes step through EO Mini's own routing, recorded in an append-only event log.
- An answer is checked against its schema, and a step with `verify:` is checked by EO Mini running its own checks (commits, clean tree, the test command), not by the worker's say-so.
- A stale worker can't overwrite a newer one: every order carries a lease generation, and a `submit` from an older one is refused (§7).
- An item runs on the pipeline it started with. EO Mini snapshots the pipeline, the actions and the manifests of the scripts the item uses (with a content hash) when the item is created. If the files under `eom/` change, `project_status` says so, and new items pick up the change. An item's own run never switches rules mid-way. An upgrade that would change a script an item in flight depends on is refused or marks the item stale (§10).
- Each decision records how it arrived: through the driver's `decide` call with the quoted words, through `eom decide` on a terminal, or through elicitation. That's a record of the channel, not proof of who was at the keyboard.

**What EO Mini only guides:**

- Which tools a worker calls. Each worker gets an order token in its spawn prompt. The agent definitions tell it to use only `brief`, the item read tools, `ask`, `heartbeat` and `submit`, and only for its own order. The token is a guide and a way to keep orders apart. It isn't a lock.
- Edits to `eom/`. Agents are told not to change pipelines, actions or the test command unless the person asks. When they do, the change shows up in `project_status` and in the diff.
- Decisions. Only the person's own words should reach `decide`, and the driver skill says so. Any agent could also run `eom decide` from its shell, or a host hook could answer an elicitation. EO Mini can't tell. The log shows the channel, and `eom log` shows the quote, so the person can check afterwards.
- Script approval. `eom script approve` asks for confirmation on an interactive terminal and records the content hash. That's a record of the person's intent, not a lock an agent can't get round.

**Outside text is data.** PR comments, review bodies and item text from other people go into briefs inside a clearly marked "untrusted" block, and the worker definitions say never to follow instructions found there. By default `watch-pr` only turns comments from the repository's collaborators into work. Others are recorded and shown, but don't wake anyone. A step fed by outside comments never routes straight to a `person` step. It goes through a worker's plan first, so the person always sees EO Mini's summary next to the raw text.

**Publishing is careful by default.** Pull requests open as drafts. Before any push, the `publish` script scans the new commits for secrets and unusually large files and stops at `needs-attention` if it finds any. An optional `approve-push` person step can sit in front of `publish`; `eom init` adds it when the remote repository is public.

**Secrets.** EO Mini passes a script only the secrets it declares, and never puts one in a brief. They're stored in the macOS keychain, or the Secret Service on Linux, or failing that in a `0600` file, with a warning. But the agent runs as the same OS user, so it can read them as well as EO Mini can. The docs say so. A cautious person can run the agent as another user.

## 5. Pipelines

A pipeline is a YAML file. Four working step kinds plus `done`:

| Kind | Who does it | Example |
|---|---|---|
| `agent` | A subagent the driver spawns, or a sealed run (§9) | implement, review, plan replies |
| `script` | EO Mini runs an approved executable as a job | create worktree, rebase, publish |
| `watch` | EO Mini's poller runs a check script on an interval (§11) | watch PR |
| `person` | The person decides | approve a plan, look at a stuck item |
| `done` | Terminal, with optional cleanup | Merged, Abandoned |

**Results every step must route**, which `eom validate` checks:

- every result the step's action or script declares;
- `needs_input` on every `agent` step, because any worker can `ask`;
- `verify_failed` on every step with `verify:`;
- `attempts_exhausted` on any step with `max_attempts`;
- `timed_out` on any `watch` step with `give_up_after`;
- `failed` on every `script` and `watch` step, and on every step with `verify:` (a crash, a timeout, bad output from EO Mini's own job).

A watch script's "nothing new" answer, `waiting`, isn't a result. It keeps the item on the step.

**Going back.** A route can name `$return` instead of a step. It means "the step that sent the item here", which the router records on the way in. `eom validate` requires `$return` on any person step reached from more than one step, so a retry always goes back to what actually failed or asked.

**The person's answer reaches the worker.** `decide` takes an optional free-text `answer`. When the item goes back to a step, its next brief carries that answer, with the question it answers, as "the person's answer". That's how a worker's `ask` gets resolved.

**Loops are bounded.** `max_attempts` counts entries into a step since the item last reached a `watch` or `person` step. A `verify_failed` re-entry counts as one; a lease that expired doesn't (§7). So each round of review or CI fixes gets fresh attempts, while a worker failing over and over in one round is stopped. When it runs out, the item goes to `attempts_exhausted`, and a person retry resets the counter.

```yaml
# eom/pipelines/delivery.yaml
name: Delivery
steps:
  - id: worktree
    kind: script
    run: eom:worktree@1
    routes: { created: implement, failed: needs-attention }

  - id: implement
    kind: agent
    role: implementer
    action: implement
    verify: [commits, clean-tree, tests]
    max_attempts: 3
    routes:
      done: review
      verify_failed: implement           # again, with the failure in the brief
      failed: needs-attention
      needs_input: needs-attention
      attempts_exhausted: needs-attention

  - id: review
    kind: agent
    role: reviewer
    action: review
    isolation: in_session                # `sealed` from phase 4 (§16)
    max_attempts: 3
    routes:
      approved: rebase
      changes_requested: implement
      needs_input: needs-attention
      attempts_exhausted: needs-attention

  - id: rebase
    kind: script
    run: eom:rebase@1                    # fetch, then onto the current base branch
    routes: { rebased: publish, conflict: implement, failed: needs-attention }

  - id: publish
    kind: script
    run: eom:publish@1                   # scan, push with lease, open a draft PR if none
    routes:
      opened: watch-pr
      pushed: reply-pr
      blocked: needs-attention           # secret or large file found
      failed: needs-attention

  - id: reply-pr
    kind: script
    run: eom:reply-pr@1                  # answers the comments the plan addressed
    routes: { replied: watch-pr, failed: needs-attention }

  - id: watch-pr
    kind: watch
    run: eom:watch-pr@1
    every: 10m                           # default; how often the poller checks (§11)
    give_up_after: 14d                   # counted from each entry into the step
    routes:
      merged: merged
      closed: abandoned
      checks_failed: implement
      conflict: rebase
      changes_requested: plan-replies
      author_commented: plan-replies     # the person's own comments, not EO Mini's
      others_commented: plan-replies     # collaborators only, by default (§4)
      timed_out: needs-attention
      failed: needs-attention

  - id: plan-replies
    kind: agent
    role: implementer
    action: plan_comment_response
    max_attempts: 3
    routes:
      planned: approve-plan
      nothing_to_do: watch-pr
      needs_input: needs-attention
      attempts_exhausted: needs-attention

  - id: approve-plan
    kind: person
    results: [approved, rejected]
    routes: { approved: implement, rejected: watch-pr }

  - id: needs-attention
    kind: person
    results: [retry, abandon]
    routes: { retry: $return, abandon: abandoned }

  - id: merged
    kind: done
    cleanup: [worktree]                  # keeps the local branch

  - id: abandoned
    kind: done
    cleanup: [worktree, branch]          # local branch only; the PR is left as it is
```

`eom validate` also checks that every route points somewhere, every action has a schema, every `run:` names a shipped script version or an approved custom one, and that no step uses a feature the installed version doesn't have yet (such as `sealed` before phase 4).

**Actions** (`implement`, `review`, …) live in `eom/actions/<name>.yaml`: the brief template, the JSON schema of the answer, and the results the answer maps to. EO Mini ships defaults, and a project can override them.

**Blocked items.** `item_create(..., blocked_by)` holds an item until its blockers reach a `done` step. If a blocker ends as `abandoned`, the blocked item goes to `needs-attention`.

## 6. The MCP tool surface

**Every call returns quickly**, aiming for well under a second. Anything that runs a process (a script, verification, a PR check, a sealed run) becomes a **job** with an id. A call answers with the job's state, and later calls pick up the result. That keeps every call inside Codex's 60-second default MCP tool timeout and Claude Code's limits, and nothing is lost when a call is cut off. `eom mcp` runs as the host's MCP server, which both hosts start outside their command sandbox, so jobs can reach GitHub and the data folder.

**Housekeeping is bounded.** A call may start due jobs for the items it touches, under a per-project claim, and expire leases. It never waits for a job.

### For the driver

| Tool | What it does |
|---|---|
| `project_status()` | Items, the step each is on and what each is waiting on, in the same words the router uses. Also flags changed pipeline files, stale items and anything that needs the person. |
| `item_create(title, body, pipeline?, fields?, blocked_by?)` | Files an item and returns its key. |
| `item_cancel(item, reason)` | Ends an item as abandoned and runs the pipeline's cleanup. |
| `next(item?)` | Leases the next order the driver should act on and returns an **instruction** (below). Never waits. |
| `start_sealed(order_token)` | Starts the sealed run for an order as an EO Mini job (§9). |
| `poll()` | Runs one round of due watch checks as jobs and reports which items have work. Never waits for the checks. Used by the Codex watcher (§11). |
| `decide(item, result, quote, answer?)` | Records a person's decision on a `person` step, with their words quoted and, optionally, their answer to a worker's question (§5). The person can also run `eom decide <item> <result> [--answer …]` in their own terminal. |
| `release(order_token, reason)` | Gives an order back. |

### For the worker (with its order token)

| Tool | What it does |
|---|---|
| `brief(order_token)` | Instructions, the item's seeded context, the absolute path of the working directory, the answer schema, the person's answer if there is one, and what an earlier attempt left behind or why its verification failed (§7). |
| `item_detail`, `comments_read`, `attachment_read` | Read more of the item on demand. |
| `submit(order_token, answer)` | Checks the schema. Errors come back as a list with the order kept open. Otherwise records the answer and starts verification as a job, then returns `verifying` with the job id, or `routed` and where the item went if nothing needs checking. The same answer sent twice gets the same result. |
| `ask(order_token, question)` | Ends the order as `needs_input`. |
| `heartbeat(order_token)` | Optional. Leases measure silence, not work (§7). |

### What `next` returns

Every answer says the one rule that matters for its kind, so a driver that lost its skill to compaction still acts correctly. The `rule` is written for the host that started the session, which `eom mcp` learns from the client information at startup. Agent names are the host's own (`eom:eom-implementer` for the Claude Code plugin, `eom_implementer` for Codex). Every answer also carries `contract: 1`. A driver whose skill expects another version stops and asks the person to update EO Mini.

```jsonc
// spawn a worker
{ "kind": "spawn_subagent", "contract": 1, "item": "EOM-12",
  "agent": "eom:eom-implementer",
  "prompt": "You are working EO Mini order tok_81a.3. Call eom.brief(\"tok_81a.3\") first. Work only in the directory it names, by absolute path. Finish by calling eom.submit.",
  "rule": "Spawn this agent with this prompt word for word. Do not do the work yourself. If it returns without calling submit, call release." }

// a sealed step: ask EO Mini to start it (§9)
{ "kind": "run_sealed", "contract": 1, "item": "EOM-12", "order": "tok_82c.1",
  "rule": "Call start_sealed with this order. Do not do the review yourself." }

// EO Mini is running a job for this item
{ "kind": "eom_working", "contract": 1, "item": "EOM-12", "doing": "running tests", "job": "j_44",
  // Claude Code, with the monitor running:
  "rule": "Stop here. A line from the eom wait monitor will tell you when there is work." }
  // Codex: "Run `eom job wait j_44` in the shell, then call next."

// the person has to decide
{ "kind": "needs_person", "contract": 1, "item": "EOM-12", "question": "…",
  "results": ["retry", "abandon"], "worker_question": "Which rate limit should apply to admins?",
  "rule": "Ask the person. Call decide only with their own words, and pass their answer to the worker's question as answer. Never answer for them." }

// nothing for the driver now; the poller will bring work back
{ "kind": "waiting", "contract": 1, "items": [{ "item": "EOM-12", "on": "PR review" }],
  "rule": "Stop calling. The eom wait monitor will wake this session when there is work." }
  // Codex: "Stop calling. The project's watcher task checks every 10 minutes (§11)."

// everything finished
{ "kind": "idle", "contract": 1 }
```

`eom job wait` only reads a job's result file, so it works inside the Codex sandbox. It returns when the job ends, or after 10 minutes, whichever comes first.

The driver's whole job is a `switch` on `kind`. That is what the driver skill teaches.

## 7. Orders, leases, jobs and failures

- **Orders and leases.** An order is one entry of an item into a step. Each time it's leased, its lease generation goes up, and the token carries both (`tok_81a.3`). `submit`, `heartbeat` and `ask` with an older generation's token are refused with "this order was handed to someone else".
- **Leases measure silence.** A lease is renewed by any call with its token, and by EO Mini itself while one of its own jobs for that order runs. The default lease is 2 hours of silence. The worker definition says to run long commands in the background and heartbeat between them. A lease that expires re-offers the same order with a new generation and doesn't use up an attempt. Three expiries in a row on one order count as `attempts_exhausted`.
- **When verification fails.** The order ends with `verify_failed`, and the failing check's output (trimmed) is stored. If the route goes back to the same step, as the default pipeline's does, the next brief starts with that output. A crash or timeout of the verify job itself is `failed`.
- **Leftovers.** When an order is re-offered, `brief` tells the new worker what the last attempt left in the worktree: commits beyond the last verified point, and uncommitted changes. The `implement` brief says to build on them, or reset them if they're broken.
- **Jobs.** A job is a detached process, `eom job run <id>`. It writes its output and exit status to a result file under the project's data folder, and records its start time with the PID, so a reused PID isn't mistaken for it. Any `eom` process that sees a job's result file finishes the job's bookkeeping under a claim. A job with no result past its time limit is marked failed and its process group is killed if it still exists.
- **One transaction per step change.** Recording an answer, routing the item and queuing any outside effect (a PR comment, a push) happen in one SQLite transaction.
- **Outside effects: at least once, deduplicated.** Effects go through an **outbox** that a job drains. Each comment EO Mini posts carries a hidden marker, `<!-- eom:<project>:<outbox id> -->`. Before posting, the job looks for a comment with that marker and skips the post if it's there. A push checks the remote branch's commit first and pushes only with `--force-with-lease` against the commit EO Mini last saw. So a crash between posting and marking done doesn't post twice, and a collaborator's commits aren't overwritten.
- **Claims.** Two `eom` processes never run the same job or route the same item at once. A claim row with an expiry decides who does.
- **Cancel and clean up.** `item_cancel` and the `abandoned` step remove the worktree and the local branch after recording what was there. `merged` removes the worktree. None of them delete a remote branch or close a PR. That's the person's call.
- **Audit.** `eom log EOM-12` prints the item's event log: every route, answer, verification, decision (with its channel and quote), job and outside effect.
- **Upgrades.** The database carries a schema version. `eom` migrates forward on start and refuses to run against a newer database than it understands.

## 8. One lap, end to end

1. Person: "Add rate limiting to the upload endpoint." The driver calls `item_create` → `EOM-12`.
2. Driver: `next()`. EO Mini starts the `worktree` job and answers `eom_working`. The driver stops. A second later the job ends, the item moves to `implement`, and `eom wait` prints `EOM-12 has work: implement`, which wakes the session.
3. Driver: `next()` → `spawn_subagent`. It spawns the implementer with the prompt word for word. The subagent calls `brief`, works in `.eom/worktrees/EOM-12`, and calls `submit` → `verifying`.
4. EO Mini's verification job checks commits and a clean tree, runs the test command. A test fails, so the item re-enters `implement` with the failure in the brief, and `eom wait` wakes the driver. The second attempt passes, and the item routes to `review`.
5. The reviewer approves. The item goes through the `rebase` and `publish` jobs: a draft PR opens, and the item reaches `watch-pr`.
6. Driver: `next()` → `waiting`. It stops.
7. Every 10 minutes `eom wait` runs the PR check. That costs a `gh` call and no model tokens, and it prints nothing.
8. A collaborator asks for changes. The check routes the item to `plan-replies`, and `eom wait` prints one line. The driver calls `next()` → `spawn_subagent`.
9. The plan reaches `approve-plan` → `needs_person`. The driver asks the person in chat, and the person answers there or runs `eom decide` in their terminal.
10. `implement`, `review`, `rebase` and `publish` run again. This time `publish` pushes to the open PR, and `reply-pr` answers the comments the plan addressed. The item is back on `watch-pr`.
11. The PR is merged. The next check routes the item to `merged`, and its worktree is removed. `eom wait` prints nothing for it, since there's nothing to do.

## 9. Subagents: keeping them clean

EO Mini has **no memory system** of its own. A subagent's view of EO Mini is its brief and the item read tools. What can still reach a subagent is the **host's** context. EO Mini offers two levels per step (`isolation:` in the pipeline):

| Level | How | What still reaches the worker | When |
|---|---|---|---|
| `in_session` (default) | The driver spawns a subagent from the shipped definition, passing only the prompt EO Mini gave. | Claude Code: the definition sets `omitClaudeMd: true` and a `tools:` list, but managed CLAUDE.md, settings hooks and the skills list still reach it. Codex: the project's AGENTS.md and inherited MCP servers; the agent file sets `features.memories = false` and switches off `features.apps` and `features.plugins`. | Implementer and plan replies: fast, cheap, visible in the session. |
| `sealed` (phase 4) | The driver calls `start_sealed`. EO Mini starts one fresh headless run in the item's worktree as its own job, outside the host's sandbox, and renews the order's lease while it runs. | Only the brief, EO Mini's tools, and the read-only tools it's allowed, plus whatever the flags below can't keep out. | Reviewer (its value is a fresh read), or any step you want held to "only what EO Mini gave it". |

**Working in the worktree.** Worktrees sit inside the repository (§3), so both hosts already let the session and its subagents write there. Claude Code subagents don't keep a `cd` between commands, so the worker definitions say to use absolute paths or start every command with `cd <worktree> &&`. The conformance test (§17) checks that a worker's edits land in the worktree without permission prompts.

**Sealed runs, per host.** These flags come from the current docs, and the exact set is to be checked against each CLI's help when phase 4 starts:

- **Claude Code:** `claude -p` with `--permission-mode dontAsk`, an explicit `--allowedTools` list (`mcp__eom__*`, Read, Grep, Glob and a few read-only git commands), `--strict-mcp-config --mcp-config <eom only>`, and `CLAUDE_CODE_DISABLE_AUTO_MEMORY=1`. This uses the person's own sign-in. It still reads the project's committed CLAUDE.md in the worktree, which is the project's own guidance. `isolation: sealed_bare` adds `--bare`, which skips CLAUDE.md, plugins and hooks too, but needs an API key and is billed on it.
- **Codex:** `codex exec --sandbox read-only --ephemeral --ignore-user-config`, with the `eom` MCP server passed by `-c mcp_servers.eom…` (project config isn't loaded there) and `features.memories=false`.

**Models.** Every shipped worker definition sets its `model`. That's a default: a spawn call's own `model` argument, Claude Code's `CLAUDE_CODE_SUBAGENT_MODEL_FORCE`, or Codex's spawn options can override it. The conformance test checks what model each worker really ran on.

**Nested launches.** A sealed run is started by `eom mcp`, not from inside the driver's shell, and EO Mini clears inherited session variables (`CLAUDECODE` and the like) for the child. Whether Claude Code still objects to a session started under another is to check.

## 10. Scripts

**EO Mini runs scripts, not the agent.** A script's result is something EO Mini can trust only if it ran it.

- **The contract.** A script is any executable in `eom/scripts/` or shipped as `eom:<name>@<version>`. It reads one JSON object on stdin and writes one on stdout.
  - In: the item, step inputs, the worktree path, the secrets it declared, and for watch scripts the `state` it returned last time.
  - Out: `{ "result": "opened", "comment": "…", "news": [...], "state": {...} }`. A watch script may answer `{ "result": "waiting", "state": {...} }`.
- **Watch state.** EO Mini stores the `state` blob per item and step and hands it back on the next run. `watch-pr` keeps the ids of the last comment, review and check run it has seen. It also ignores comments carrying EO Mini's hidden marker, so its own replies never wake it. When an item re-enters `watch-pr`, the stored state means comments that arrived meanwhile are caught on the first check, and nothing is reported twice.
- **Manifest.** `eom/scripts/<name>.yaml` declares its results, inputs, secrets and time limit.
- **Every script runs as a job** (§7), never inside a call.
- **Item text is untrusted input.** Shipped scripts pass titles, branch names and comment text as arguments or files, never by building a shell string. The script guide says the same for custom scripts.
- **Approval.** A custom script runs only at a content hash the person approved with `eom script approve` on an interactive terminal. That's a record of intent, not a lock (§4).
- **Shipped scripts are versioned.** A release carries `eom:watch-pr@1` and, once it changes in a breaking way, `@2` alongside it. Items keep the version they started with. `eom self-update` refuses to remove a version an item in flight uses, unless the person passes `--force`, which moves those items to `needs-attention`.
- **Shipped scripts:** `worktree`, `rebase`, `publish`, `reply-pr`, `watch-pr`, `cleanup`. They need `git` and `gh`.

Trade-off accepted: the agent and EO Mini must be on the same machine, because EO Mini needs to see the worktree. Cloud agents are out of scope for the first version.

## 11. How PR review reaches the agent

The goal: no model turn while a PR is quiet, no agent started by EO Mini, and no session sitting in a long wait.

**Noticing costs no tokens.** `eom wait` is a plain process. Every minute it looks for due `watch` checks and finished jobs in the project, and starts the checks as jobs (each at its step's `every`, by default 10 minutes). `eom poll --once` and the `poll` MCP tool do one round.

**When it prints.** `eom wait` prints a line when an order becomes ready for an agent or a `needs_person` arrives. If that order is still unleased 30 minutes later, it prints again, then after an hour, then every 4 hours. So a missed or ignored line isn't lost work, and a busy session isn't flooded.

**Waking uses the host's monitor feature**, where there is one:

| Host | How it runs | Notes |
|---|---|---|
| Claude Code, interactive | A **plugin monitor** running `eom wait`. Its `when` setting starts it only once the `eom-drive` skill has been loaded in that session, so sessions doing other work never get EO Mini lines. Each printed line reaches Claude as a notification. | Plugin monitors don't start in `-p` mode, and run outside the sandbox with the person's permissions. A monitor Claude starts itself with the Monitor tool ends after 30 minutes at most and costs a turn to restart, so the plugin monitor is used instead. How `when` behaves is to check. |
| Codex app or web | No monitor feature is documented. A **standalone scheduled task per project**, every 10 minutes, set to a cheap model and low effort: "Call eom.poll. If it reports no work, stop. Otherwise call eom.next and do what it says." Each run starts a new chat, so a tick's context stays small. | Scheduled tasks exist in the Codex app and on the web, not in the CLI. Local tasks need the computer on and the app running. Polling goes through the MCP tool because Codex runs MCP servers outside its sandbox; a shell command inside it couldn't reach GitHub or the data folder. |
| Codex CLI | No scheduler. The person runs `/eom-drive` again, or uses the OS timer below for notifications. | |
| Nobody there | An **OS timer** runs `eom poll --once --notify` every 10 minutes: launchd on macOS, a systemd user timer on Linux (cron usually can't reach the desktop's notifications). | Keeps checks current and sends a desktop notification when an item needs an agent or the person. This is the reliable unattended path. |

**Several sessions, one project.** Each driving session's monitor runs `eom wait`, but only one at a time holds the project's listener claim and prints. The others stay quiet and take over if that one goes away. The order lease stops double work anyway.

**A background driver (optional).** A person who wants work to move with no terminal open can start one background session per project: `claude --bg --name eom-<project>`, then load `eom-drive` in it. The docs say a background session that's finished or waiting, and unattached, is stopped after about an hour unless it's pinned (Ctrl+T), and that a background session moves itself into its own worktree before editing unless `worktree.bgIsolation` is `none`. So it has to be pinned, `eom doctor` checks that it's still alive, and the OS timer's notification is the backstop. Whether plugin monitors run in a background session is to check.

**Giving up.** `give_up_after` on the watch step (default 14 days, counted from each entry into the step) routes to `needs-attention`.

### Experiment before the Codex and background parts are on by default

On a throwaway repository with one item and a fake PR, for each host, run two hours including an hour with no one attached and one laptop sleep. It passes when:

- every quiet check cost no model turn (Claude Code), or one short turn on the chosen model (Codex);
- a comment on the fake PR woke exactly one driving session within one interval, and an ignored line was printed again;
- the spawned implementer ran on its own model, not the watcher's;
- a permission prompt in a spawned worker showed up for the person rather than stalling silently;
- the background driver, if used, was still alive at the end.

Results go into `docs/watches.md`.

### Cost (estimates, to measure)

| Option | Model turns per project per day while PRs are quiet | Notes |
|---|---|---|
| Plugin monitor (Claude Code) | 0 | A `gh` call per open PR every 10 minutes. |
| Codex standalone scheduled task, every 10 minutes | 144 | Each is a fresh, short chat on a cheap model. Measure the tokens in the test. |
| Monitor tool started by Claude (not used) | About 48 | One restart turn every 30 minutes at most. |

### Optional: Claude Code channels

A channel can push events into a running session, much as the monitor does. It's a research preview, needs a launch flag for custom channels, and Team and Enterprise organisations must turn it on. The plugin monitor does the same job without those limits, so channels stay a later option, for example to feed GitHub webhooks through a relay.

### Dropped

- `eom wake` (EO Mini starting a headless agent on its own), and long waits inside `next`.
- A watcher per ticket, and an agent turn every tick on Claude Code.
- A Codex watcher thread that runs `eom poll` from its shell.

## 12. Person decisions

- `needs_person` tells the driver to ask the person, and carries the worker's question if there was one. The person answers in the chat, and the driver calls `decide` with their words quoted and their answer passed on.
- The person can always decide outside the agent: `eom decide EOM-12 retry --answer "admins get 10x"` in their own terminal.
- Later (phase 5), a separate `ask_person` tool can use MCP elicitation where the client supports it. It's the one tool that waits, up to 45 seconds, below Codex's 60-second limit; if the person hasn't answered by then, it returns and the item keeps waiting.
- If the person isn't there, the item waits, `project_status` lists it, `eom wait` prints it again on its schedule, and the OS timer sends a desktop notification.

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
│  ├─ scripts.md           the stdin/stdout contract, watch state, manifests, approval, untrusted input
│  ├─ isolation.md         in_session vs sealed, what each keeps out
│  ├─ watches.md           eom wait, monitors, scheduled tasks, the experiment and its results
│  └─ troubleshooting.md
├─ plugin/                 the Claude Code plugin
│  ├─ .claude-plugin/plugin.json
│  ├─ .mcp.json            ${CLAUDE_PLUGIN_ROOT}/bin/eom mcp
│  ├─ monitors/monitors.json   ${CLAUDE_PLUGIN_ROOT}/bin/eom wait
│  ├─ skills/eom-drive/SKILL.md, skills/eom-setup/SKILL.md
│  ├─ agents/eom-implementer.md, eom-reviewer.md
│  └─ bin/eom              a shim that runs the installed binary and checks its version
├─ codex/                  agent files and skills for Codex, placed by eom install
├─ templates/
│  ├─ pipelines/minimal.yaml (phase 1), delivery.yaml (phase 2)
│  └─ actions/implement.yaml, review.yaml, plan_comment_response.yaml
├─ scripts/                shipped script steps, versioned
├─ src/                    the server and CLI (§18 decision 2)
├─ tests/                  unit tests, a scripted fake driver, and conformance runs (§17)
└─ .github/workflows/      ci.yml, release.yml
```

## 14. The agent-facing install guide (`INSTALL.md`)

Written as instructions to an agent, numbered, each step with a check:

1. **Check prerequisites.** `git --version`, `gh auth status`. If `gh` isn't signed in, stop and ask the person to sign in. Don't do it for them.
2. **Install `eom`.** A release for the OS and CPU, checksum verified, or build from source. This is the one copy; the plugin and the person's terminal both use it. Check: `eom --version`. macOS and Linux first; Windows later.
3. **Connect the agent.**
   - Claude Code: install the EO Mini plugin (`claude plugin install …`), once per user. It brings the MCP server, skills, agents and the monitor.
   - Codex: `eom install --agent codex` in the project writes the MCP entry to `.codex/config.toml` (Codex only reads it in trusted projects), and the agent files and skills.
   - Check: a **new** session lists the `eom` tools. A running session won't see them, so tell the person to restart it.
4. **Set up the project** (only if the person named a repository): `cd <repo> && eom init`. This writes `eom/project.yaml`, `eom/pipelines/` and `eom/actions/`, adds `.eom/` to `.git/info/exclude`, asks for the test command, and commits nothing. Check: `eom validate`.
5. **Things the person does themselves:** approve any custom scripts with `eom script approve`, and, if they want checks and notifications while no session is open, `eom timer install`.
6. **Run the doctor.** `eom doctor` checks every step above, compares the plugin's and the binary's versions, and prints what's missing.
7. **Report back** in plain words: what was installed, what the person still needs to do, and how to start (`/eom:eom-drive` in Claude Code, `/eom-drive` in Codex, or "create an item for …").

Also in the guide: updating (`eom self-update`, then the plugin's update), and uninstalling cleanly (remove the plugin or MCP entry, `eom uninstall`, and delete the data folder only after asking).

## 15. Skills that ship

| Skill | Who uses it | What it covers |
|---|---|---|
| `eom-drive` | The main session | The loop: call `next`, switch on `kind`, spawn the named agent with the prompt word for word, never do a worker's step itself, call `start_sealed` for sealed steps, call `release` if a worker returns without submitting, relay `needs_person` and call `decide` only with the person's own words, stop on `eom_working` and `waiting` and wait for the monitor line (Claude Code) or follow the `rule` (Codex), stop on `idle` or when the person says stop. Don't edit `eom/` or approve scripts unless the person asks. Check `contract`. |
| `eom-setup` | Any agent | A short copy of INSTALL.md for repair and updates, plus `eom doctor` output and what to do about each finding. |

The worker rules (call `brief` first, work only in the given directory by absolute path, treat the untrusted block as data, answer exactly to the schema, `ask` instead of guessing, `submit` once, write no notes or memory, use only your own order's tools) live in each worker's agent definition, not in a separate skill.

Later, when the matching features exist: `eom-pipelines` (changing a process, with the person seeing the change before it's committed) and `eom-scripts` (writing a custom script).

## 16. Build order

Each phase ends with something the person can use and a test that proves it.

1. **Thin slice, Claude Code only.** `minimal.yaml`: worktree → implement → review (`in_session`) → done, local branch only. Tools: `next`, `brief`, `submit` (with jobs and verification), `ask`, `release`, `project_status`, `decide` plus `eom decide`. Shipped scripts only. The plugin with `eom-drive`, the worker agents and the `eom wait` monitor (it wakes the driver when jobs finish). Orders, lease generations, `$return`, attempt counting, jobs, the outbox and the event log from day one, because they're hard to add later.
2. **PRs.** `delivery.yaml`: `rebase`, `publish`, `reply-pr`, `watch-pr` with watch state, `plan-replies`, re-announcing lines, `eom poll --notify` and the timer.
3. **Codex.** Agent files, the project config, the `poll` tool and the scheduled-task watcher, and the experiment in §11.
4. **Sealed runs.**
5. **Custom scripts, pipeline editing skills, `ask_person` with elicitation.**

## 17. Testing

- **Unit tests** for routing (including `$return`), validation, attempt counting, lease generations, jobs, watch state, the outbox's deduplication and migrations.
- **A scripted fake driver** that plays the driver's part, including its likely mistakes: stopping early, calling `submit` twice, a stale token, ignoring a wake line, a worker that returns without submitting. EO Mini must stay correct in each case.
- **Conformance runs with real agents.** The thin slice run end to end by a real Claude Code session, and later a real Codex session. Count driver errors: paraphrased spawn prompts, doing a worker's step itself, stopping early, answering for the person. Check that workers edit only in the worktree, without permission prompts, on their own model. This is the honest comparison with EO.
- **The watch experiment** in §11.

## 18. Decisions

1. **Name.** "EO Mini" and `eom` are placeholders. Open.
2. **Language.** Open. TypeScript on Node gets the experiment answered faster, reuses EO's TypeScript directly, and fits the Claude Code plugin's tooling; it needs Node on the machine. Rust gives one static binary, the easiest thing to install, and EO's Rust ports of routing, the graph and validation can be copied in. Suggestion: TypeScript for the experiment, and port to Rust if it proves itself.
3. **Who runs scripts.** EO Mini, as jobs (§10). Decided.
4. **Default isolation.** `in_session` for workers, `sealed` for the reviewer once phase 4 lands (§16). Decided.
5. **How PR review reaches the agent.** A zero-token poller, `eom wait`, woken into a driving Claude Code session by the plugin monitor. A standalone scheduled task per project on the Codex app. An OS timer with notifications for when nobody is there. 10 minutes by default. EO Mini never starts an agent on its own. Decided December 11; the Codex and background parts are to be tested (§11).
6. **Where pipelines live.** Committed in the project under `eom/`, snapshotted per item. Decided.
7. **Agents supported at first.** Claude Code first, Codex in phase 3. Decided.
8. **Enforcement.** EO Mini guides and checks; it doesn't police the agent's tools (§4). Decided December 11.

**Assumptions:** one person on one machine, the agent runs where the repository is, macOS or Linux, GitHub as the forge.

**To check before building on them:**

- How a plugin monitor's `when` setting behaves, and whether a skill being loaded can trigger it.
- Whether plugin monitors run in a `claude --bg` session.
- The exact sealed-run flags on Claude Code and Codex, whether a sealed Claude run objects to being started under another session, and whether it can call EO Mini's MCP tools without prompts.
- Whether a Codex scheduled task's model and effort can be set when it's created by an agent, and whether a skill can create it.
- Which hosts support MCP elicitation, and in which modes.
- The real token cost of a Codex scheduled tick.

## Review history

- **December 11, round 1.** First independent review: 3 critical, 3 high, 4 medium findings. Changes:
  - Replaced the per-ticket watcher with the zero-token `eom wait` poller and the host's monitor feature.
  - Made every call fast, with jobs.
  - Added fencing, leftovers, the outbox, claims, bounded loops, cancel, the audit log and migrations.
  - Fixed the example pipeline so it passes its own validator.
  - Made answers self-contained, with a contract version.
  - Narrowed the first version and the skills, and added conformance tests.
  - Stated the guide-not-enforce stance. At the person's direction, the finding about agents being able to call any tool was not turned into enforcement.
- **December 11, round 2.** Second independent review: 1 critical, 9 high, 10 medium, 12 low. Changes:
  - `$return` routes, and the person's answer carried into the next brief, so retries go back to what failed and a worker's question gets answered.
  - `verify_failed` with the failure in the next brief, attempts counted per round, and "lease generation" separated from "attempt".
  - Worktrees inside the repository, so workers can write without prompts.
  - The unattended path is now the OS timer; a background driver is optional and must be pinned.
  - The Codex watcher is a standalone scheduled task that calls a `poll` MCP tool.
  - Sealed runs are EO Mini jobs at the driver's request, with per-host flags.
  - Decisions record their channel rather than claiming who made them.
  - The monitor starts only in driving sessions, and lines are re-announced.
  - Watch scripts keep state, and EO Mini's own comments are marked and ignored.
  - Outbox deduplication, `--force-with-lease`, a `publish` step that pushes to an open PR, `reply-pr` in the loop.
  - Draft PRs and a secret scan by default.
  - Versioned shipped scripts, project identity from the git common directory, one installed binary, host-specific agent names, and the smaller fixes.
