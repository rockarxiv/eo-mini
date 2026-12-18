## Project scripts

A pipeline's script and watch steps run either a script shipped with EO Mini (`run: eom:publish@3`) or one of the project's own scripts (`run: lint`). This part is about the project's own scripts.

### Where a script lives

A project script is two files in `eom/scripts/`:

- `eom/scripts/<name>.yaml`, its **manifest**: what it answers and what it needs.
- the **program** the manifest names, `eom/scripts/<name>` unless the manifest says otherwise. It's any executable text file that starts with a `#!` line, like `#!/bin/sh` or `#!/usr/bin/env python3`.

`<name>` is lower-case letters, digits, `-` and `_`, at most 64 characters. A step runs it as `run: <name>`.

```yaml
# eom/scripts/lint.yaml
summary: Runs the linter on the item's worktree.
use: step                # step (the default) or watch
program: lint            # the file beside this manifest; defaults to the script's name
results: [clean, dirty]  # what it answers; `failed` is always possible
outside_text_results: [] # results that carry other people's text
safe_to_repeat: false    # whether EO Mini may run it again after a crash
time_limit: 10m          # default 10m, at most 6h
needs: [npx]             # programs it expects on PATH; `eom doctor` checks them
secrets: [NPM_TOKEN]     # names from `eom secret set` it gets on stdin
```

A watch script (`use: watch`) may also answer `waiting`, which EO Mini never routes: it means nothing new yet. Results the script lists in `outside_text_results` carry text from people outside the project, like a ticket comment, so a pipeline must send them to a planner step first, as it does for the PR watch's comment results.

### Scripts are rules

`eom/scripts/` is part of `eom/`, so it's guarded like a pipeline:

- **No approval step of its own.** An agent adds or changes a script only when you ask, and shows you the script and its manifest (or the diff) first, writing it on your yes in chat. Your yes covers both the code and what the manifest asks for: a script runs outside the verify sandbox, with the network and the secrets it declares.
- **Items run the committed copy.** When an item is created, EO Mini records in its rules the manifest and program committed on the base branch, with a content hash. A later edit, committed or not, doesn't reach items already running. An item that uses a script that isn't committed on the base branch isn't made: commit the script there first.
- **Items can't change them.** In an item's own branch, the `no-rule-edits` check fails a commit that touches `eom/` unless the item was made with `allow_rule_edits: true`, and even then the change runs only for later items, once it's on the base branch.

### Checking a script

- `eom validate` checks every manifest with its program, and every step that runs a script. The codes are under "Script rules" (`eom reference`).
- `eom script list` shows each script, its results, and whether the copy in your working tree is the one committed on the base branch. `--json` gives the same as data.
- `eom doctor` says the same, and warns about programs in `needs` that aren't on PATH and secrets that aren't set.

### Running a script

A step that runs a project script queues it as a **job**, like a shipped script. The job:

- writes the item's kept copy of the program to EO Mini's data folder (by its hash) and runs that, never the working tree's;
- runs it in the item's worktree, or in the repository's main checkout before the item has one;
- runs it outside the verify sandbox, with the network, your environment and the secrets its manifest declares;
- stops it once it runs past `time_limit`; and runs it again after a crash of EO Mini itself only when `safe_to_repeat` is true. When a run fails, the driver may also choose to retry it only when `safe_to_repeat` is true (see "Failed jobs the driver judges").

On Windows the program runs through Git for Windows' `sh`, which reads its `#!` line.

#### What it reads

One JSON object on stdin:

```json
{
  "script": "lint",
  "step": "lint",
  "item": { "key": "APP-7", "title": "Add a dark theme", "body": "…" },
  "repo": "/home/you/app",
  "worktree": "/home/you/.local/share/eom/worktrees/p_1a2b3c/app/APP-7",
  "branch": "eom/APP-7",
  "base_branch": "main",
  "base_commit": "4f1c…",
  "last_verified_commit": "9a2e…",
  "pushed_commit": null,
  "github_repo": "you/app",
  "forge": { "kind": "github", "host": "github.com", "repo": "you/app" },
  "pr": { "number": 12, "url": "https://github.com/you/app/pull/12", "state": "draft" },
  "state": null,
  "secrets": { "NPM_TOKEN": "…" }
}
```

`worktree`, `branch`, the commits and `pr` are null until the item has them. `forge` says where the repository's pull requests go: `kind` is `github` or `gitlab`, `host` is the forge's host (a company's own GitLab or GitHub Enterprise too) and `repo` is the path there (`group/sub/name` on GitLab); it's null when neither `origin` nor `eom/project.yaml` says. `github_repo` is the same path, kept for scripts written before GitLab, and is null on GitLab. `base_branch` is where the item's work goes: the branch of the item it's stacked on while that one hasn't merged, else the item's own base branch, else the repository's, whichever of these the remote has first. `state` is null except for a watch script that answered a `state` before. `secrets` holds only the declared secrets that are set. The item's title and body are text people wrote: pass them to other programs as arguments or files, never by building a shell command from them.

#### What it answers

One JSON object on stdout, and nothing else there (write logs to stderr; both go to the job's run log, which `eom logs <item>` lists), then exit with status 0:

```json
{ "result": "dirty", "comment": "3 files need formatting", "entry": { "files": ["a.rs"] }, "state": {} }
```

- `result` is one of the manifest's `results`, or `failed`. A watch script may answer `waiting`, which means nothing new yet; EO Mini checks again after the step's `every`.
- `comment` and `entry` go to the next step: an agent step's brief shows them. A result in `outside_text_results` is shown to the agent as text from outside, to treat as data.
- `state` is for a watch script: EO Mini keeps it and hands it back as `state` next time. A watch's `give_up_after` counts from the step's start, or from `state.last_activity` (milliseconds since 1970) when the script sets it.

Anything else is `failed`, with the reason: a result the manifest doesn't declare, no JSON on stdout (the last 64 KiB of stderr is kept, and its end shown), more than 1 MiB on stdout, an exit status other than 0 or a signal, even after a valid answer, or running past the time limit. A script that runs past its limit is stopped together with every process it started (on Unix its whole process tree; on Windows the job's job object) before the item moves on, so nothing it left running races the item's cleanup. The secrets' values are removed from everything the script answers before EO Mini stores it. A watch script that fails three times in a row sends the item on with `failed`.

#### Trying it

`eom script test <name>` runs the working tree's copy once, as a job would, on a sample input for no item (with `state` null and the declared secrets that are set). `--input FILE` uses your own JSON instead. It exits 1 when the script doesn't answer a declared result, and says how the script ended when its answer doesn't count (its exit status, the signal that stopped it, or its time limit); `--json` gives `exit_status`, `signal` and `cause` too. `eom log <item>` shows the first 12 characters of the hash of the copy each job ran.
