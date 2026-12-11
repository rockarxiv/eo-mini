# EO Mini

> **Working name.** "EO Mini" and the command `eom` are placeholders; the final name isn't decided yet.

EO Mini is an experiment in running work through a pipeline the other way round from [EO](https://github.com/rockarxiv/Engineering-Orchestrator).

- **EO Mini is the control.** It holds the pipeline, knows which step comes next, writes each step's brief, says exactly what the answer must look like, checks the answer, runs the scripts, and moves the item.
- **The agent is the engine.** The agent session you already use (Claude Code, Codex) drives the loop by calling EO Mini's MCP tools: ask what's next, spawn the subagent it is told to, hand the answer back, ask again.

EO Mini never starts an agent on its own; the one exception is a sealed review run, which it starts only when the driving agent asks. It has no daemon of its own: pull request checks run in a small poller that the agent's host keeps running, which costs no model tokens on Claude Code and wakes the agent only when there is work. On Codex, a scheduled task checks every 10 minutes, at the cost of a short model turn each time. EO Mini guides the agent and checks what it can; it doesn't police which tools the agent calls. If this works better than EO's way, it may replace it.

## Status

Slices 1 to 3 of [`docs/slices.md`](docs/slices.md) are built: the `eom` binary, the project store, the pipeline validator, items with their jobs and worktrees, and the driver loop, all through `eom mcp`. The agent session calls `next`, spawns the subagent it is told to, and the subagent reads its brief and submits an answer that EO Mini checks and routes. Commits and verification arrive in slice 4, so for now items run on a temporary `try` pipeline: EO Mini makes the item's worktree, a reviewer subagent reads the branch and submits, and the item ends at `done` or waits for you at `needs-attention`.

### Try it

Download `eom` for your machine from the latest [CI run](../../actions/workflows/ci.yml) (artifacts `eom-aarch64-apple-darwin`, `eom-x86_64-apple-darwin`, `eom-x86_64-unknown-linux-musl`), or build it with `cargo build --release`. Builds aren't signed until slice 7, so on macOS run `xattr -d com.apple.quarantine eom` once after unpacking.

```sh
eom install                 # records where eom lives and brings every store up to date
cd your-repo
eom init                    # writes eom/, asks about files the tests need, creates the store
git add eom && git commit -m "Set up EO Mini"   # items take their rules from the base branch
eom validate                # checks eom/: pipelines, actions, project.yaml
eom doctor                  # checks the setup
```

A project set up before slice 3 has slice 2's `try.yaml`: delete `eom/pipelines/try.yaml`, run `eom init` again to get the new one, and commit it.

Add `eom mcp` to Claude Code as a plain MCP server, from the repository:

```sh
claude mcp add eom -- "$(command -v eom)" mcp
```

Then, in Claude Code:

1. Ask Claude to create an item on the `try` pipeline, then to "call `next` and do what it says". A worktree appears under `.eom/worktrees/<KEY>` on the branch `eom/<KEY>`, and `next` has Claude spawn a reviewer subagent with the prompt EO Mini gave.
2. The reviewer calls `brief`, reads the branch and calls `submit`. With `approved` the item reaches `done`: its worktree goes and its branch stays.
3. With `changes_requested` (or a question the reviewer `ask`s you), the item waits at `needs-attention`. Claude asks you; you can also answer from a terminal with `eom decide <decision id> retry|keep|abandon`, as `eom status` shows.
4. Interrupt the reviewer, or end the Claude Code session mid-review, then call `next` again (from a new session too): EO Mini says the worker is running or picks the item up, and offers the review again. `eom release <order token>` gives an order back from a terminal.
5. Abandon an item, and bring its work back with the recipe in [`docs/troubleshooting.md`](docs/troubleshooting.md). `eom gc` prunes archives older than 30 days.

Break `eom/pipelines/minimal.yaml` and run `eom validate` again: drop a route (say `needs_input` under `implement`), or remove `review`'s `cycles_exhausted` route so its move back to `implement` has no way out. `eom validate` names the step and the rule. [`docs/pipelines.md`](docs/pipelines.md) lists every rule.

The rest of the design:

- [`docs/pipelines.md`](docs/pipelines.md): the pipeline file format and every rule `eom validate` checks.
- [`docs/plan.md`](docs/plan.md): the design, the MCP tools, the step loop, scripts, subagent isolation, how pull request review reaches the agent, the repository layout, what EO Mini guarantees and what it only guides, failure handling, the agent install guide, the skills that ship, the build order, testing, and the decisions still open.
- [`docs/slices.md`](docs/slices.md): the build order cut into small slices, each with something to try and the test that proves it.
- [`docs/troubleshooting.md`](docs/troubleshooting.md): restoring an item's work from its archive, and what to do when a job or a setup fails.
- [`docs/eo-today.md`](docs/eo-today.md): how EO runs agents and scripts today, with file references, for the parts EO Mini borrows.

## License

Apache License 2.0, as EO. Code copied from EO keeps its notice.
