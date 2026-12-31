---
name: eom-update
description: Update EO Mini, then bring the eom/ folder of each repository the person drives with it up to date with the new pipelines and actions, keeping their own changes. Use when the person asks to update or upgrade EO Mini ("update eom", "get the latest EO Mini").
---

# Updating EO Mini

An update has two parts: EO Mini itself, then the `eom/` folder of each repository that has one. A new EO Mini can ship changed pipelines and actions (a new script version, a new step, a removed one), but it never changes a repository's `eom/` by itself, because the person may have changed those files. Merging the new version into them is your job, file by file, keeping what the person changed.

## 1. Update EO Mini itself

- A release build: run `eom self-update`. With no newer release, it says so and changes nothing.
- A build from source: in the EO Mini checkout, `git pull`, build it again as INSTALL.md says, then run `eom install` with the new binary.
- Then update the plugin: `claude plugin marketplace update eo-mini` and `claude plugin update eom@eo-mini`. For Codex with EO Mini's plugin: `codex plugin marketplace upgrade eo-mini`, `codex plugin add eom@eo-mini` and `eom install --agent codex --user`; in each repository set up for Codex on its own, run `eom install --agent codex` again. Where eom/ gives worker roles skills or MCP servers (`agents`), run `eom install --agent claude` again in the folder Claude Code sessions start in, since those agents copy the plugin's.
- Then the tray, `eom-tray`, which the person wants running and starting at login. `eom self-update` updates the one beside `eom` and starts it again; read what it says about it.
  - If the eom you updated from was 0.4.2 or older, run `eom self-update` once more: the old one left the tray as it was, and the new one brings it along. A tray older than 0.4.2 has to be quit from its menu first (or with `pkill -x eom-tray`, on Windows `taskkill /IM eom-tray.exe /F`), and started after.
  - If there's no tray beside `eom`, install it as the release's INSTALL.md, step 3c, says: take it from the release archive, put it in `~/.local/bin`, add the start-at-login entry (an XDG autostart file on Linux, the `com.eo-mini.tray` launchd agent on macOS, the `EO Mini tray` value under the `Run` key on Windows) and start it.
  - Build it from source only for a source build of eom, or where the release's tray doesn't run (`eom self-update` says so and leaves the old one). It has to be the same version as `eom`, since an older tray can misread a newer store: in an EO Mini checkout at the tag the new `eom --version` names (or the one you just pulled), `cargo build --release --locked -p eom-tray`, then the block for this OS in step 3c. Where Rust or a library is missing, ask the person as step 3c says rather than installing it.
- Tell the person to restart their Claude Code sessions and start new Codex chats, which keep running the old version until then.

Items already running keep the copy of the rules they started with, so nothing here changes them.

Then run `eom models`. Since December 2026 EO Mini's agents name no model, so a worker runs on the session's own model unless the person chose one for its role. If nothing is chosen yet, ask the person, one role at a time (implementer, reviewer, planner), which model it should run on, with "the same as my session" first, and record each other choice with `eom models set <role> <model>` (or the `agent_model_set` tool, with their words as `quote`).

The agents name no effort either: a worker thinks as hard as the session does unless the person chose an effort for its role with `eom effort set <role> <effort>` (or `agent_effort_set`). Up to 0.5.0 the Codex agents fixed `medium`. When you update a Codex setup from there, tell the person that its workers now follow their chat's effort, and that `eom effort set <role> medium --host codex` for each role keeps it as it was. The old agent files hold until `eom install --agent codex` (above) replaces them.

## 2. Find the repositories

Run `eom project list --json`, then `eom project show <project> --json` for each project (or the `project_list` and `project_read` tools). Each repository has a path. Only a repository with an `eom/` folder at that path needs the next step. One without `eom/` runs the shipped pipelines, so it already has the new ones.

## 3. Bring each `eom/` up to date

`eom template list` lists the files EO Mini ships, by their path under `eom/`, and `eom template show <file>` prints one as `eom init` would write it today (`eom template show pipelines/delivery.yaml --ask-before-push` for a repository that asks before each push, which has an `approve-push` step). For each shipped file that the repository also has:

1. Compare the repository's file with the shipped one. Where they're the same, there's nothing to do.
2. Where they differ, work out which differences are EO Mini's new version (a step's `run:` moving to a new script version like `eom:publish@3`, a new step and its routes, a removed step, new results) and which are the person's own (a step they added, a question they reworded, `max_cycles`, a `verify:` list, `every:`). Git history can help: `git log -p -- eom/pipelines/delivery.yaml` in the repository shows what the person changed after `eom init` wrote the file.
3. Write a merged file that takes EO Mini's changes and keeps the person's. Where the two touch the same lines and you can't tell what the person would want, ask them rather than guess.
4. Run `eom validate` in the repository. Fix what it reports before going on.

A pipeline or action the person wrote themselves, with no shipped file of the same name, stays as it is. `eom validate` still tells you if it uses a script version this EO Mini no longer has.

`eom/pipelines/minimal.yaml` was shipped by EO Mini until December 2026, when it was removed: its work stayed on a local branch and never reached a pull request. If a repository still has it, tell the person, and offer to delete it and set `default_pipeline: delivery` in `eom/project.yaml` if it still names `minimal`. Keep it if they want it. It still runs as their own pipeline.

## 4. Show the person, then write

For each repository, show the person what you'd change: the file, and the merged result or the diff against what's there now. Write it only on their yes. Never write over a file you haven't merged.

Items take their rules from `eom/` on the repository's base branch. Where `eom/` is committed, the change reaches new items only once it's committed there, so ask the person whether to commit it or leave that to them. Where `eom/` is kept out of git (in `.git/info/exclude` or `.gitignore`), items take it from the working tree and there's nothing to commit.

Finish with `eom doctor`, and tell the person in a line or two what changed in each repository, whether the tray is running again at the new version, and anything you left for them.
