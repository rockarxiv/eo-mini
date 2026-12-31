---
name: eom-setup
description: Set up EO Mini beyond one repository: which model each worker runs on and how hard it thinks, a project with several repositories, letting Codex edit the project's worktree folder, and the scheduled tick that picks up pull request reviews and finished checks every 10 minutes with no chat open. Use only when the person asks for one of these.
---

# Setting up EO Mini

## Which model each worker runs on, and how hard it thinks

EO Mini's agent files name no model, so each worker runs on this chat's own model unless the person chose one for its role. Ask the person, one role at a time (implementer, reviewer, planner), which model it should run on, with "the same as my session" first, then the models Codex offers. Record a choice with `agent_model_set` (the role, the model as Codex spells it, `host` codex, and their words as `quote`); leave the roles that stay on the session's model unset. `agent_models` lists the choices. From a terminal, `eom models set <role> <model> --host codex` does the same. The choices are kept for this user in EO Mini's registry, never in the repository.

They name no effort either, so each worker thinks as hard as this chat does, or, where a model was chosen for its role, at that model's own default. Say so once, and offer to set it per role: a reviewer at `high`, say, or a planner at `low`. Record a choice with `agent_effort_set` (the role, the effort, `host` codex, and their words as `quote`), or `eom effort set <role> <effort> --host codex` from a terminal. It works with or without a model for the role. Codex refuses an effort the worker's model doesn't have; the worker then runs without it, and the chat that spawned it says so.

## A project with several repositories

A project can hold several repositories, each with a description that says what lives in it; agents pick the repository for each item from those descriptions (the `eom-projects` skill).

1. Ask the person for the project's name and a one-line description, and for each repository its folder (its main checkout) and a description, in their words. Never invent a description.
2. Show them what you'll set up, and do it only on their yes: `project_create` with their words as `quote`, then `repo_add` for each repository. From a terminal they can do the same with `eom project create` and `eom repo add`.
3. A repository needs no `eom/` folder: without one, its items run the shipped pipelines on the settings `repo_add` and `repo_update` keep (test and setup commands, base branch, default pipeline).
4. Call `project_read` and tell the person anything it lists as a problem.

## Letting the host edit the worktree folder

Item worktrees are in the project's worktree folder (`project_read` gives it), outside the repositories, so the session can start in any folder. The agent host has to allow that folder, or workers can't edit there:

- **Codex:** `eom install --agent codex --allow-worktree-folder` adds the folder to `sandbox_workspace_write.writable_roots` in the person's own Codex config. With EO Mini's Codex plugin, the command is `eom install --agent codex --user --allow-worktree-folder`, run in a repository of the project.
- **Claude Code:** `eom permissions` shows the rules, the folder among them as an extra folder (`permissions.additionalDirectories`). `eom permissions --write` adds them to `.claude/settings.local.json` in the folder the session starts in; `eom permissions --write --user` adds them to the person's own settings, which every session reads.

Tell the person what the change lets workers do, and run it only on their yes. `eom doctor` then says whether each host it finds may edit the folder.

## The scheduled tick

EO Mini can't wake a Codex chat. Instead, a scheduled task in the Codex app checks this repository every 10 minutes: it calls EO Mini's `poll` tool, and only when there's work does it drive the items, as the "watcher". It carries on items whose chat has ended and items a chat parked for it, without taking them over, and it never asks the person anything: a question goes at the end of its reply, in the app's Scheduled inbox. EO Mini can't see whether that reply reached the person, so while the question is unanswered a later run offers it again: an hour later, then less and less often, at most once a day.

### Before you create it

1. Check that EO Mini is set up here: call `project_status`. If it says EO Mini isn't set up, stop and tell the person to run `eom init` first, and to set Codex up if it isn't: EO Mini's Codex plugin with `eom install --agent codex --user` once, or `eom install --agent codex` in this repository.
2. Tell the person what the task does and what it costs, and ask for their go-ahead. Say it in your own words, with these facts:
   - It runs every 10 minutes while the Codex app is open and the computer is awake, in this local project (not a new worktree).
   - Each run is a short chat on a cheap model, even when there's nothing to do; when there is work, a worker runs on the model and the effort chosen for its role (above), and on this task's own cheap model and low effort where none was chosen. If any role has none, offer to choose them before you create the task.
   - It never asks questions. A decision EO Mini needs shows up at the end of a run's reply, with the `eom decide` command to answer it. If it's still unanswered, a later run shows it again (an hour later, then less often, at most once a day).
   - They can pause or delete it in the app's Scheduled view at any time.
3. Create it only on their yes.

### Creating it

Create one scheduled task with these settings, or as close as the app allows:

- **Where:** this local project, not a new worktree.
- **When:** every 10 minutes. If the app won't run a standalone task that often, tell the person what it offers and let them choose.
- **Kind:** a standalone task that starts a new chat each run.
- **Model:** the cheapest the person is happy with, at low reasoning effort.
- **Name:** `EO Mini tick`.
- **Prompt**, word for word:

  > Call eom.poll. If its state is idle or busy, stop. If it is degraded, end your reply with what its rule says to tell the person. If it has work, call eom.next with driver watcher and spawn the agent orders it gives, and wait for every worker you spawned before ending. Never ask questions here. If a decision is pending, end your reply with it and its `eom decide` command.

If you can't create scheduled tasks from this chat, give the person the settings and the prompt above to create it themselves in the app.

### Afterwards

Tell the person it's set up, how often it runs, and that `eom doctor` in the repository shows when the last tick ran. Mention that the OS timer (`eom timer install`) can also send desktop notifications when the app is closed.
