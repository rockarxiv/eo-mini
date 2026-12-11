# EO Mini

> **Working name.** "EO Mini" and the command `eom` are placeholders; the final name isn't decided yet.

EO Mini is an experiment in running work through a pipeline the other way round from [EO](https://github.com/rockarxiv/Engineering-Orchestrator).

- **EO Mini is the control.** It holds the pipeline, knows which step comes next, writes each step's brief, says exactly what the answer must look like, checks the answer, runs the scripts, and moves the item.
- **The agent is the engine.** The agent session you already use (Claude Code, Codex) drives the loop by calling EO Mini's MCP tools: ask what's next, spawn the subagent it is told to, hand the answer back, ask again.

EO Mini never starts an agent on its own; the one exception is a sealed review run, which it starts only when the driving agent asks. It has no daemon of its own: pull request checks run in a small poller that the agent's host keeps running, which costs no model tokens on Claude Code and wakes the agent only when there is work. On Codex, a scheduled task checks every 10 minutes, at the cost of a short model turn each time. EO Mini guides the agent and checks what it can; it doesn't police which tools the agent calls. If this works better than EO's way, it may replace it.

## Status

Plan only. No code yet.

- [`docs/plan.md`](docs/plan.md): the design, the MCP tools, the step loop, scripts, subagent isolation, how pull request review reaches the agent, the repository layout, what EO Mini guarantees and what it only guides, failure handling, the agent install guide, the skills that ship, the build order, testing, and the decisions still open.
- [`docs/slices.md`](docs/slices.md): the build order cut into small slices, each with something to try and the test that proves it.
- [`docs/eo-today.md`](docs/eo-today.md): how EO runs agents and scripts today, with file references, for the parts EO Mini borrows.

## License

Apache License 2.0, as EO. Code copied from EO keeps its notice.
