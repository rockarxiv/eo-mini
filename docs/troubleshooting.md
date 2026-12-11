# Troubleshooting

## Bring back an item's work from its archive

Before EO Mini removes an item's worktree or branch, its cleanup archives the work as one commit under `refs/eom/archive/<KEY>/<n>`. The commit's parent is the worktree's last commit (so everything committed, pushed or not, is in its history), and its tree is the worktree as it was, uncommitted changes included. Files git ignores, like `node_modules/`, aren't kept.

See what an item's archives hold:

```sh
git for-each-ref refs/eom/archive/EOM-12/
git log -1 refs/eom/archive/EOM-12/1          # says whether there were uncommitted changes
git diff refs/eom/archive/EOM-12/1~1 refs/eom/archive/EOM-12/1   # the uncommitted changes
```

Restore it into a new worktree on a new branch:

```sh
git worktree add -b EOM-12-restored ../EOM-12-restored refs/eom/archive/EOM-12/1~1
cd ../EOM-12-restored
git restore --source=refs/eom/archive/EOM-12/1 --staged --worktree -- .
```

The branch now holds every commit the item made, and the uncommitted changes are back as staged changes. Commit them, or unstage them with `git restore --staged .`. If the item has more than one archive, the highest number is the latest.

Archives older than 30 days go when you run `eom gc` (`eom gc --dry-run` lists them first). `eom doctor` says when there are some. Push an archive somewhere, or restore it, if you want to keep it longer.

## A job stopped without a result

EO Mini runs scripts (making a worktree, committing and verifying a worker's change, cleaning up) as jobs: detached processes that write a result file and then move the item on themselves. If a job's process dies without a result, EO Mini notices on its next check: `eom mcp` checks every few seconds, and so does every tool call and `eom decide`. A job that's safe to repeat starts once more; otherwise, or if it dies again, the item takes its step's `failed` route. `eom log <KEY>` shows each start and how it ended, and the job's output is in `<data folder>/projects/<project>/jobs/<job id>.log`.

## The worktree's setup command failed

The item goes to `needs-attention` and the worktree stays. `eom log <KEY>` shows the end of the command's output. Fix the command (`setup_cmd` in `eom/project.yaml`, committed on the base branch for new items) or what it needs, then answer the decision with `retry`: the worktree is reused as it is and the setup runs again.

## The checks failed on the worker's commit

When a worker submits, EO Mini commits the worktree with the worker's message, then runs the step's checks on that commit (`verify:` in the pipeline). If one fails, the item goes back to the implementer with the failing output, and the commit stays in the worktree for it to build on. After the step's `max_attempts` it waits for you at `needs-attention`. `eom log <KEY>` shows each check and the end of the test output; the full output is in `<data folder>/projects/<project>/verify/<KEY>.tests.log`.

The tests run in the item's verify checkout, `<data folder>/projects/<project>/verify/<KEY>`: a separate checkout of the commit, cleaned before each run except for the folders `verify.keep` lists (such as `node_modules`). Its setup (`verify.setup`, or `setup_cmd`) runs when the checkout is new and again whenever a file in `verify.setup_inputs` changes. To run the tests yourself the way EO Mini does, `cd` there and run your test command. In phase 1 it runs in your own environment, without a sandbox.

If the setup fails there and the item didn't change a setup input, the item goes to `needs-attention` instead, because the fix is yours: correct the command in `eom/project.yaml` (committed on the base branch; items keep the settings they started with) or what it needs, then answer `retry`. Deleting the verify checkout folder makes the next run start fresh.

## The item's branch moved back at `done`

At a `done` step, the branch has to end at the last reviewed and verified commit. If a commit sits on top of it (someone committed in the worktree after the review), cleanup archives the worktree first, so that commit is the archive's parent, then moves the branch back. `eom log <KEY>` shows `moved_back` with both commits. Restore the commit from the archive as above if you want it.

## An item ended but its worktree is still there

Its cleanup didn't finish; `eom doctor` lists these and `eom log <KEY>` says why. Look at the archive first (above), then remove the worktree with `git worktree remove --force .eom/worktrees/<KEY>`.

## Claude Code: the eom tools don't show up

- Start a **new** session after installing the plugin; a running session doesn't pick it up. `/plugin` lists what's installed, and `/mcp` shows whether the `eom` server started.
- If the server failed, its log says why. "EO Mini's plugin can't find the eom binary" means the shim found no `eom`: install it and run `eom install`, which records its path for the shim. "This eom speaks contract …" means the plugin and the binary don't match: update the one the message names.
- `eom doctor` in a terminal checks the same things: whether the plugin is installed and switched on, and which contracts it speaks.

## Claude Code: workers keep asking for permission

Each edit, command and EO Mini tool call asks you unless a rule allows it. `eom permissions` lists the rules EO Mini proposes and which are missing from `.claude/settings.local.json`; `eom permissions --write` adds them. Start a new session afterwards. A worker that asks while it runs in the background raises the prompt in the main session, so a missing rule makes the driver wait for you rather than fail.

If `next` answers `wrong_folder`, the session started in a folder inside the repository; start it again in the repository's top folder, where the item worktrees under `.eom/worktrees/` are in reach.

## Claude Code: no line wakes the session

The `eom-wait` monitor starts when the session runs `/eom:eom-drive`. Check it:

1. `eom status` says how many monitors run. "No eom wait monitor is running" means none started: plugin monitors need Claude Code 2.1.105 or later, and the plugin must be installed (`eom doctor`). Run `/eom:eom-drive` again in the session.
2. A monitor "in a session that drives no item" runs in another session than the one that owns the item. Lines still reach it when the owner's session has none; carry on from there with `next`, or restart the owner's session.
3. `wait.log`, in the folder that holds the project's store (`eom status` prints it), records each line and any error.

Without a monitor nothing is lost: `next` tells the session to wait with `eom job wait`, and calling `next` again any time picks the work up.

## `eom self-update` fails

- "can't run gh" or a `gh` error: install the GitHub CLI and run `gh auth login`; the repository is private, so downloads need the person's GitHub access.
- "there's no release build for this machine": build from source as `INSTALL.md` step 2b says, then `eom install`.
- "the checksum … doesn't match": the download is damaged or not the published file. Nothing was changed; try again, and if it keeps failing, don't install it.
- "drops script versions that items in flight use": finish or cancel those items first. `--force` installs anyway; those items stop when their step runs the missing script, and their pipeline's failure route sends them to the person.
- "the new eom is in place but `eom install` failed": run `eom install` yourself and read its message; the store may need `eom migrate`.

After an update, Claude Code sessions keep running the old binary until they restart. Update the plugin too: `claude plugin marketplace update eo-mini`, then `claude plugin update eom@eo-mini`.

## Tests run without a sandbox

In this version, the project's test and setup commands run in the person's normal environment, with their network and files. Only the person's own requests reach the workers, so nothing from outside steers what runs. The OS sandbox for verify comes in phase 2.

