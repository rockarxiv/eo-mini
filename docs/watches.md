# Watches and hosts: the phase 3 experiment

[plan.md §11](plan.md#11-how-pr-review-reaches-the-agent) puts an experiment before the Codex parts are on by default. This page holds its protocol, what the hosts' documentation says, and the results. Results are filled in by whoever runs it; a line that says **not run yet** hasn't been checked on a real host.

## What EO Mini records for you

Every `eom mcp` writes one row about the host it runs under. `eom hosts` lists them, newest first, and `eom doctor` shows the last one per kind of host (Claude Code, Codex, other):

- **The client** and its version, from the MCP handshake (`codex-mcp-client`, `claude-code`, …), and the protocol version. EO Mini picks its rules from the client's name (plan §6).
- **The host process** `eom mcp` found above it, which becomes its driver (plan §7). A run with no host process means items can't be tied to a session.
- **Whether it ran outside the host's sandbox**: it could write EO Mini's data folder, no sandbox marker (`CODEX_SANDBOX`, `CODEX_SANDBOX_NETWORK_DISABLED`, `SANDBOX_RUNTIME`) was in its environment, and it reached GitHub's API (or the HTTPS proxy, when one is set) within 4 seconds. A run that looks sandboxed makes `eom doctor` warn: such an `eom mcp` can't start jobs or push.
- **The tools called** and how often, with the first and last call. Calls that arrive in a scheduled run show that the tools ran without an approval prompt there, since a run that needs one fails (below).
- **Every `_meta` key** the client sent with `project_status`, `item_create` or `next`. A key that carries a conversation or thread id would let EO Mini tie items to the conversation instead of the host process (plan §7).

So most of the experiment is: do the thing on the real host, then run `eom hosts` and `eom doctor` in the project.

## What the documentation says (read December 11, 2026)

From the Codex documentation at developers.openai.com/codex (it now redirects to learn.chatgpt.com):

- **MCP servers** are configured under `[mcp_servers.<name>]` in `~/.codex/config.toml`, or in the project's `.codex/config.toml`, which Codex reads only for trusted projects. Keys include `command`, `args`, `env`, `env_vars`, `cwd`, `startup_timeout_sec` (default 10), `tool_timeout_sec` (default 60), `enabled`, `enabled_tools`, `disabled_tools`, `default_tools_approval_mode` (`auto`, `prompt`, `writes`, `approve`) and `tools.<tool>.approval_mode`. `writes` asks before any tool not marked read-only. **The page doesn't say whether stdio servers run inside the sandbox.**
- **Scheduled tasks** (the Codex app's former "automations") live on the app's Scheduled page, which works as an inbox with an unread mark. A task is **standalone** (each run starts a new chat) or **in-chat** (runs return to one chat and its context). Schedules are presets or an RFC 5545 rule (`RRULE:…`). **No minimum interval is stated**; minute intervals are mentioned for in-chat tasks. In a git repository a task runs in the local project or in a background worktree. Project tasks need the computer on and the app running. Runs use the default sandbox settings and `approval_policy = "never"` where the organisation allows, so an action that needs approval fails. Model and reasoning effort can be set per task. A chat or a skill can create or update scheduled tasks.
- **Subagents.** Custom agents are TOML files in `.codex/agents/` (project) or `~/.codex/agents/`, one per file, with `name`, `description` and `developer_instructions` required, and `model`, `model_reasoning_effort`, `model_reasoning_summary`, `model_verbosity`, `features.shell_tool`, `features.apps`, `features.plugins`, `features.memories`, `features.request_permissions_tool` and `skills.config` optional. `sandbox_mode`, `approval_policy`, `model_provider` and `mcp_servers` in an agent file are ignored: subagents inherit the parent's sandbox, approvals and MCP servers. An agent file's `model` and effort win over the spawn call's. Built-in agents are `default`, `worker` and `explorer`. In non-interactive runs an action that needs new approval fails and the error goes back to the parent.
- **Skills** live in `.agents/skills/` (from the working folder up to the repository's top) or `~/.agents/skills/`, each a folder with `SKILL.md` (`name` and `description` in the front matter). An optional `agents/openai.yaml` sets `policy.allow_implicit_invocation` and tool dependencies. They're invoked as `$name`. The documentation doesn't say whether a skill can set the model or effort.

Claude Code's side was settled in phase 1: MCP servers and plugin monitors run outside its command sandbox.

## The protocol

On a throwaway repository with EO Mini set up, a fake PR on a private GitHub repository, and one item on `delivery.yaml`. Two hours per host, including an hour with nobody attached and one laptop sleep.

1. **MCP outside the sandbox.** Open a Codex chat in the project (workspace-write sandbox, the default) and run `$eom-drive`. Then `eom hosts`: the Codex run should say "ran outside the host's sandbox". If it says "looks sandboxed", stop: the Codex parts can't work, and the OS timer is the only unattended path.
2. **Tools without approval.** With `default_tools_approval_mode = "auto"` (what `eom install --agent codex` writes), the driver's tools run without a prompt in the chat. In a scheduled run, `eom hosts` shows the tick's calls.
3. **The 10-minute schedule.** Create the standalone scheduled task with `$eom-setup` (slice 3.3), every 10 minutes, on the local project. After an hour, `eom hosts` should list about six Codex runs whose only call is `poll`.
4. **Ticks carry work forward.** Create an item in an interactive chat, park it (`item_park`), close the chat, and leave a review comment on the PR. Within one interval a tick should take the comment through the planner, and its reply should show the pending decision in the Scheduled inbox. Stop a tick partway (close the app while it runs) after `next` gave it a question: a tick about an hour later should show the same question again.
5. **Workers.** The spawned workers ran on their own agent files' models and edited the worktree without prompts. A worker forced to need a permission fails visibly, back in the tick's reply, rather than stalling.
6. **Jobs outlive the chat.** A verify job started in a tick finishes, or is noticed dead and retried, after the tick ends.
7. **Conversation ids.** Whether `eom hosts` shows a `_meta` key that names the conversation.
8. **The shell time limit.** `eom job wait` returns within 50 seconds; check it isn't cut off by the host first.

For Claude Code, the same with the plugin monitor in place of the scheduled task (plan §11's table), plus: a monitor whose `eom wait` was killed came back, or its lines reached another listener.

## Results

| Check | Claude Code | Codex |
|---|---|---|
| `eom mcp` outside the sandbox | yes (phase 1) | not run yet |
| Tools run without an approval prompt | with the permission rules from `eom permissions` (phase 1) | not run yet |
| Quiet checks cost no model turn / one short turn | yes, `eom wait` (phase 1, untested in a real session) | not run yet |
| A standalone task runs every 10 minutes | — | not run yet |
| Successive ticks carry a parked item forward | — | not run yet |
| Workers on their own models, no prompts | not run yet | not run yet |
| A forced permission prompt shows up | not run yet | not run yet |
| Jobs survive the session ending | yes (phase 1 tests, a fake driver) | not run yet |
| A conversation id in `_meta` | not run yet | not run yet |
| A killed monitor comes back | not run yet | — |

What was checked where it could be: phases 1 and 2 ran end to end with a stand-in driver in a cloud workspace (see the phase notes). The Codex CLI and app couldn't be installed there, so every Codex line above waits for a run on a real machine.
