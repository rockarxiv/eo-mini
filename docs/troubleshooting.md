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

"The setup command needs the secret …" means that `setup_secrets` lists a secret this computer doesn't have. Run the `eom secret set` it names in a terminal in the repository, then `retry`. When the setup ran and the registry refused it, the saved token may have expired: `eom secret set` with the same name replaces it.

## The checks failed on the worker's commit

When a worker submits, EO Mini commits the worktree with the worker's message, then runs the step's checks on that commit (`verify:` in the pipeline). If one fails, the item goes back to the implementer with the failing output, and the commit stays in the worktree for it to build on. After the step's `max_attempts` it waits for you at `needs-attention`. `eom log <KEY>` shows each check and the end of the test output; the whole output of each failed run is kept in `<data folder>/projects/<project>/verify/logs/` (the newest 10 for each command, the last 4 MiB of each), without color codes and with what looks like a secret replaced by `[redacted]`. `eom logs <KEY>` lists those files beside the jobs' own logs, and `--last` prints the newest log. Copies kept by 0.5.0 or older hold the output as the tests wrote it; `--last` hides the secrets in those as it prints them, but the files stay as they are, so delete them if they may hold any.

To watch the tests while they run, use `eom logs <KEY> --follow` in the repository. It shows the output of the setup, the tests and the hooks as it comes, and how the run ended, then stops. With no run under way it waits for the next one. Each line shows once it's complete, without color codes, and with what looks like a secret replaced by `[redacted]`; a secret that looks like ordinary text shows as it is, here and in the kept logs. What it reads is `verify/<KEY>.tests.log`, the latest run's output as the tests wrote it, secrets included; the next run writes it anew, and when the item ends EO Mini takes what looks like a secret out of it. Ctrl-C stops watching, never the tests. The output goes to stdout and EO Mini's own lines to stderr, so `eom logs <KEY> --follow > tests.txt` keeps only the output.

The tests run in the item's verify checkout, `<data folder>/projects/<project>/verify/<KEY>`: a separate checkout of the commit, cleaned before each run except for the folders `verify.keep` lists (such as `node_modules`). Its setup (`verify.setup`, or `setup_cmd`) runs when the checkout is new and again whenever a file in `verify.setup_inputs` changes. What the tests build goes to the item's build folder beside it, `verify/<KEY>.build` (`EOM_BUILD_DIR`; `CARGO_TARGET_DIR` for cargo), which the item's later runs reuse and which goes when the item ends; `verify.reuse_build: false` builds in the checkout instead, from cold each run. Build jobs are capped at half the machine's CPUs unless `verify.jobs` says otherwise (`0` for no limit). To run the tests yourself the way EO Mini does, `cd` there and run your test command; EO Mini runs it inside the verify sandbox (below), so your own run has more access than its run does.

If the setup fails there and the item didn't change a setup input, the item goes to `needs-attention` instead, because the fix is yours: correct the command in `eom/project.yaml` (committed on the base branch; items keep the settings they started with) or what it needs, then answer `retry`. Deleting the verify checkout folder makes the next run start fresh, with an empty build folder.

## A check found a secret

The `secret-scan` check looks at the lines an item adds. When it finds something that looks like a key, token or password, the item goes back to the worker with where it is (file and line) but not the value. A real secret should come out; the worker removes it from the files and submits again. The commit that held it stays in the worktree, but before the push `sync` rebuilds the item's unpushed commits as one commit from the current files, so the secret never reaches GitHub (the same goes for a large file that was taken out again). If it's a test fixture or an example, the worker leaves the commit alone and asks you. Answer `allow_finding` (`eom decide <ID> allow_finding`), and EO Mini checks the same commit again itself, with that finding allowed for this item only. To allow it for later items too, add `--for-future-items` (a separate yes); that writes its fingerprint to `eom/allowed-findings.yaml`, which counts once you commit it on the base branch.

A finding named `own:…` comes from a pattern you added (`secret_patterns`), in the repository's `eom/` or on this computer; `project_read` shows both. If one keeps finding things that aren't secrets, make its pattern more exact: in `eom/`, or with `eom repo update <name> --secret-pattern NAME=REGEX`. "The secret scan can't run" means that a pattern can't be used: no commit passes its checks and nothing is pushed until it's fixed. `eom doctor` names it.

`staged-files` refuses new or changed files over `verify.size_limit_mb` (5 MB unless set; lockfiles are exempt). Large data belongs outside the repository or in Git LFS; raise the limit in `eom/project.yaml` if this project really needs bigger files.

## Secrets for scripts and setup

`eom secret set NAME` reads a value from the terminal (or standard input) and keeps it in the macOS keychain, the Secret Service on Linux, or, when neither is there, a file only you can read in the project's data folder (`EOM_SECRET_STORE=file` chooses the file). EO Mini's store keeps only the name. `eom secret list` shows the names and where each is kept, and `eom secret remove NAME` deletes one. A script gets only the secrets its manifest declares, the setup command only those in `setup_secrets`, and every job's output is redacted of those values and of anything shaped like a token.

## The item's branch moved back at `done`

At a `done` step, the branch has to end at the last reviewed and verified commit. If a commit sits on top of it (someone committed in the worktree after the review), cleanup archives the worktree first, so that commit is the archive's parent, then moves the branch back. `eom log <KEY>` shows `moved_back` with both commits. Restore the commit from the archive as above if you want it.

## An item ended but its worktree is still there

Its cleanup didn't finish; `eom doctor` lists these and `eom log <KEY>` says why. Look at the archive first (above), then remove the worktree with `git worktree remove --force <path>`, the path doctor names.

## Claude Code: the eom tools don't show up

- Start a **new** session after installing the plugin; a running session doesn't pick it up. `/plugin` lists what's installed, and `/mcp` shows whether the `eom` server started.
- If the server failed, its log says why. "EO Mini's plugin can't find the eom binary" means the shim found no `eom`: install it and run `eom install`, which records its path for the shim. "This eom speaks contract …" means the plugin and the binary don't match: update the one the message names.
- `eom doctor` in a terminal checks the same things: whether the plugin is installed and switched on, and which contracts it speaks.

## Claude Code: workers keep asking for permission

Each edit, command and EO Mini tool call asks you unless a rule allows it. `eom permissions` lists the rules EO Mini proposes, the project's worktree folder among them as an extra folder, and which are missing from `.claude/settings.local.json`; `eom permissions --write` adds them (`--write --user` puts them in your own settings, for every session). Start a new session afterwards. A worker that asks while it runs in the background raises the prompt in the main session, so a missing rule makes the driver wait for you rather than fail.

Item worktrees are in the project's worktree folder, outside the repository, so a session may start in any folder once the host allows that folder (`eom doctor` checks it for Claude Code and Codex). If `next` answers `wrong_folder`, the session started in a folder inside the repository while items made by an EO Mini before slice 6.4 still have their worktrees under `.eom/worktrees/`; start it again in the repository's top folder until those items end.

## Claude Code: no line wakes the session

The `eom-wait` monitor starts when the session runs `/eom:eom-drive`. Check it:

1. `eom status` says how many monitors run. "No eom wait monitor is running" means none started: plugin monitors need Claude Code 2.1.105 or later, and the plugin must be installed (`eom doctor`). Run `/eom:eom-drive` again in the session. Claude Code never starts plugin monitors in a Remote Control session or one started with `-p`; there `next` asks the session to start `eom wait` with the Monitor tool, and the session tells you if it can't. A permission prompt for that command may show; allow it. A monitor started that way stops itself every 29 minutes, because Claude Code ends a Monitor tool watch after 30 at most; its last line asks the session to start it again, so a monitor that comes and goes every half hour is expected. One that stays gone means the session didn't start it again: call `next` in the session and it asks once more.
2. A monitor "in a session that drives no item" runs in another session than the one that owns the item. Lines still reach it when the owner's session has none; carry on from there with `next`, or restart the owner's session.
3. `wait.log`, in the folder that holds the project's store (`eom status` prints it), records each line and any error.

Without a monitor nothing is lost: while the session is open its EO Mini server still starts PR checks and jobs every 5 seconds, `next` tells the session to wait with `eom job wait`, and calling `next` again any time picks the work up. What's missing is the wake-up: a new PR comment is noticed only when you next write to the session. `eom timer install` sends a desktop notification instead.

## `eom self-update` fails

A local build reports `0.0.0-dev` and offers the latest release even if you built from the same commit. To stay on a local build, rebuild from source using step 2b of `INSTALL.md`.

- "can't run gh" or a `gh` error: install the GitHub CLI and run `gh auth login`; the repository is private, so downloads need the person's GitHub access.
- "there's no release build for this machine": build from source as `INSTALL.md` step 2b says, then `eom install`.
- "the checksum … doesn't match": the download is damaged or not the published file. Nothing was changed; try again, and if it keeps failing, don't install it.
- "drops script versions that items in flight use": finish or cancel those items first. `--force` installs anyway; those items stop when their step runs the missing script, and their pipeline's failure route sends them to the person.
- "the new eom is in place but `eom install` failed": run `eom install` yourself and read its message; the store may need `eom migrate`.

After an update, Claude Code sessions keep running the old binary until they restart. Update the plugin too: `claude plugin marketplace update eo-mini`, then `claude plugin update eom@eo-mini`.

## The sandbox blocked the tests

Setup and tests run inside an OS sandbox (`bwrap` on Linux, `sandbox-exec` on macOS). In it they can write only to the verify checkout, the item's build folder, a temporary folder and EO Mini's own build caches for the project (`<data folder>/projects/<project>/caches`). Your home folder and EO Mini's data folder are hidden, the repository's `.git` folder is read-only, and the environment is cut down to an allowlist (`PATH`, locale, toolchain variables) plus the names in `verify.env`. Setup has the network; the tests don't, unless `verify.network: true`.

When a test fails because of that (it couldn't resolve a host, or couldn't write somewhere), the item goes to `needs-attention` as `failed`, with a note saying which setting would help, instead of back to the worker. Fix `eom/project.yaml` on the base branch and answer `retry`:

- the tests need the network: `verify.network: true`;
- a build tool writes to a cache EO Mini doesn't set up: add it to `verify.caches`;
- the tests need a folder in your home folder: add it to `verify.read` (read-only);
- the tests need an environment variable: add its name to `verify.env`.

`eom doctor` checks that the sandbox starts. If it can't (no `bwrap` on Linux, or user namespaces turned off), every verify fails until it's fixed. `verify.sandbox: false` turns it off and runs setup and tests in your normal environment; `eom validate` warns about that.

## Codex: git can't reach the SSH agent

A commit fails to sign, or a push over SSH fails, from Codex, while the same works in your shell (and from Claude Code). Codex starts EO Mini's MCP server with only a few environment variables, and `SSH_AUTH_SOCK` isn't one of them unless Codex's config asks for it. The Codex plugin and the entry `eom install --agent codex` writes both ask for it (`env_vars`); an older copy of the plugin, or an entry written by hand, doesn't. `eom doctor` says so, and says whether the last Codex session's server could reach an agent in a repository that pushes over SSH or signs with an SSH key.

Update the plugin (`codex plugin marketplace upgrade eo-mini`, then `codex plugin add eom@eo-mini`), or run `eom install --agent codex` again in a repository set up on its own, then start a new Codex chat and answer the item's decision with `retry`. To fix it by hand, add `env_vars = ["SSH_AUTH_SOCK"]` to the `eom` server's entry in Codex's config.

When the variable is missing, EO Mini looks for the agent itself before it runs git: what `systemctl --user show-environment` (or `launchctl getenv SSH_AUTH_SOCK` on macOS) says, then `ssh-agent.socket`, `openssh_agent`, `gcr/ssh`, `keyring/ssh` and `gnupg/S.gpg-agent.ssh` in `$XDG_RUNTIME_DIR` (or `/run/user/<uid>`), `S.gpg-agent.ssh` in `$GNUPGHOME` and `~/.gnupg`, and 1Password's agent socket. It takes the first one something answers on, sets it on its own git commands only, and never makes one up. An agent anywhere else needs Codex to pass the variable on, or Codex started from a shell that has it. Windows needs none of this: OpenSSH's agent there is a named pipe.

## Publishing to GitHub or GitLab fails

`publish` runs `gh` on GitHub and `glab` on GitLab, signed in as you (`gh auth status`, `glab auth status`; for a company's own GitLab, `glab auth login --hostname gitlab.example.com`). EO Mini reads the forge from `origin`'s URL: `github.com`, `gitlab.com` and any host with `gitlab` in its name are recognised. When `origin`'s URL doesn't say (a mirror, a host alias in your SSH config, or a company GitLab on another name), set `forge` in `eom/project.yaml` on the base branch, as in `forge: {kind: gitlab, host: git.example.com, repo: group/app}` (each part left out comes from `origin`), or `github_repo: owner/name` for GitHub, commit it, and retry: an item keeps the settings it started with, so `retry` at `needs-attention` reads the item's own copy, and an item started before the change needs `rework` or a new item. `eom doctor` says which forge the project's pull requests go to, and whether `glab` is installed for a GitLab one. A push refused by the remote (a protected branch, or no write access) fails the step with git's own words. EO Mini never force-pushes: when someone pushed to the item's branch, `publish` answers `remote_changed` and `sync` merges their commits first.

## A pull request opened without its label

`eom log <KEY>` says why, on the `pr_opened` line under `labels_left_off`. EO Mini only uses labels the repository already has: create the label there, or fix its name in `pr_labels` (on GitLab, upper and lower case count). If the forge refused it, the account `gh` or `glab` is signed in as may not set labels in that repository, or its token may not. Put the label on that pull request yourself; EO Mini doesn't relabel one that is open. Items filed after a change to `pr_labels` use it.

## A pull request opened with nobody assigned, or the wrong person

Without `pr_assignees`, EO Mini assigns a new pull request to the account `gh` or `glab` is signed in as (`gh auth status`, `glab auth status`). Name other people there, or set it to `[]` for nobody; items filed after the change use it. `eom log <KEY>` says who was left off and why, on the `pr_opened` line under `assignees_left_off`: somebody without access to the repository, an account that may not assign people there, or more people than the forge takes (one on GitLab Free). Assign that pull request yourself; EO Mini doesn't change one that is open.

## A pull request opened without a link to the other repository's

`eom log <KEY>` says why, on the `pr_opened` line under `linked_prs_left_off`. The usual reasons: the other item had no pull request yet, its pull request was closed, fewer people can read its repository than this one, so naming it here would give its name away, or its address matches one of your `secret_patterns`. EO Mini doesn't change the description of an open pull request; add the link yourself if you want it there.

## `publish` found a secret or a large file

`publish` scans every commit it would push that isn't already on GitHub. A `publish_blocked` entry names the file and line (never the value). Choose `rework` to have the worker remove it, or `allow_finding` if it isn't a real secret; nothing was pushed. Once the worker has removed it, the next `sync` rebuilds the unpushed commits as one, so the commit that held it isn't pushed. That doesn't happen if the commit was already pushed: then the secret is on GitHub, so revoke it.

## The item sits on its PR watch

An item on a `watch` step waits for GitHub. `eom log <KEY>` shows each check; the next one runs when it's due, on the next tick (`eom wait`, a session's `next`, or the poller from slice 6). Comments from people who can't push to the repository are recorded as news (`eom log <KEY>`, `pr_news`) and never turn into work; add them as collaborators on GitHub if their comments should. When three checks in a row fail (usually `gh` signed out or missing access to the repository, or a fine-grained token without read access to commit statuses), the item goes to the person with the last error; fix `gh auth status` and choose `retry`. When a failed GitHub Actions job brings the item back with only a link and no log, the log has expired or `gh`'s token can't read it (a fine-grained one needs read access to Actions); `eom logs <KEY>` has GitHub's answer. While `eom log <KEY>` shows CI as pending, reviewers aren't asked yet: every check run and commit status on the PR's head commit has to finish first. After `give_up_after` with nothing happening on the PR, the item goes to the person with `timed_out`. If the PR was closed, the person can `reopen` it or ask for a `new_pr` on a fresh branch; if it was merged while they decided, `finish` ends the item.

A person or a bot can also be named in the repository's `act_on_comments_from` setting, without giving them access: their comments then turn into work like a collaborator's, for items filed after that. `docs/pipelines.md` says how the names are written. Naming them also lets their earlier messages through in a review thread somebody else answers in, where a brief otherwise says `left out here`.

## A reply wasn't posted

`reply-pr` posts only replies the person approved, after the push when the plan also changed code. `eom log <KEY>` shows each one and where it went. A reply that looks like it holds a secret is never posted: the item waits at `approve-reply` with the finding (never the value), and the person can send their own text with `edited` (`eom decide <id> edited --answer "…"`), say the finding isn't a secret with `allow_finding`, or drop the reply with `rejected`. A retry never posts a reply twice: each carries EO Mini's marker, and `reply-pr` looks for it on the PR first.

## A broken check keeps sending the item back

If a check that fails isn't the item's fault (it's broken until another change is merged), tell the agent to ignore it on this item: "ignore `lint` on EOM-12". The item goes back to watching its pull request, and every other check still counts.

## No notification came while no session was open

The global OS timer runs `eom poll --all --once --notify` every 10 minutes. It can run queued jobs and scripts in every enabled project, including newly registered projects.

1. Check `eom timer status` for coverage. Install once with `eom timer install` from a shell where `git push` and `gh` work. Reinstall after moving the binary, changing your PATH or upgrading from per-project timers. Use `eom timer enable --project NAME` if the project is excluded.
2. On Linux look for `eom-poll.timer` in `systemctl --user list-timers`. Without systemd, cron can run `eom poll --all --once --notify` but may lack desktop access. On macOS run `launchctl print gui/$(id -u)/com.eo-mini.poll`. On Windows check the EO Mini Poll task for your user SID in Task Scheduler. Stay signed in and check that local policy allows Task Scheduler, Windows Script Host and Windows PowerShell.
3. Run `eom poll --all --json` to see errors by project. A missing checkout or empty project does not prevent polling others. Each project's `poll.log` beside its store records successful rounds and notification failures. If Linux lacks `notify-send`, install libnotify. You can also set `EOM_NOTIFY_CMD` before reinstalling.
4. Each ticket goes only to its owner's live monitor. The timer sends desktop notifications for other tickets, even with another monitor open. Unanswered notices repeat after 30 minutes, then an hour, then every 4 hours. An item that ended is announced once ("EOM-12 is done: PR #93 merged."), also when the computer slept in between, unless its own session was told; if the notifier fails, the next round tries that one again.
5. Pushes from the timer use `gh`'s sign-in. `eom doctor` tries one, as a dry run, with the recorded `PATH` and the variables the OS gives every program, and without any only your shell sets, like `GIT_SSH_COMMAND`. When `eom doctor` says the dry-run push fails from the timer's environment, check `gh auth status`, then run `eom timer install` again from a shell where `git push` works.
