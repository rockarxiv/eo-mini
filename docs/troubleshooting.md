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

EO Mini runs scripts (making a worktree, cleaning one up) as jobs: detached processes that write a result file and then move the item on themselves. If a job's process dies without a result, EO Mini notices on its next check: `eom mcp` checks every few seconds, and so does every tool call and `eom decide`. A job that's safe to repeat starts once more; otherwise, or if it dies again, the item takes its step's `failed` route. `eom log <KEY>` shows each start and how it ended, and the job's output is in `<data folder>/projects/<project>/jobs/<job id>.log`.

## The worktree's setup command failed

The item goes to `needs-attention` and the worktree stays. `eom log <KEY>` shows the end of the command's output. Fix the command (`setup_cmd` in `eom/project.yaml`, committed on the base branch for new items) or what it needs, then answer the decision with `retry`: the worktree is reused as it is and the setup runs again.

## An item ended but its worktree is still there

Its cleanup didn't finish; `eom doctor` lists these and `eom log <KEY>` says why. Look at the archive first (above), then remove the worktree with `git worktree remove --force .eom/worktrees/<KEY>`.
