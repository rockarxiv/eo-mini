# Project scripts

A pipeline's script and watch steps run either a script shipped with EO Mini (`run: eom:publish@1`) or one of the project's own scripts (`run: lint`). This page is about the project's own scripts. The design behind them is [plan §10](plan.md#10-scripts).

## Where a script lives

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

## Scripts are rules

`eom/scripts/` is part of `eom/`, so it's guarded like a pipeline:

- **No approval step of its own.** An agent adds or changes a script only when you ask, and shows you the script and its manifest (or the diff) first, writing it on your yes in chat. Your yes covers both the code and what the manifest asks for: a script runs outside the verify sandbox, with the network and the secrets it declares.
- **Items run the committed copy.** When an item is created, EO Mini records in its rules the manifest and program committed on the base branch, with a content hash. A later edit, committed or not, doesn't reach items already running. An item that uses a script that isn't committed on the base branch isn't made: commit the script there first.
- **Items can't change them.** In an item's own branch, the `no-rule-edits` check fails a commit that touches `eom/` unless the item was made with `allow_rule_edits: true`, and even then the change runs only for later items, once it's on the base branch.

## Checking a script

- `eom validate` checks every manifest with its program, and every step that runs a script. The codes are in [pipelines.md](pipelines.md#script-rules).
- `eom script list` shows each script, its results, and whether the copy in your working tree is the one committed on the base branch. `--json` gives the same as data.
- `eom doctor` says the same, and warns about programs in `needs` that aren't on PATH and secrets that aren't set.

## Running a script

Running project scripts comes in slice 5.2 ([slices.md](slices.md)). Until then an item whose pipeline runs one isn't made, and EO Mini says why.
