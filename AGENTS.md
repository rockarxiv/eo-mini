# Working on EO Mini

EO Mini (`eom`) is a single Rust binary. The design is in `docs/plan.md`, the build order in `docs/slices.md`. Phase 1 (slices 1 to 7) phase 2 (pull requests, slices 2.1 to 2.6) and phase 3 (Codex, slices 3.1 to 3.3) are built; real Codex runs are still to do (`docs/watches.md`).

## Commands

```sh
cargo build
cargo test --locked            # unit tests and tests/*.rs
cargo fmt --check
cargo clippy --all-targets -- -D warnings
cargo run -- validate --builtin   # the shipped pipelines and actions must stay clean
```

CI (`.github/workflows/ci.yml`) runs all of these on Linux, macOS and Windows on every push, then builds `eom` for x86_64 Linux (musl), arm64 macOS, x86_64 macOS and x86_64 Windows as artifacts.

Tests never touch your real EO Mini data: set `EOM_DATA_DIR` and `EOM_CONFIG_DIR` to temporary folders when you run `eom` by hand.

## Layout

- `src/main.rs`: the command line.
- `src/validate.rs`: every `eom validate` rule. Each finding has a code; `docs/pipelines.md` lists them, and `tests/validate.rs` has a test for each.
- `src/reference.rs`: `eom reference` and the `guide` topics `reference` and `shipped-scripts`, for agents that have only the plugin and the binary. It builds in `docs/pipelines.md` and `docs/scripts.md`, so write those for an agent with no other docs: no links to `plan.md`, no § or phase references (a test checks). The shipped scripts' part comes from `scripts::SHIPPED` and `RESULT_MEANINGS`; a new shipped script or result needs its line there, and a new validate code, step field, check or placeholder needs naming in `docs/pipelines.md`, or the tests fail.
- `src/pipeline.rs`, `src/actions.rs`, `src/scripts.rs`: the pipeline format, actions and the shipped script manifests.
- `src/registry.rs`: `registry.db`, the projects and their repositories (phase 6), with its own migrations; `src/project.rs` finds a command's or session's project through it (`find`, `find_for_session`). `tests/registry.rs`.
- `src/projects.rs`: reading and changing projects and repositories, shared by the MCP tools (`project_list`, `project_read`, `project_create`, `project_update`, `repo_add`, `repo_update`, `repo_remove`) and `eom project …`/`eom repo …`; changes need `quote` from MCP and are logged in the registry. `src/mcp.rs` offers only the project tools until the session has a project, and keeps `project_use`'s binding. `tests/projects.rs`.
- `src/branches.rs`: an item's branch name (its key, an outside ticket or a given name, checked by git's rules), the branch prefix per scope (kept in `registry.db`, `eom branch-prefix`, `branch_prefix_set`), and where an item's work goes: its own base branch, or the branch of the item it's stacked on (`Engine::targets`, `Engine::stack_candidate`). The shipped scripts take the first target the remote has (`RemoteInput::target`) and move a PR off a target that no longer applies (`RemoteInput::retargets`). `tests/branches.rs`.
- `src/edit.rs`: `item_update`, changing a filed item on the person's words: its title and body while no worker holds it and it isn't in review, and what it waits for, its branch and its base branch while it waits to start; the edits a brief shows under `item_edits`. `tests/edit.rs`.
- `src/repos.rs`: the repository an item is worked in (`RepoCtx`, `Engine::item_repo`), its settings from its own `eom/` or from the registry. `tests/multi_repo.rs`.
- `src/store.rs`: the SQLite store and its migrations. Migrations only add; never edit one that has shipped, add the next one.
- `src/contract.rs`: the contract number and `--contract-range`. Bump the contract only for a change the plugin must know about.
- `src/init.rs`, `src/doctor.rs`, `src/commands.rs`: `eom init`, `eom doctor`, and install, migrate, status and log.
- `src/engine.rs`: items, routing through a pipeline (with `$return` and both loop limits), decisions, and the job bookkeeping (`tick`: finish ended jobs, notice dead ones, start due ones), and the failed jobs the driver judges first (`agent_decide`, plan §12; `tests/judged.rs`).
- `src/jobs.rs`: `eom job run`, `eom job wait` and `eom script-run`, and the job files under the project's data folder.
- `src/shipped/`: the shipped scripts (`worktree`, `cleanup`, `sync`, `publish`, and `verify`, the commit and verify job that `submit` queues). `forge.rs` is GitHub through `gh api`: find, read and open pull requests, comments, reviews and check runs, and the marker that names EO Mini's own posts. `pr.rs` is `ready-pr`, `reopen-pr` and the `pr-state` check; `watch_pr.rs` is the PR watch, which hands its state back through `Output::state`; `reply_pr.rs` posts the approved replies, scanning them first. They run git through `git::Safe`: the repository named explicitly, hooks off.
- `src/snapshot.rs`: the rules an item keeps, copied from `eom/` at its base commit.
- `src/custom.rs`: project scripts (`eom/scripts/`): the manifest format and its checks, finding them, the copy an item keeps with its hash, `eom script list`, and writing a kept program out to run. `docs/scripts.md` is the contract.
- `src/orders.rs`: orders, leases and the driver loop: `next`, `brief`, `submit`, `ask`, `heartbeat`, `release`, deferred releases, ownership and adoption.
- `src/claude.rs`: Claude Code: the plugin's names, the agent per role, the permission rules and the worktree folder as an extra folder (`eom permissions`, local or `--user`), and finding the installed plugin for `eom doctor`.
- `src/listen.rs`, `src/wait.rs`: wake lines (§11): listeners paired to a session by its host process, which line goes to which listener, the re-announce schedule, and the `eom wait` loop (stdout carries only wake lines; it logs to `wait.log` beside the store). `EOM_HOST_PID` names the session process outright, for tests. `src/poll.rs` is `eom poll` (one round, the poll lines, desktop notifications, `poll.log`; `EOM_NOTIFY_CMD` replaces the notifier) and `src/timer.rs` the OS timer (`eom timer`: a launchd agent or a systemd user timer; `EOM_TIMER_DIR` puts its files elsewhere and skips starting it, for tests).
- `src/update.rs`: `eom self-update` (download with `gh`, checksum, refuse releases that drop a script version in flight, swap the binary in one rename, then the new binary's `eom install` migrates) and `eom uninstall`. `.github/workflows/release.yml` publishes the tarballs when a `v*` tag is pushed; the tag must match `Cargo.toml` and `plugin/.claude-plugin/plugin.json`.
- `src/sandbox.rs`: the verify sandbox (`bwrap` on Linux, `sandbox-exec` on macOS, none yet on Windows, where `eom doctor` warns): what it may write and read, the environment allowlist, EO Mini's build caches, and recognising a test the sandbox blocked. `src/github.rs`: small `gh` helpers.
- `src/scan.rs`: the secret scan rules, fingerprints, `eom/allowed-findings.yaml` and the redactor the job runner applies to every output. `src/secrets.rs`: the secret store (`eom secret`), with values in the keychain, the Secret Service or a private file, and only names in the store.
- `src/mcp.rs`: `eom mcp`, on `rmcp`. `src/hosts.rs`: what each `eom mcp` saw of its host (client, host process, sandbox, network, tools and `_meta` keys), for `eom hosts`, `eom doctor` and the phase 3 experiment in `docs/watches.md`. `src/gc.rs`: `eom gc`. `src/proc.rs`: process ids and start times, for dead-job detection, and the process group a job's runner leads (a Unix process group, or a Windows job object), so a job's whole tree stops together. `src/win.rs`: the Windows calls behind it (job objects, process information, the console for Ctrl-C and hidden input, owner-only ACLs). `src/shell.rs`: the `sh` that runs setup and test commands (Git for Windows' `sh` on Windows, or `EOM_SH`).
- `plugin/`: the Claude Code plugin (`.claude-plugin/plugin.json`, `.mcp.json`, the `bin/eom` shim with its `contracts=` line, the `eom-drive`, `eom-projects`, `eom-pipelines`, `eom-scripts` and `eom-update` skills and the worker agents; `eom-setup` is Codex's only, and every skill is also served by the `guide` tool). `.claude-plugin/marketplace.json` at the top publishes it. `tests/plugin.rs` checks the files against the binary; change them together.
- `codex/`: the Codex agent files and the same skills, embedded in the binary. `src/codex.rs` writes them, with the `.codex/config.toml` entry, for `eom install --agent codex`, and checks them for `eom doctor`. `tests/codex.rs` checks them; change the Claude Code and Codex versions together. `src/watcher.rs`: the Codex scheduled tick as the watcher driver (`poll`, `item_park`, its claim and what doctor says of the ticks).
- `templates/`: the pipelines and actions `eom init` writes and `eom validate --builtin` checks. `eom init` writes `delivery.yaml`, the only shipped pipeline (`minimal.yaml` was removed in December 2026; the tests keep it as `tests/common/minimal.yaml`, a local pipeline a person might write), and `eom template list` / `eom template show` print what it ships, for the `eom-update` skill.
- `tests/`: `cli.rs`, `store.rs`, `validate.rs` (slice 1); `jobs.rs` and `mcp.rs` (slice 2); `driver.rs`, the scripted fake driver (slice 3); `verify.rs`, commits and verification (slice 4); `plugin.rs`, the plugin, the shim and the permission rules (slice 5); `listen.rs`, wake lines (slice 6); `release.rs`, self-update across a schema change and uninstall (slice 7); `scan.rs`, secret findings, the size limit, redaction and the secret store (slice 2.2); `publish.rs`, sync, publish and `blocked_by` against a fake GitHub (the fake `gh` holds a lock folder for each call, and `Github::change` takes it too, since items' scripts can run at once) (slice 2.3: a bare repository as `origin` and the fake `gh` in `tests/fake_gh/`, which every test finds first on its path; on Windows, `examples/fake_gh.rs` stands in as `gh.exe` and runs it with Python); `watch.rs`, the PR watch, `ready-pr`, `reopen-pr` and `new_pr` (slice 2.4); `replies.rs`, the planner, its approvals and `reply-pr` on the shipped `delivery.yaml` (slice 2.5); `poll.rs`, `eom poll`, notifications and the timer (slice 2.6); `hosts.rs`, the host runs (slice 3.1); `codex.rs`, `eom install --agent codex`, its doctor checks, Codex agent names and tool annotations (slice 3.2); `watcher.rs`, the scheduled tick, parking and decisions reported once (slice 3.3); helpers, the test-only `hold` and `loop` pipelines, and a delivery item taken to its PR watch (`delivery.rs`) in `tests/common/`. `Engine::clock` holds the time still in tests.

## Rules

- Each slice adds its own checks to `eom doctor`.
- Every store change goes through one `BEGIN IMMEDIATE` transaction (`Engine::tx`), so two eom processes never route the same item at once.
- Exit codes: 0 fine, 1 problems found, 2 can't run here (not a project, no store), 3 contract outside the caller's range.
- Messages to people are plain sentences that say what to do next.
