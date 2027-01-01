# EO Mini

> **Working name.** "EO Mini" and the command `eom` are placeholders; the final name isn't decided yet.

EO Mini is an experiment in running work through a pipeline the other way round from [EO](https://github.com/rockarxiv/Engineering-Orchestrator).

- **EO Mini is the control.** It holds the pipeline, knows which step comes next, writes each step's brief, says exactly what the answer must look like, checks the answer, runs the scripts, and moves the item.
- **The agent is the engine.** The agent session you already use (Claude Code, Codex) drives the loop by calling EO Mini's MCP tools: ask what's next, spawn the subagent it is told to, hand the answer back, ask again.

EO Mini never starts an agent on its own. The one planned exception, a sealed review run started only when the driving agent asks, is now an optional backlog item. On Claude Code, the monitor checks pull requests without spending model tokens and wakes the agent only when there is work. EO Mini guides the agent and checks what it can; it doesn't police which tools the agent calls. If this works better than EO's way, it may replace it.

> [!WARNING]
> **EO Mini can detect a PR comment or failing check without waking an idle Codex Desktop chat.** If work stalls, tell the original chat “Continue APP-1” with your item's key.
>
> For desktop alerts without model calls, run `eom timer install` once for all projects. This can run queued jobs and scripts unattended. For an agent to process feedback while you are away, use `$eom-setup` to schedule checks. The task runs every 10 minutes and uses a model turn even when nothing changes. If you leave the chat open, ask it to park the item for the scheduled task.
>
> We're waiting for a supported way to wake the chat only when work arrives. Track OpenAI's [Monitor request](https://github.com/openai/codex/issues/29922), [Desktop wake-up request](https://github.com/openai/codex/issues/61773), [inbound MCP notifications](https://github.com/openai/codex/issues/15299), and [explanation of the Desktop limitation with `codex queue`](https://github.com/openai/codex/issues/63991#issuecomment-7292528006).

## Status

Phase 1, slices 1 to 7 of [`docs/slices.md`](docs/slices.md), is built: the `eom` binary, the project store, the pipeline validator, items with their jobs and worktrees, the driver loop, commits with verification, the Claude Code plugin with its drive skill and its own implementer and reviewer agents, wake lines that bring a quiet session back when an item needs it, and release builds with `eom self-update` and `eom uninstall`. Items ran on `minimal.yaml`, a local pipeline removed in December 2026 in favour of `delivery.yaml` below: EO Mini makes the item's worktree, an implementer subagent edits it and submits, EO Mini commits the work and runs your tests on that commit in a separate verify checkout, and a reviewer subagent reads the verified change. The item ends at `done`, with the branch at the verified commit, or waits for you at `needs-attention`.

Phase 2, pull requests, is built too. `delivery.yaml` starts with a plan: the session driving the item reads the code and writes a plan, shows it to you, and only once you approve it (or after the changes you ask for) does the implementer start, with the plan in its brief and in the reviewer's. It then takes the item from your tests, run in a sandbox without the network, to a pull request on GitHub or a merge request on GitLab, ready for review: EO Mini merges the base branch in (never a rebase), scans what it would push for secrets and oversized files, pushes and opens the PR without asking. A repository with its own pull request template gets it filled in by the reviewer as the PR's description. The first PR in a repository asks you who reviews that repository's pull requests (or nobody), and EO Mini remembers the answer on this computer. It then watches the PR every 10 minutes: a failing CI run goes back to the implementer, and a collaborator's comment goes to a read-only planner whose plan you approve before anything changes or any reply is posted. `eom poll --notify` and `eom timer install` keep this going while no session is open, with a desktop notification when an item needs an agent or you, and when its PR merges. `delivery` is the only pipeline EO Mini ships and the one new items use.

Phase 3, Codex, is built. `eom install --agent codex`, run in a repository, sets Codex up there: the `eom` MCP server in `.codex/config.toml` with its tools approved, the worker agents in `.codex/agents/`, and the `eom-drive`, `eom-setup` and editing skills in `.agents/skills/`. A Codex plugin (`codex/plugin/`) carries the server and the skills instead, for every repository at once, with `eom install --agent codex --user` writing the agents to `~/.codex/agents/`. In the Codex app, `$eom-setup` creates a scheduled task that checks the repository every 10 minutes and carries items on with no chat open, through the `poll` and `item_park` tools. Every `eom mcp` records what it saw of its host, which `eom hosts` lists, for the experiment in [`docs/watches.md`](docs/watches.md). It also logs every tool call it answers, with what went back to the agent and how long it took; `eom calls` and the `item_calls` tool read that log. `eom decisions EOM-12` shows what the person was asked and shown at each decision. Each job keeps a run log, and each failed verify command its whole output; `eom logs EOM-12` lists them.

Phase 5, custom scripts and pipeline editing, is built. A project's own scripts live in `eom/scripts/`, each with a small manifest, and a pipeline step can run one or use it as a watch. An item runs the copy committed on the base branch, never your working tree's. `eom script list` shows them with their hashes, and `eom script test <name>` runs one once on a sample input. The `eom-pipelines` and `eom-scripts` skills let the agent change a pipeline or write a script: it shows you the change, writes it only on your yes in chat, and runs `eom validate`. There is no approval command for scripts; your yes in chat is the approval.

Phase 4, sealed reviewer runs, is now an optional backlog item. Phase 6, projects that span several repositories, is built in four slices: the project registry, items worked in any of a project's repositories, the tools an agent reads and changes projects with, and the `eom-projects` skill with worktrees moved to one folder per project that the host is told to allow. Phase 7, the minimal UI, is a read-only tray, `eom-tray` ([`tray/`](tray/README.md)): an icon with the count of open items and a dot when one needs you, and a panel listing them. It shows and offers nothing to press; you answer in your agent session. The builds cover Linux, macOS and Windows; Windows has no test sandbox yet, and `eom doctor` says so. The Codex plugin has run a delivery through PR review in the desktop app. The scheduled watcher, the editing skills in a live session and Windows on a real machine still need testing.

### Try it

[`INSTALL.md`](INSTALL.md) walks an agent (or you) through installing EO Mini, connecting Claude Code and setting up a project, with a check after each step. No release has been published yet, so for now build it from source: `gh repo clone rockarxiv/eo-mini`, then `cargo build --release --locked`, and put `target/release/eom` in `~/.local/bin`. Once releases exist: `gh release download --repo rockarxiv/eo-mini --pattern "eom-<target>.tar.gz*"`, check it with `shasum -a 256 -c` (on Windows the file is a `.zip`), put `eom` in `~/.local/bin`, then:

```sh
eom install                 # records where eom lives and brings every store up to date
cd your-repo
eom init                    # writes eom/, asks about files the tests need, creates the store
git add eom && git commit -m "Set up EO Mini"   # items take their rules from the base branch
eom validate                # checks eom/: pipelines, actions, project.yaml
eom doctor                  # checks the setup
eom project show            # the project and its repository
```

A project can hold more than one repository. `eom repo add ../web --name web --description "the web client"` adds one; it needs no `eom/` of its own, and its items then run the shipped pipelines on the settings given there (`--test-cmd`, `--setup-cmd`, `--setup-secrets`, `--base-branch`, `--github-repo`, `--pr-title`, `--pr-labels`, `--pr-assignees`, `--act-on-comments-from`, `--secret-pattern`). `eom validate` and `eom doctor` check those settings there, and report a missing `eom/` only where git still has one or part of it is left. With `--ask-before-push`, the shipped `delivery` asks you before each push there; `--reviewers` sets who reviews its pull requests, so EO Mini doesn't ask. An item names its repository with `item_create`'s `repo` once a project has more than one.

An agent session started outside any project's folder asks which project you mean and binds itself to it (`project_list`, `project_use`); it keeps that project across a restart of `eom mcp`. Agents can also set up and change projects (`project_create`, `repo_add`, `repo_update` and the rest), but only with your own words as `quote`, and every change is logged. From a terminal, `eom project create|update` and `eom repo add|update|remove` do the same. A repository that keeps its settings in `eom/` is changed there, not through these tools.

`eom init` asks for the test command and the setup command (which installs dependencies); both go in `eom/project.yaml`. A project set up before slice 4 can delete `eom/pipelines/try.yaml`, which nothing uses now.

Install the tray too, `eom-tray`, and have it start at login: it's in the release archives beside `eom` (build it with `cargo build --release --locked -p eom-tray` for a source build), goes next to `eom` in `~/.local/bin`, and needs a start-at-login entry (an XDG autostart file on Linux, a launchd agent on macOS, the `Run` key on Windows). [`INSTALL.md`](INSTALL.md#3c-install-the-tray-app) has the commands for each, and an agent that installs EO Mini runs them. After that, `eom self-update` updates the tray with `eom` and starts it again.

Install the Claude Code plugin, once per user. It brings the `eom` MCP server (through a small shim that runs the `eom` that `eom install` recorded), the `eom-drive` skill, the `eom-pipelines`, `eom-scripts` and `eom-agents` editing skills, the `eom-update` skill, which updates EO Mini and merges its new pipelines into each repository's `eom/`, the `eom-implementer`, `eom-reviewer` and `eom-planner` agents, and the `eom-wait` monitor, which starts with the skill and prints a line when an item needs the session (Claude Code 2.1.105 or later runs plugin monitors, in a terminal session; in a Remote Control session the driver starts it with the Monitor tool):

```sh
claude plugin marketplace add rockarxiv/eo-mini
claude plugin install eom@eo-mini
```

Then let EO Mini's workers run without a prompt for each edit:

```sh
eom permissions             # lists the rules for .claude/settings.local.json
eom permissions --write     # adds them; only if you agree with them (--user: your own settings)
```

`eom init` offers the same rules when you run it in a terminal. They allow EO Mini's tools, edits in the project's worktree folder (never a worktree's `.git` file), which they add as an extra folder, your test command, read-only git and the read-only `eom` commands. Start a new Claude Code session in the repository, then:

1. Run `/eom:eom-drive` and say "create an item for …" with a small change. A worktree appears in the project's worktree folder (`worktrees/<project>/<repo>/<KEY>` in EO Mini's data folder) on the branch `eom/<KEY>` (or a name the agent gives, built from an outside ticket like `PROJ-123`, under a prefix you can set with `eom branch-prefix set`). Claude reads the worktree itself and shows you a plan for the change: approve it, or choose `revise` and say what to change. Once you approve, it spawns `eom-implementer` with the prompt EO Mini gave, and the plan travels with the item. Without the plugin, a plain MCP server (`claude mcp add eom -- "$(command -v eom)" mcp`) still works: ask Claude to "call `next` and do what it says", and it spawns general subagents instead.
2. The implementer calls `brief`, edits the worktree and calls `submit` with a commit message. EO Mini commits the change (never your `verify.copy` files or anything `.gitignore` excludes), then runs your test command on that commit in the item's verify checkout. Claude stops while it runs; a line from the monitor ("EO Mini: APP-1 has work for an agent …") wakes it when the next step is ready. Without the monitor it waits with the `job_wait` tool.
3. Break a test on purpose (or ask for a change that does): the item comes back to the implementer with the failing output, and after three tries it waits for you at `needs-attention`.
4. When the checks pass, `eom-reviewer` reads the change. With `approved` the item reaches `done`: its worktree goes and its branch stays at the verified commit. With `changes_requested` it goes back to the implementer.
5. Answer a `needs-attention` question in the session, or from a terminal with `eom decide <decision id> retry|rework|abandon`, as `eom status` shows; the monitor wakes the session either way. A line nobody acts on comes back after half an hour, then after an hour, then every 4 hours. Interrupt a worker, or end the session mid-item, then call `next` again (from a new session too): EO Mini says the worker is running or picks the item up. `eom release <order token>` gives an order back from a terminal.
6. Abandon an item, and bring its work back with the recipe in [`docs/troubleshooting.md`](docs/troubleshooting.md). `eom gc` prunes archives older than 30 days.
7. For a pull request, create an item with the `delivery` pipeline in a repository whose `origin` is on GitHub, with `gh` signed in, or on GitLab, with `glab` signed in (see [the forge setting](docs/troubleshooting.md#publishing-to-github-or-gitlab-fails) for a company's own GitLab). After the review, a pull request opens, ready for review. The first time, EO Mini asks who should review the repository's pull requests; answer with GitHub or GitLab usernames or `no_reviewers`, and it watches the PR. To have someone else review one item's pull request, say so when you file it or later ("have Ana review EOM-12", "nobody needs to review this one"); the repository's reviewers stay as they are. Leave a comment as a collaborator: the planner's plan comes to you, and after `approved` the change is made and the reply posted. The optional [global timer](INSTALL.md#background-polling) keeps checking when every session is closed.
8. Ask the session to add a lint step to `delivery.yaml`. The `eom-pipelines` skill shows you the change and writes it on your yes; for a step that runs your own script, `eom-scripts` writes the script and its manifest the same way. Commit `eom/`, since items take their rules from the base branch.

On Codex, install the Codex plugin (`codex plugin marketplace add rockarxiv/eo-mini`, `codex plugin add eom@eo-mini`) and run `eom install --agent codex --user` once for its agents, or run `eom install --agent codex` in the repository instead; then `$eom-drive` in a new Codex chat. [`INSTALL.md`](INSTALL.md) has the details.

A project can give each worker role more skills and MCP servers, under `agents` in `eom/`; on Claude Code, `eom install --agent claude` then writes the project's own worker agents. Ask the session for it ("give the implementer the github MCP") and its `eom-agents` skill finds the name the host knows, shows you the change, writes it on your yes, runs the install and checks with `eom doctor`. [`docs/pipelines.md`](docs/pipelines.md) has the details.

A project can also define worker roles of its own, like a security reviewer or a docs writer, each a file in `eom/roles/` with its standing rules, its skills and MCP servers, and whether it may only read, run commands or edit. A pipeline step then names the role as it names a shipped one. Ask the session ("add a security reviewer after the review"), and the same skill writes the role, its action and its step on your yes. They work on Claude Code and Codex with nothing more to install, except that on Claude Code a role with skills or MCP servers needs `eom install --agent claude`.

Give the session a screenshot, a log or a spec with the work and it attaches the files to the item (`item_create`'s `attachments`, or `item_update` for an item already filed). EO Mini keeps a copy, every brief lists them, and the workers read them with `attachment_read`.

Workers can add files too, to show what they did or found: a screenshot of the page after the fix, the log of a failure. A worker pipes the bytes into `eom attach`, so nothing is left on disk; from a tool that can only save a file it gives the path, and EO Mini deletes the file once it has its own copy. It deletes only what the worker made for this: a file in the temp folder, made since that worker's step started and in no git folder. Any other file is copied and left where it is. Workers' files are kept apart from yours, with a note saying what each shows, and never go into the commit or the pull request. Later workers, the reviewer among them, open them with `attachment_read`; you list them with `eom item files APP-12` and save one with `eom item files APP-12 after.png`.

Move an item to your other computer, or hand it to a colleague, with `eom item export APP-12` and, in their clone, `eom item import <file>` (or ask the session to). Its history, files, branch and unfinished edits go along, and the copy left behind is paused, so it's worked in one place at a time. [`docs/hand-over.md`](docs/hand-over.md) says what moves and what doesn't.

Find an older item by what it was about with `eom item list "session cookie"`, or ask the session. It looks in items' keys, titles, descriptions and approved plans, newest first, and shows the words around a match in a description or a plan. `--state`, `--outcome`, `--repo` and `--has-pr` narrow it down, and without a text it lists every item.

`eom stats` says what EO Mini has done, from any folder: how many items it finished, what the reviewer and the tests caught before a pull request opened, and the tries and review rounds it took, in total and for each project and repository. `eom stats --project NAME` and `eom stats --repo NAME` add a line per item, `eom stats APP-1` shows one item, and `--json` gives everything. How it counts:

- **Review changes:** each change a reviewer listed when it sent the work back.
- **Failed tests:** test runs that failed, not single tests; EO Mini doesn't record how many tests failed in a run. **Other checks** are check runs that failed on something else, like a secret or a hook.
- **Tries:** an implementer's turns that ended with its work or with no answer, and the one at work now, over the item's whole life. A turn that ended with a question to you isn't one.
- **Review rounds:** the times it reached a review and got a verdict. A group of reviewers working at once is one round.

What was caught after an item's first pull request opened is counted apart. An item that never had one counts as before. Failures of the pull request's own CI aren't counted.

Break `eom/pipelines/delivery.yaml` and run `eom validate` again: drop a route (say `needs_input` under `implement`), or remove `review`'s `cycles_exhausted` route so its move back to `implement` has no way out. `eom validate` names the step and the rule. [`docs/pipelines.md`](docs/pipelines.md) lists every rule.

The rest of the design:

- [`docs/pipelines.md`](docs/pipelines.md): the pipeline file format and every rule `eom validate` checks.
- [`docs/plan.md`](docs/plan.md): the design, the MCP tools, the step loop, scripts, subagent isolation, how pull request review reaches the agent, the repository layout, what EO Mini guarantees and what it only guides, failure handling, the agent install guide, the skills that ship, the build order, testing, and the decisions still open.
- [`docs/slices.md`](docs/slices.md): the build order cut into small slices, each with something to try and the test that proves it.
- [`docs/scripts.md`](docs/scripts.md): project scripts: the manifest, what a script reads and answers, and how an item keeps its copy.
- [`docs/watches.md`](docs/watches.md): the Codex experiment: what EO Mini records about its host, what the Codex documentation says, and the results so far.
- [`docs/hand-over.md`](docs/hand-over.md): moving an item to another computer: what goes in the file, what stays, and importing one from someone else.
- [`docs/troubleshooting.md`](docs/troubleshooting.md): restoring an item's work from its archive, and what to do when a job or a setup fails.
- [`docs/eo-today.md`](docs/eo-today.md): how EO runs agents and scripts today, with file references, for the parts EO Mini borrows.

## License

Apache License 2.0, as EO. Code copied from EO keeps its notice.
