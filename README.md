# EO Mini

> **Working name.** "EO Mini" and the command `eom` are placeholders; the final name isn't decided yet.

EO Mini is an experiment in running work through a pipeline the other way round from [EO](https://github.com/rockarxiv/Engineering-Orchestrator).

- **EO Mini is the control.** It holds the pipeline, knows which step comes next, writes each step's brief, says exactly what the answer must look like, checks the answer, runs the scripts, and moves the item.
- **The agent is the engine.** The agent session you already use (Claude Code, Codex) drives the loop by calling EO Mini's MCP tools: ask what's next, spawn the subagent it is told to, hand the answer back, ask again.

EO Mini starts no agents and runs no daemon. Pull request checks run in a small poller that costs no model tokens and wakes the agent only when there is work. EO Mini guides the agent and checks what it can; it doesn't police which tools the agent calls. If this works better than EO's way, it may replace it.

## Status

Plan only. No code yet.

- [`docs/plan.md`](docs/plan.md): the design, the MCP tools, the step loop, scripts, subagent isolation, how pull request review reaches the agent, the repository layout, what EO Mini guarantees and what it only guides, failure handling, the agent install guide, the skills that ship, the build order, testing, and the decisions still open.
- [`docs/eo-today.md`](docs/eo-today.md): how EO runs agents and scripts today, with file references, for the parts EO Mini borrows.

## License

Apache License 2.0, as EO. Code copied from EO keeps its notice.
