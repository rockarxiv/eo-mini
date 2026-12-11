# EO Mini

> **Working name.** "EO Mini" and the command `eom` are placeholders; the final name isn't decided yet.

EO Mini is an experiment in running work through a pipeline the other way round from [EO](https://github.com/rockarxiv/Engineering-Orchestrator).

- **EO Mini is the control.** It holds the pipeline, knows which step comes next, writes each step's brief, says exactly what the answer must look like, checks the answer, runs the scripts, and moves the item.
- **The agent is the engine.** The agent session you already use (Claude Code, Codex) drives the loop by calling EO Mini's MCP tools: ask what's next, spawn the subagent it is told to, hand the answer back, ask again.

EO Mini never starts an agent on its own; the one exception is a sealed review run, which it starts only when the driving agent asks. It has no daemon of its own: pull request checks run in a small poller that the agent's host keeps running, which costs no model tokens on Claude Code and wakes the agent only when there is work. On Codex, a scheduled task checks every 10 minutes, at the cost of a short model turn each time. EO Mini guides the agent and checks what it can; it doesn't police which tools the agent calls. If this works better than EO's way, it may replace it.

## Status

Slices 1 and 2 of [`docs/slices.md`](docs/slices.md) are built: the `eom` binary, the project store, the pipeline validator, and items with their jobs and worktrees, driven through `eom mcp`. Agent steps start in slice 3, so for now items run on a temporary `try` pipeline: EO Mini makes the item's worktree, then waits for you to finish or abandon it.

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

A project set up before slice 2 runs `eom init` again to get `eom/pipelines/try.yaml`, then commits it.

Add `eom mcp` to Claude Code as a plain MCP server, from the repository:

```sh
claude mcp add eom -- "$(command -v eom)" mcp
```

Then, in Claude Code:

1. Ask Claude to create an item on the `try` pipeline. A worktree appears under `.eom/worktrees/<KEY>` on the branch `eom/<KEY>`, and `eom status` shows the item waiting on you.
2. Make some changes in the worktree, commit some and leave some uncommitted.
3. Ask Claude to cancel the item, or abandon it yourself with `eom decide <decision id> abandon`. `eom log <KEY>` shows the archive ref, `refs/eom/archive/<KEY>/1`, and the worktree and branch are gone.
4. Bring the work back with the recipe in [`docs/troubleshooting.md`](docs/troubleshooting.md).

`eom decide <id> finish` instead removes the worktree and keeps the branch. `eom gc` prunes archives older than 30 days.

Break `eom/pipelines/minimal.yaml` and run `eom validate` again: drop a route (say `needs_input` under `implement`), or remove `review`'s `cycles_exhausted` route so its move back to `implement` has no way out. `eom validate` names the step and the rule. [`docs/pipelines.md`](docs/pipelines.md) lists every rule.

The rest of the design:

- [`docs/pipelines.md`](docs/pipelines.md): the pipeline file format and every rule `eom validate` checks.
- [`docs/plan.md`](docs/plan.md): the design, the MCP tools, the step loop, scripts, subagent isolation, how pull request review reaches the agent, the repository layout, what EO Mini guarantees and what it only guides, failure handling, the agent install guide, the skills that ship, the build order, testing, and the decisions still open.
- [`docs/slices.md`](docs/slices.md): the build order cut into small slices, each with something to try and the test that proves it.
- [`docs/troubleshooting.md`](docs/troubleshooting.md): restoring an item's work from its archive, and what to do when a job or a setup fails.
- [`docs/eo-today.md`](docs/eo-today.md): how EO runs agents and scripts today, with file references, for the parts EO Mini borrows.

## License

Apache License 2.0, as EO. Code copied from EO keeps its notice.
