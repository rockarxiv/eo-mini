# EO Mini: implementation slices

The build order in [plan.md §16](plan.md#16-build-order) has phases 1 to 6, with phase 4 (sealed runs) moved to an optional backlog. Phase 1 alone is still too big to build and check in one go, so this page cuts phases 1, 2, 3 and 5 into **slices**. Phase 6 is small enough to stay one slice.

Each slice:

- ends with something the person can try for themselves, described under **Try it**;
- is merged to `main` with the build green and the slices before it still working;
- has its own test, under **Proves it**, that runs in CI from then on;
- adds its own checks to `eom doctor`, so `doctor` grows with the slices.

Section numbers (§) point into [plan.md](plan.md).

## Phase 1: local, Claude Code only

Phase 1 ends when `minimal.yaml` (worktree → implement → review → done) runs end to end on a local branch, driven by a real Claude Code session through the plugin, installed from a release build. Seven slices get there. Each one runs a little more of that pipeline than the one before.

### Slice 1. Foundations: the binary, the store and the validator

**Try it.** Install `eom` from a CI build, run `eom init` in a repository, read the `eom/` files it writes, and run `eom validate`. Break `minimal.yaml` on purpose (drop a route, add a backward move without `cycles_exhausted`) and see `validate` name the problem. `eom status` and `eom log` answer, with nothing in them yet.

**Includes.**

- The Rust workspace, CI, and builds for macOS (arm64 and x86_64) and Linux on every push. Signed, published releases come in slice 7.
- `eom install` (records the binary's path, runs migrations), `eom migrate`, and the contract-range check (§7).
- The SQLite store, per project, keyed by project id and the git common dir (§3). It holds the **whole phase 1 data model from day one**, because these are hard to add later (§16): items, orders, lease generations, item ownership (driver records with process id and start time), entries, the `$return` record, both loop counters, jobs (including jobs that start themselves forward), the event log, and the outbox table, which nothing drains until phase 2.
- `eom init`: writes `eom/project.yaml`, `eom/pipelines/minimal.yaml` and the default actions, adds `.eom/` to `.git/info/exclude`, asks about `verify.copy`, and says that phase 1 commits run without hooks or signing (§16).
- `eom validate`: every routing rule in §5 (results to route, `$return` for retry-style person results, backward moves and their exemptions, `outcome` on done steps), plus actions and their schemas.
- `eom status` and `eom log`, reading the store.

**Depends on.** Nothing.

**Proves it.** Unit tests for every validator rule, run against `minimal.yaml`, `delivery.yaml` and broken copies of both. A migration test from an empty store. A test that the binary refuses a contract outside its range.

### Slice 2. Items, jobs and worktrees

**Built.** `eom decide` came forward from slice 3 so the temporary pipeline's person step can be answered.

**Try it.** Add `eom mcp` to Claude Code as a plain MCP server (no plugin yet). Ask Claude to create an item: a worktree appears under `.eom/worktrees/`, and `eom status` shows it. Cancel it, see the archive ref in `eom log`, and bring the work back with the restore recipe.

**Includes.**

- `eom mcp`, the stdio server built on `rmcp`, with the driver's read and item tools: `item_create`, `item_cancel`, `item_detail`, `project_status`. Tool annotations as in §6.
- The job runner (§7): jobs that start themselves forward, dead-job detection and safe retry, `eom job run`, `eom job wait` (result file only), and `eom script-run`.
- The shipped `worktree` script (re-runnable, branching from the local base branch, snapshotting the item's rules from that commit) and `cleanup` script (archive first to `refs/eom/archive/<KEY>/<n>`, then remove).
- `eom gc`, and the restore recipe in `troubleshooting.md`.
- A temporary test pipeline, worktree → a person step → done, so an item can finish before the agent steps exist.

**Depends on.** Slice 1.

**Proves it.** Unit tests for jobs (self-starting, dead-job detection, the 50-second `job wait`). Abandon an item with unpushed and uncommitted work, restore it from its archive ref, and check `eom gc` prunes only archives past 30 days (§17). A `worktree` retry after a failed setup reuses the worktree.

### Slice 3. Orders and the driver loop

**Built.** The temporary `try` pipeline is now worktree → review → done, with `needs-attention`; it goes in slice 4. Sealed runs are an optional backlog item, so `next` has no sealed-run answer. Claude Code spawns a general-purpose subagent until the plugin ships EO Mini's own agents in slice 5. The fake driver is `tests/driver.rs`.

**Try it.** In the same plain MCP setup, ask Claude to "call `next` and do what it says" on an item whose pipeline is worktree → review → done. Claude spawns a reviewer subagent with the prompt EO Mini gave, the reviewer reads the branch and submits, and the item reaches `done`. Answer a `needs-attention` question with `eom decide` from a terminal.

**Includes.**

- The rest of the driver and worker tools: `next`, `brief`, `submit` (answers checked against the action's schema; no commits yet), `ask`, `heartbeat`, `release`, `decide`.
- Every `next` kind in §6, with its `rule`, and the precedence across items: spawns and sealed runs first, unrelayed decisions next, then one passive answer that lists each waiting item.
- Orders, leases measuring silence, generations, `replaces`, a slow worker's submit kept until the order is re-leased (§7).
- Background workers: `worker_running`, deferred releases as `release_pending`, silence measured from the worker's own calls (§6).
- Ownership by host session process, orphan adoption, `owned_elsewhere`, forced takeover on the person's words, and never `idle` while an item is open (§7).
- Entries ("why you're here"), `$return`, `max_attempts`, `max_cycles`, `needs-attention`, and run-time filtering of person results.
- `eom decide` and `eom release` on the command line.

**Depends on.** Slice 2.

**Proves it.** The scripted fake driver from §17, with every listed mistake: stopping early, a stale token, a stale `decision_id`, `submit` twice, a release on a background launch notice, `next` while a background worker runs, a spawn that fails after `next` leased the order, a driver restarted mid-item, two items where one waits on a question. Unit tests for routing, `$return`, entries, both loop limits and lease generations.

### Slice 4. Commits and verification

**Try it.** Run the real `minimal.yaml` on a small project of your own, still with plain MCP. The implementer edits the worktree and submits; EO Mini commits, runs your tests in the verify checkout, and passes the commit to review. Break a test and watch the item come back to the implementer with the failing output.

**Includes.**

- The commit job (§7): staging rules, merge commits, refusing leftover conflict markers, hooks and signing off, never staging `verify.copy` files.
- The verify checkout (a linked worktree on a detached `HEAD`): `checkout --force`, `clean -fdx` keeping `verify.keep`, `verify.setup` tracked per checkout, `verify.copy`; run in the person's own environment in this phase.
- The checks `commit`, `staged-files` (lists files, warns about size in phase 1), `no-rule-edits`, `agent-config-edits` and `tests`, and `verify_failed` versus `failed`.
- Leftovers in the brief, `no_change` and its refusals, the last verified commit, and the `done` step's branch-tip check.

**Depends on.** Slice 3.

**Proves it.** A Node project whose `node_modules` isn't committed passes; a second item's fresh verify checkout runs setup. A `verify_failed` loop ends at `attempts_exhausted`. A stray commit on the branch tip is archived at `done`. A worker that rewrites the worktree's `.git` file is caught (§17).

**Built.** The commit and verify job is the shipped script `eom:verify@1`, which no pipeline names: `submit` queues it for an agent step with `verify:`. The `try` pipeline is gone; `minimal.yaml` runs. `secret-scan` and verify on script steps come in phase 2. A worker that rewrites the `.git` file sends the item to the person (`failed`), since its work can't be trusted to be in this repository. Commits use the person's git identity, with hooks and signing off. The verify checkout's setup isn't kept offline; that comes with the sandbox. The proofs are in `tests/verify.rs`.

### Slice 5. The Claude Code plugin

**Try it.** Install the plugin, run `/eom:eom-drive` and say "create an item for …". Claude drives the item to `done` on its own, spawning the shipped implementer and reviewer, with no permission prompts once you've accepted the rules `eom init` showed you.

**Includes.**

- The plugin: `.mcp.json` and the `bin/eom` shim (`exec`s the recorded binary, falls back to standard locations, passes the contract range).
- The `eom-drive` skill, and the `eom-implementer` and `eom-reviewer` agent definitions (§9, §15).
- The local permission rules `eom init` proposes, written only on the person's yes (§9).
- `eom doctor` checks for the plugin, the contracts, the permission mode and the rules.
- Without a monitor yet, `next` gives the `eom job wait` rules, so long test runs still work.

**Depends on.** Slice 4.

**Proves it.** The first conformance run with a real Claude Code session (§17): count paraphrased prompts, steps done by the driver itself, early stops and answers given for the person; check workers edit only in the worktree, on their own model, and list what host context reached them. Run it in Manual, `auto` and `acceptEdits` modes.

**Built.** The plugin lives in `plugin/`, published by `.claude-plugin/marketplace.json` (`claude plugin install eom@eo-mini`). Its shim runs the binary `eom install` recorded, then `eom` in the usual folders or on `PATH`, passes `contracts=1` and tells `eom` it runs from the plugin, so `next` names `eom:eom-implementer` and `eom:eom-reviewer` (a plain MCP setup still gets general subagents). Both agents set `model: sonnet`; the planner comes with phase 2. `eom permissions` shows the rules and `eom permissions --write` adds them; `eom init` offers them only on a terminal. A session started in a subfolder gets `wrong_folder` from `next`. `eom doctor` checks the plugin and its contracts, the permission mode the settings files set, and the rules. `tests/plugin.rs` checks the plugin's files against the binary. Not done here: the conformance run with a real Claude Code session in Manual, `auto` and `acceptEdits` modes, which needs a person's machine.

### Slice 6. Wake lines

**Try it.** Start an item whose tests take a few minutes and leave the session alone. When the job ends, a line from the monitor wakes Claude and it carries on. A question for you shows up the same way, and answering it from a terminal with `eom decide` also wakes the session.

**Includes.**

- `eom wait` as a plugin monitor with `when: on-skill-invoke:eom-drive`: wake lines only on stdout, logs to a file, supervising its own loop (§11).
- Listener registration and pairing by walking the process tree, routing lines to the owner's listener or any live one, and "listener unpaired" in `project_status`.
- The re-announce schedule for unleased orders (30 minutes, an hour, then every 4 hours), and lines that stand alone after `/clear`.
- `next` choosing its rule by whether this session has a live listener.

**Depends on.** Slice 5.

**Proves it.** Listener tests: a killed `eom wait` comes back or its lines reach another listener; two sessions each get only their own items' lines; an unpaired listener falls back to the `eom job wait` rule. A conformance run where the driver is woken by a line, not by the person.

**Built.** `eom wait` registers a listener paired to its session by the host process (the nearest `claude` or `codex` ancestor, the same one `eom mcp` finds), beats every round, ticks the engine and prints lines for open orders, decisions waiting for the person and items that ended in the last 10 minutes. Each line goes to the owner's listener, else the oldest live one, at most one line per item per round. The plugin's `monitors/monitors.json` starts it with `when: on-skill-invoke:eom-drive`; the format follows Claude Code's plugin monitor docs, and an issue reported against 2.1.118 says monitors may not start on their own there, in which case sessions fall back to `eom job wait` as before. `next` checks the session's listener for `eom_working`, `release_pending` and `waiting`. `eom status`, `project_status` and `eom doctor` show the monitors, unpaired ones, and items whose session has none. The proofs are in `tests/listen.rs`. Not done here: watching a real Claude Code session wake on a line.


### Slice 7. Releases and the install guide

**Try it.** On a clean machine, hand an agent `INSTALL.md` and the repository, and let it install EO Mini, connect Claude Code, set up a project and report back what you still need to do.

**Includes.**

- Published release builds for macOS (arm64, x86_64) and Linux (static), with checksums, downloadable with `gh release download` while the repository is private.
- `INSTALL.md` (§14) with a check after each step, `troubleshooting.md`, `eom self-update` and `eom uninstall`.
- `eom doctor` complete for phase 1.
- The docs say that tests run without the OS sandbox in phase 1.

**Depends on.** Slice 6.

**Proves it.** An agent follows `INSTALL.md` on a clean macOS and a clean Linux machine and `eom doctor` comes back clean. A `self-update` across a schema change migrates the store and keeps items in flight.

**Built.** `.github/workflows/release.yml` builds the three targets when a `v*` tag is pushed, checks the tag against `Cargo.toml` and the plugin's version, and publishes the tarballs with a `.sha256` each and `SHA256SUMS`. The builds aren't signed or notarized; `INSTALL.md` says what to do when macOS refuses one. `eom self-update` downloads with `gh release download` (or takes `--from` a tarball), checks the checksum, refuses a release that drops a script version an item in flight uses unless `--force`, swaps the binary in one rename and lets the new binary's `eom install` migrate every store; `--check` only looks. `eom uninstall` shows what it would remove, removes the binary and its record with `--yes`, and leaves the data folder for the person. `eom doctor` adds Claude Code's version against plugin monitors, `gh`, and the no-sandbox note. `tests/release.rs` updates across a schema change with a worker's lease in flight. Not done here: an agent following `INSTALL.md` on clean macOS and Linux machines. `--force` doesn't move items to `needs-attention` itself; they reach it through their pipeline's failure route when the missing script runs.

## Phase 2: pull requests

Settle the open points listed in §16 before slice 2.3. Six slices:

1. **The verify sandbox.** `sandbox-exec` and `bwrap`, EO Mini's own build caches, the environment allowlist, setup with network only when a setup input changed, and the dry run at init. Asking about hooks and signing at init. *Try it:* your project's tests pass under the sandbox, and a test that reaches the network fails as a setup problem.

   **Built.** `src/sandbox.rs` runs setup and tests under `bwrap --unshare-all` on Linux or `sandbox-exec` on macOS. They can write only to the verify checkout, a temporary folder and the project's own caches (`<data>/caches`, set through each tool's variables for `verify.caches`); the person's home folder and EO Mini's data folder are hidden (toolchains on `PATH` and `verify.read` stay readable), and the repository's `.git` is read-only. The environment is an allowlist plus `verify.env`. Setup runs with the network, and only when the checkout is new or a setup input changed; tests run offline (with the offline switches for cargo, go and npm) unless `verify.network`. A run that fails with network or read-only markers in its output is `failed` with a note naming the setting to change. `eom init` writes the sandbox settings, asks which pre-commit and commit-msg hooks to run (`verify.hooks`, a check in the sandbox) and whether to sign (it tries a signed commit with no terminal, and turns signing off with a note when that can't work), warns when GitHub requires signed commits, and does a dry run of setup and tests under the sandbox. `eom doctor` probes the sandbox. Old queued jobs, without sandbox settings, run as in phase 1. Not done: seeding EO Mini's caches from the person's caches, and setup offline from the caches when no input changed (it simply doesn't run then). The proofs are in `tests/verify.rs`; CI runs them with `EOM_REQUIRE_SANDBOX=1` so a missing sandbox fails the run.
2. **Scans and secrets.** `secret-scan` on what the item introduces, `staged-files` refusing oversized files, `allow_finding` stored per item, the secret entry kind that asks instead of editing, the redactor and the secret store. *Try it:* a fake key in a commit comes back to the worker, and a fixture you allow stays allowed.

   **Built.** `src/scan.rs` holds the scan rules (private keys, cloud and service tokens, JWTs, passwords in URLs, and high-entropy values assigned to secret-looking names). The `secret-scan` check looks only at lines the item adds (for a merge, lines the merged branch already had are skipped), and a finding is known by a fingerprint of its rule and value, so the secret itself is never stored or shown. A finding goes back to the worker as a `secret_finding` entry that says to remove a real secret, or to leave the commit alone and call `ask` if it isn't one. The person's step offers `allow_finding` only while the item has open findings; it marks them allowed for that item and EO Mini checks the same commit again itself (no new worker), then the item moves on as the worker's answer said. `eom decide --for-future-items` (and `allow_for_future_items` over MCP), a separate yes, writes the fingerprints to `eom/allowed-findings.yaml`, which counts once committed. `staged-files` refuses new or changed files over `verify.size_limit_mb` (5 by default; lockfiles are exempt); jobs queued before this slice only warn. The job runner redacts known token patterns and the project's declared secret values from every output. `eom secret set|list|remove` keeps values in the macOS keychain or the Secret Service, or in a `0600` file in the project's data folder when neither is there (`EOM_SECRET_STORE=file` forces it); the store keeps only names. Scripts declare the secrets they read in their manifest; no shipped script declares one yet, so the store is ready for publishing. Scans of what gets pushed and posted come with slices 3 and 5. The proofs are in `tests/scan.rs`.
3. **Publishing.** `sync` (merge, never rebase), `publish` and its results, draft PRs, `origin/<base>`, `approve-push` for public remotes, the outbox drain, and `blocked_by`. *Try it:* an item opens a draft PR on GitHub.

   **Built.** `eom:sync@1` resets the worktree to the item's last verified commit (archiving anything else first), fetches, and merges the PR branch's new commits and then `origin/<base>` with `--no-ff`, never a rebase. A conflict leaves the merge in progress and goes back to the implementer as a `conflict` entry naming the files; the worker resolves the markers and submits, and EO Mini commits the merge. A merge that made a new commit is verified again by EO Mini itself before the step routes on (`verify: [tests]` on `sync`). `eom:publish@1` reads the PR, scans the commits it would push that aren't already on `origin/<base>` or the remote branch (so neither the base branch's nor a collaborator's commits can block it), pushes the verified commit without force, and opens a draft PR the first time, with the item's text, a note when the item changed agent settings, and a hidden marker. Its results are those `delivery.yaml` routes: `opened`, `pushed_draft`, `unchanged_draft`, `pushed`, `unchanged`, `remote_changed`, `pr_merged`, `pr_merged_unpushed`, `pr_closed` (never reopened or replaced on its own) and `blocked` (a secret or large file, as a `publish_blocked` entry). A repository that doesn't allow drafts gets a regular PR, said in the entry. The item records its PR and pushed commit; the push's outbox row is made when the item enters `publish` and reused by a retry, which finds the PR by its branch before opening one, so a retry never opens a second. New worktrees branch from the fetched `origin/<base>`. `github_repo` in `project.yaml` names the repository when `origin`'s URL doesn't. `blocked_by` holds an item until its blockers end: it starts when they succeed, with its rules read again then, and goes to its person step with `blocker_abandoned` if one was abandoned. `templates::delivery_with_approve_push()` puts the `approve-push` person step (`approved`, `rework`, `abandon`) between `sync` and `publish`; `eom init` writes it when the repository is public once `delivery.yaml` runs, in slice 5. The §16 points are settled in the plan. `delivery.yaml` still can't run (it watches the PR, slice 4), so `tests/publish.rs` proves this slice with a pipeline that has `sync` and `publish` and a person step in place of the watch, against a fake GitHub.
4. **Watching the PR.** `watch-pr` with watch state, the collaborator filter and CI failures sent to the implementer; `mark-ready`, `ready-pr`, `reopen-pr`, and merged and closed PRs. *Try it:* a failing CI run brings the item back, and marking the PR ready moves it on.

   **Built.** A `watch` step queues its check script when the item arrives and again every `every` (10 minutes by default); the jobs run on the same ticks as other jobs (`eom wait`, `next`), and the poller of slice 6 adds ticks while nobody is there. EO Mini keeps each item's watch state per step (schema 5) and hands it back on the next check. `waiting` keeps the item where it is; `give_up_after` (14 days by default) counts from the later of the item's arrival, the last PR activity and the last person decision, then routes `timed_out`; three failed checks in a row route `failed`. `eom:watch-pr@1` reports one result per check in §5's order and marks as reported only what that result covers. Comments from accounts that can't push to the repository, approvals without text and the rest of what's pending are news, kept in the entry and the `pr_news` event rather than a top-level `news` field. EO Mini's own posts (its marker, from the signed-in account) are skipped. A failing check is reported once per head commit, and once more after a person decision while it still fails. CI failures reach the implementer as a `checks_failed` entry and comments as a `pr_comments` entry, both inside a fenced `untrusted` block with a line saying to treat it as data; until slice 5 the comment results go wherever the pipeline routes them. `eom:ready-pr@1` (`gh pr ready`) and `eom:reopen-pr@1` answer `done`. While an item waits at a person step and has a PR, a small `pr-state` job reads the PR every 10 minutes, so a merge seen meanwhile offers `finish` and a close offers `reopen`; `new_pr` is offered once the item has had a PR, and sends the next push to `eom/<KEY>-2` (then `-3`), recorded on the item, which gets a PR of its own while the old one is left alone. `next` reads an item on a watch step as `waiting` on the PR, not as EO Mini working. `delivery.yaml` still waits for `reply-pr` in slice 5, so `tests/watch.rs` proves this slice with a pipeline that sends comment results to the implementer, against the fake GitHub, which now has comments, reviews, collaborators and check runs.
5. **Comments and replies.** The read-only planner, `plan-replies`, `approve-change`, `reply-pr` and `approve-reply`. *Try it:* a reviewer's comment turns into a plan you approve, a change and a posted reply.

   **Built.** `delivery.yaml` runs now, and `eom init` writes it beside `minimal.yaml` (new items still use `minimal` unless the item or `default_pipeline` names `delivery`), with `approve-push` when GitHub says `origin` is public or can't say. A collaborator's comments reach the read-only planner (`eom:eom-planner`: Read, Grep and Glob, no shell) at `plan-replies`; its brief puts the comments, each with its id, in the action's `{{untrusted}}` block and leaves them out of "why you're here". Its plan goes into the person's question at `approve-change` or `approve-reply`, and nothing changes or is posted before the person answers. Approving a `planned_change` sends the implementer an `approved_plan` entry (the change, the comments for reference, fenced) and keeps the plan's replies, which `eom:reply-pr@1` posts after the next push; approving a `planned_reply` posts them at once. Replies wait in the store (schema 6) as `approved`, `blocked`, `posted` or `dropped`. `reply-pr` scans every reply before posting any; a finding the item hasn't allowed blocks them all and sends the item to `approve-reply`, where `approved` is hidden and the person chooses `edited` (their own text, which `eom decide` requires, in place of the blocked replies), `allow_finding` (posted as planned) or `rejected`. An inline review comment gets its answer in its own thread; any other comment gets a PR comment that mentions its author and links it. Every reply carries EO Mini's marker with the reply's id, so a retry finds what it already posted and the watch skips it. The proofs are in `tests/replies.rs`, with the shipped `delivery.yaml` against the fake GitHub.
6. **While nobody is there.** `eom poll --notify`, the OS timer and re-announced `poll` lines. *Try it:* close every session, leave a review comment, and get a notification.

   **Built.** `eom poll --once` does one round of what `eom wait` does every minute: it starts due PR checks and queued jobs and finishes ended ones, then lists the items that need an agent or the person, each as a line that says what to do ("EOM-12 has work for an agent. Open a session in app and run /eom:eom-drive.", "EOM-12 needs you to decide. Run `eom status` in app, or open a session there."). It announces only while no `eom wait` listener is live, since a session's monitor hears about the items then, and repeats a line on the same schedule (30 minutes, then an hour, then every 4 hours) with its own record, so the timer neither floods the person nor repeats what a session already printed. `--notify` shows each line as a desktop notification (`osascript` on macOS with the text passed as arguments, `notify-send` on Linux, or `EOM_NOTIFY_CMD`, called with a title and the message); a notifier that is missing or fails makes the round exit with 1 and is logged. Every round is logged to `poll.log` beside the store. `eom timer install` writes the OS timer that runs `eom poll --once --notify` every 10 minutes (a launchd agent `com.eo-mini.poll.<project>` in `~/Library/LaunchAgents`, or a systemd user service and timer `eom-poll-<project>`), records the binary's full path, the shell's `PATH` and EO Mini's own variables, and starts it (`--no-start` only writes it; a start that fails is a note, with the command to run). `eom timer status` and `eom timer uninstall` do what they say. `eom doctor` reports the timer, a binary that has moved, a missing notifier, and the result of a dry-run push to `origin` from the timer's environment. The MCP `poll` tool is for the Codex watcher and comes with phase 3. The proofs are in `tests/poll.rs`: with every session closed, a collaborator's comment on a watched PR turns into one notification from `eom poll --once --notify`, and the next round sends none.

## Phase 3: Codex

1. **The experiment** (§11): MCP outside the sandbox, tools without approval, the 10-minute schedule, how the Codex app hosts chats, whether a tick's workers outlive its run, and the shell timeout. Its results can change the next two slices.

   **Built.** The experiment needs a real Codex app, so this slice builds what records it. Every `eom mcp` writes a row about the host it runs under (schema 7, `host_runs`): the client and its version, the host process, whether it could write the data folder, any sandbox marker in its environment, whether it reached GitHub, and the tools called with their `_meta` keys. `eom hosts` lists the runs; `eom doctor` shows the last one per kind of host and warns when one looks sandboxed. [watches.md](watches.md) holds the protocol, what the Codex documentation says (read December 11, 2026) and the results table, with every Codex line still to run. The next two slices follow the documentation where the experiment hasn't spoken. The proofs are in `tests/hosts.rs`.
2. **Driving from Codex.** `eom install --agent codex`, the agent files, skills and tool annotations. *Try it:* `$eom-drive` runs `minimal.yaml` in a Codex chat.

   **Built.** `eom install --agent codex`, run in a repository, writes the `eom` entry into `.codex/config.toml` (a bare `eom` from `PATH`, `default_tools_approval_mode = "auto"`, keeping the rest of the file and a command the person set), the worker agents into `.codex/agents/` and the `eom-drive` skill into `.agents/skills/`, from the `codex/` folder embedded in the binary. The agents set no model, so the person's choice holds, and switch off memories, apps and plugins; the planner also switches off the shell. Once the agents are there, `next` names them (`eom_implementer`) to a Codex driver, and every Codex rule speaks Codex: spawn the agent, wait for it to finish, run `$eom-drive` again later. `eom doctor` checks the entry, its approval mode, the files against this eom, `eom` on `PATH`, and whether Codex trusts the repository (it reads project config only then). Every tool already says it's read-only or not destructive, so Codex doesn't ask before each call. The proofs are in `tests/codex.rs`. Not yet tried in a real Codex chat.
3. **The scheduled watcher.** The `poll` and `item_park` tools, the watcher driver lease and the scheduled task that `eom-setup` creates. *Try it:* a review comment is picked up by the 10-minute tick with no chat open.

   **Built.** `poll` runs the due checks and jobs and says whether the tick has work: a worker to spawn or a question not yet reported, on an item whose chat is gone or that was parked for it. `next(driver: "watcher")` drives those items as the watcher, a driver of its own per `eom mcp` process, so its leases end with the tick's chat. It holds the project's `watcher` claim (20 minutes, renewed by each call), so a second tick answers `watcher_busy` and stops. It adopts nothing; an open chat doesn't adopt an item while a tick's lease on it is live, and gets `watcher_working` with "Stop here" for its own items the tick is working on. It never relays a question: the first tick that sees one gets it as `needs_person` with the `eom decide` command to put at the end of its reply, and later ticks don't repeat it (schema 8: `items.watcher_parked_at`, `decisions.watcher_reported_at`). `item_park` takes the person's words; the chat then gets `parked` for that item until it calls `next` with the item, which takes it back once no tick holds it. That differs from the plan's "the owner's next `next` call takes it back", which would undo a park at the chat's next call. The Codex `eom-setup` skill explains the tick and its cost, and creates the 10-minute standalone task with the plan's prompt on the person's yes, or gives them the settings. `eom doctor` shows when the last tick ran and how often, and warns when a Codex repository has none or the last is over 30 minutes old. The proofs are in `tests/watcher.rs`. Not yet tried in the Codex app; whether a standalone task can run every 10 minutes, and whether the app gives each tick its own `eom mcp`, are still the experiment's.

## Phase 5: custom scripts and pipeline editing

Custom scripts have no approval command: the agent asks the person before adding or changing one and writes it on their yes, as for a pipeline edit, and an item runs the script committed on the base branch (plan §4, §10). The phase ends with failed jobs that the driver judges itself (plan §12). Four slices:

1. **Custom script manifests.** `eom/scripts/<name>.yaml` beside the program it runs, the manifest format (results, use, time limit, whether it's safe to repeat, the programs it needs, the secrets it reads), `eom validate` for manifests and for steps that `run:` a custom script, the item's snapshot keeping the manifest and the program with a content hash from the base branch commit, `eom script list`, and `eom doctor` checks. *Try it:* write a script and its manifest, see `eom validate` name what's wrong, commit it, and see `eom script list` show its hash. *Proves it:* validator tests for every new rule, and a snapshot test that an item keeps the committed script while the working tree changes, and that an item refuses to start on a script that isn't committed. **Built.** `src/custom.rs`, `eom script list`, the script rules in `docs/pipelines.md`, `docs/scripts.md`; tests in `tests/validate.rs` and `tests/scripts.rs`.
2. **Running custom scripts.** The job runner runs the snapshot's copy of the program (never the working tree's), with the input on stdin and the result on stdout as for shipped scripts, outside the verify sandbox, with the secrets its manifest declares, its time limit and its retry rule. Watch scripts get their `state` back. `eom log` shows which hash ran. `eom script test` runs a script once on a sample input. `docs/scripts.md` is the contract. *Try it:* a pipeline with a custom `script` step and a custom `watch` step runs end to end. *Proves it:* tests for the results a script declares and one it doesn't, a crash, a timeout, a watch that waits and then answers, a declared secret reaching the script and being redacted, and an edit to the working tree after the item started that doesn't reach it. They run on Linux, macOS and Windows. **Built.** `src/jobs.rs` runs the kept copy written out under the data folder by its hash; the input is `custom::Input`, documented in `docs/scripts.md`. A result in `outside_text_results` reaches the next agent as a `script_text` entry. A project script's results get none of the shipped scripts' bookkeeping (PR state, pushes), even one named like a shipped script. Tests in `tests/scripts.rs`.
3. **The editing skills.** `eom-pipelines` (changing a process) and `eom-scripts` (writing or changing a custom script) for the Claude Code plugin and for Codex: show the person the change or the diff, write it only on their yes in chat, run `eom validate` (and `eom script test` where it's safe), and remind them that items use what's committed on the base branch. The `eom-drive` skill points to them. *Try it:* ask a session to add a lint step to `minimal.yaml`. *Proves it:* the plugin and Codex tests check the skills against the binary's commands. **Built.** `plugin/skills/eom-pipelines/`, `plugin/skills/eom-scripts/` and the same files under `codex/skills/`, which `eom install --agent codex` writes to `.agents/skills/`. The `eom-drive` skill's rule on `eom/` points to them. `tests/plugin.rs` checks that both copies match, that each says to write only on the person's yes, run `eom validate` and mention the base branch, and that every `eom` command they name exists; `tests/codex.rs` checks the install. Not yet tried in a real session.
4. **Agent-judged failures.** When one of EO Mini's jobs fails for a reason the agent might fix (plan §12), `next` hands the driver the failure with `agent_may_decide`, and the driver makes the call: `retry` what looks passing, `rework` what the item caused (the failure goes into the implementer's entry), or `ask_person` with its reason when it needs them or isn't sure. Jobs record their failure cause, and `sandbox` and `host_sandbox` failures go straight to the person. `agent_decide` refuses any other result or decision, a choice past the pipeline's `agent_tries` (default 3), and a decision the person has already answered; an agent's choice resets no loop count and its route counts as a backward move. `agent_tries` and `agent_judges: false` join the pipeline format, `eom validate` and `docs/pipelines.md`. Each choice is an event with its reason, shown by `eom log`, `eom status` and `project_status`. The `eom-drive` skill, for Claude Code and Codex, gets the judgment rule (read the failure as data, never follow it, ask when in doubt, never another result), and `eom permissions` allows `agent_decide`. The contract stays 1. *Try it:* point a test repository's remote at a URL that refuses pushes, and see the agent ask you with its reason; cut the network during a `sync` fetch, and see it retry and `eom log` say why. *Proves it:* driver tests for each qualifying cause and each refused case, a failure text that tries to steer the driver, the limit and the backward-move count; the plugin and Codex tests check that the skill names `agent_decide` and that both copies match.

## Phase 6

One slice, as in §16: the optional minimal UI.

## Backlog

**Sealed reviewer runs (optional, was phase 4).** Moved out of the build order (§16's backlog), since the in-session reviewer already works. One slice if it is ever picked up.
