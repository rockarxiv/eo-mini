---
name: eom-setup
description: Set up EO Mini's scheduled tick for this repository in the Codex app, so pull request reviews and finished checks are picked up every 10 minutes with no chat open. Use only when the person asks for it.
---

# Setting up EO Mini's scheduled tick

EO Mini can't wake a Codex chat. Instead, a scheduled task in the Codex app checks this repository every 10 minutes: it calls EO Mini's `poll` tool, and only when there's work does it drive the items, as the "watcher". It carries on items whose chat has ended and items a chat parked for it, without taking them over, and it never asks the person anything: a question goes at the end of its reply, in the app's Scheduled inbox, once.

## Before you create it

1. Check that EO Mini is set up here: call `project_status`. If it says EO Mini isn't set up, stop and tell the person to run `eom init` and `eom install --agent codex` first.
2. Tell the person what the task does and what it costs, and ask for their go-ahead. Say it in your own words, with these facts:
   - It runs every 10 minutes while the Codex app is open and the computer is awake, in this local project (not a new worktree).
   - Each run is a short chat on a cheap model, even when there's nothing to do; when there is work, its workers run on their own models as usual.
   - It never asks questions. A decision EO Mini needs shows up once, at the end of a run's reply, with the `eom decide` command to answer it.
   - They can pause or delete it in the app's Scheduled view at any time.
3. Create it only on their yes.

## Creating it

Create one scheduled task with these settings, or as close as the app allows:

- **Where:** this local project, not a new worktree.
- **When:** every 10 minutes. If the app won't run a standalone task that often, tell the person what it offers and let them choose.
- **Kind:** a standalone task that starts a new chat each run.
- **Model:** the cheapest the person is happy with, at low reasoning effort.
- **Name:** `EO Mini tick`.
- **Prompt**, word for word:

  > Call eom.poll. If it reports no work, stop. Otherwise call eom.next with driver watcher and spawn the agent orders it gives, and wait for every worker you spawned before ending. Never ask questions here. If a decision is pending, end your reply with it and its `eom decide` command.

If you can't create scheduled tasks from this chat, give the person the settings and the prompt above to create it themselves in the app.

## Afterwards

Tell the person it's set up, how often it runs, and that `eom doctor` in the repository shows when the last tick ran. Mention that the OS timer (`eom timer install`) can also send desktop notifications when the app is closed.
