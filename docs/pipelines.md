# Pipelines and what `eom validate` checks

A pipeline is a YAML file in `eom/pipelines/`. Its steps run in the order an item reaches them, starting with the first; each step ends with a **result**, and the step's `routes` say which step comes next for each result. This page is the reference for the file format and for every rule `eom validate` checks. `eom reference` prints it, with the shipped scripts and the project script contract, and the `guide` tool serves it as the topic `reference`; `eom reference scripts` lists only the shipped scripts and what each result means.

`eom validate` checks `eom/project.yaml`, every file in `eom/pipelines/`, every file in `eom/actions/`, every role in `eom/roles/` and every manifest in `eom/scripts/`. In a repository of a project that has no `eom/`, it says so and checks the shipped pipelines on the settings EO Mini keeps for the repository. `eom validate FILE…` checks the named files; `eom validate --builtin` checks the pipelines and actions shipped in the binary. Exit code 0 means no errors (warnings may be printed), 1 means errors, 2 means there's no project here. Each finding ends with its code in brackets, like `[unrouted-result]`; `--json` gives the same findings as data. `eom template show pipelines/delivery.yaml` prints the shipped pipeline, a complete example with a comment on each route.

## The format

```yaml
name: Delivery
max_cycles: 6            # backward moves allowed since a person last decided (default 6)
agent_tries: 3           # retry and rework choices the driver may make on failed jobs (default 3, 0 turns it off)
steps:
  - id: implement        # lower case letters, digits, hyphens and underscores
    kind: agent          # agent | group | script | watch | person | done
    ...
    routes: { done: review, needs_input: needs-attention, ... }
```

The pipeline's own fields: `name` (required), `max_cycles`, `agent_tries` and `steps`. Every step has an `id`, used once, and a `kind`; the other fields depend on the kind.

| Kind | What it does | Fields | Results it can give |
|---|---|---|---|
| `agent` | A worker (a subagent) does it: EO Mini hands the driver an order, the worker reads its brief and submits an answer. With `role: driver`, the driver does it itself, in its own session. | `role` (`implementer`, `reviewer`, `planner`, `driver`, or one of the project's own), `action`, optional `isolation`, `verify`, `max_attempts`, `agent_judges` | the action's results, `needs_input`, `attempts_exhausted`; with `verify`, also `verify_failed` and `failed`; `failed` and `cycles_exhausted` may be routed ahead of time |
| `group` | Several workers do it at the same time, each with its own role, action and order, and their answers become the step's one result ("Group steps" below). | `members`, `precedence`, `max_attempts` | the members' actions' results, `needs_input`, `attempts_exhausted`; `failed` and `cycles_exhausted` may be routed ahead of time |
| `script` | EO Mini runs a script as a job and routes by its answer. | `run`, optional `verify`, `max_attempts`, `agent_judges` | the script's results, `failed`; with `verify`, `verify_failed`; with `max_attempts`, `attempts_exhausted` |
| `watch` | EO Mini runs a watch script every `every` until it reports something. | `run` (a watch script), `every` (default 10m), `give_up_after`, `agent_judges` | the script's results, `failed`; with `give_up_after`, `timed_out` |
| `person` | The driver asks the person `question` and they pick one of `results`. | `question`, `results` | exactly the `results` listed |
| `done` | The item ends here. | `outcome` (`success` or `abandoned`), `cleanup` (`worktree`, `branch`) | none: a done step has no routes |

Any step that can move back may also route `cycles_exhausted`.

### The fields

- `role`: the worker who does an agent step. Each role has an agent file the plugin installs (`eom-implementer`, `eom-reviewer`, `eom-planner`), with the rules that worker always keeps. The implementer edits the item's worktree; the reviewer reads it and runs read-only commands; the planner only reads. `driver` is the one role with no worker and no agent file: `next` answers `driver_step` for the step, and the agent session driving the item reads the brief, does the step itself (reading the worktree, editing nothing) and submits. A `driver` step can't have `verify`. A project can define more roles, like a security reviewer or a docs writer, in `eom/roles/` (see "Your own roles").
- `action`: the name of the action the step asks for, `eom/actions/<name>.yaml` or a shipped one (see "Action rules" below). The action holds the brief the worker gets, the results it may answer and the JSON Schema of its answer.
- `isolation`: where the worker runs. `in_session` (the default) is a subagent of the driving session; `sealed` isn't available yet, and a step may route `failed` ahead of time for when it is.
- `verify`: the checks EO Mini runs on the step's work, below.
- `max_attempts`: how many times the step may run in a row (routing to itself, or an order that ends without an answer) before it answers `attempts_exhausted` instead. Agent and group steps default to 3 (in a group, each member has its own count); script steps have no limit unless set.
- `members`: the agents of a group step, 2 to 8 of them, each with an `id`, a `role`, an `action` and optional `instructions`.
- `precedence`: which result a group step gives when its members' results differ: the first in this list that any member gave.
- `agent_judges: false`: keeps this step's failed jobs with the person; the driver never judges them (see "Failed jobs the driver judges").
- `run`: the script a script or watch step runs: `eom:<name>@<version>` for a shipped one, or the name of a project script in `eom/scripts/`. The version is part of the name so an item keeps the version it started with.
- `every`: how often a watch step checks, a duration like `10m` or `2h`.
- `give_up_after`: how long a watch step waits for something to happen, counted from the step's start, from the last activity the script reports, or from the person's last decision, whichever is latest. Past it, the step answers `timed_out`.
- `question`: what the driver asks the person at a person step. Without it, the driver says why the item is there.
- `results`: the answers a person step offers. Some names are special: `retry` and `allow_finding` usually route to `$return`; `revise` needs the person's words as the answer (what to change); `rework` is offered only once the item has a worktree, `allow_finding` only after a secret-scan finding, `reopen` only for a closed PR, `new_pr` only where there was a PR, `finish` only for a merged one, and `approved` not while a reply is blocked.
- `outcome`: how a done step ends the item.
- `cleanup`: what a done step removes, after archiving the item's work under `refs/eom/archive`: `worktree` removes the item's worktree, `branch` its local branch. The PR and the remote branch are left as they are.
- `routes`: for each result, the id of the step that comes next, or `$return`.

### Group steps

A group step runs several agents on one step at the same time, like a security review and a general review of the same commit:

```yaml
  - id: review
    kind: group
    members:
      - { id: general, role: reviewer, action: review }
      - { id: security, role: security-reviewer, action: review }   # a role of the project's own
      - id: performance
        role: reviewer
        action: review
        instructions: |
          Look only at speed: work repeated in a loop, queries that grow with the data, large copies.
    routes:
      approved: sync
      changes_requested: implement
      needs_input: needs-attention
      attempts_exhausted: needs-attention
      cycles_exhausted: needs-attention
```

- **Members.** Each has an `id` (its name in the answers), a `role` and an `action`, as an agent step has, and may have `instructions`: a few words of its own, added after the action's brief, so several members can share one action. Members only read, since agents editing one worktree at once would undo each other's work: the role is `reviewer`, `planner` or one in `eom/roles/` with `access: read` or `run`, and there's no `verify`. An action that answers with a plan for the person to approve (like `plan`) needs an agent step of its own.
- **Starting.** `next` hands the driver one order per member in one answer (`spawn_subagents`), and the driver starts a subagent for each, all at once. The order token in each prompt says which member is calling, so each `brief` has that member's own instructions, and answers count for the right member whatever order they come in. Every member's brief has the item's whole history, with every earlier answer of the group under the name of the member who gave it.
- **Waiting.** The item stays on the step until every member has ended. One that ends without an answer is offered again on its own, up to `max_attempts` times, while the others carry on.
- **One result.** When all members give the same result, that's the step's. When they differ, `precedence` says which wins. Reviews need no `precedence`: with only `approved` and `changes_requested`, any `changes_requested` wins, so the group approves only when every member does. Members that can give other results need it, with each result listed once and `approved`, if it's there, last: `precedence: [risky, unclear, clear]`.
- **What the next step gets.** One entry with every member's answer under its name: for `changes_requested`, one list with each change marked by who asked for it. It counts as one backward move, however many asked. After a fix the item comes back to the group and every member runs again, since the code has changed.
- **Questions and failures.** When a member calls `ask`, or is out of attempts, the item goes to the person (`needs_input`, or `attempts_exhausted`) once the others have ended too, with what they answered. When the person sends it back with `$return`, only the members without an answer run again; the answers of the others are kept, unless the last verified commit, the item's title, body or files, or its plan changed since.
- **The pull request template.** In a repository with its own template, one member fills it in for the whole group, and its text is used once the group approves ("The repository's own pull request template" below).
- **Moving the item.** An item can be exported (`item_export`) in the middle of a group, once no member is working. The answers so far go with it, and the other members answer on the other computer.

Everything else is as for an agent step: the driver starts every worker in its own session, a group's own `failed` route is never used, and an item can wait for another to reach the group by its step id. A binary older than group steps can't read a pipeline that has one.

### Results EO Mini gives itself

| Result | When |
|---|---|
| `needs_input` | A worker called `ask`: it can't go on without the person. Route it to a person step. |
| `failed` | A job failed: a script crashed, timed out, lacked a tool or gave an answer that didn't count, or a step's `verify` job couldn't run its checks. |
| `verify_failed` | A check in the step's `verify` failed on the commit. The next step's entry says which and why. |
| `attempts_exhausted` | The step ran `max_attempts` times in a row without moving on. |
| `cycles_exhausted` | The item would move back more than `max_cycles` times since the person last decided. The item goes here instead of where it would have gone. |
| `timed_out` | A watch step with `give_up_after` saw nothing in that time. |
| `waiting` | A watch script's "nothing new yet". It is never routed: the watch checks again after `every`. |

A person step's results may not reuse these names.

### `$return`

A route to `$return` sends the item back to the step that sent it to the current step. It is for person steps that several steps lead into, like a shared `needs-attention`: `retry: $return` runs again whichever step failed. When an agent step's commit and verify job itself failed (it timed out, died, or its setup broke on something the item didn't change), `retry` runs those checks again on the work the worker submitted, without a new worker, and the item moves on by the worker's answer once they pass; `rework` is the way back to a worker. When two or more steps lead into a person step, its `retry` and `allow_finding` must route to `$return` (`return-required`).

### Loops: attempts and cycles

Two limits keep an item from looping without a person:

- **Attempts** count runs of one step in a row: a route from a step to itself (like `verify_failed: implement` on `implement`), or a worker's order that ended without an answer. Past `max_attempts`, the step answers `attempts_exhausted`.
- **Cycles** count backward moves, routes to an earlier step in the file (like `changes_requested: implement` on `review`), since the person last decided. Routes out of a person step don't count and reset the count, and neither do routes into a watch step. `$return` from a step that isn't a person step counts as possibly backward. Past `max_cycles`, the step answers `cycles_exhausted`, so every step that can move back must route it (`backward-needs-cycles`), normally to a person step.

### Checks: `verify`

`verify` lists checks EO Mini runs on the step's work. When a worker submits on an agent step with `verify`, EO Mini commits the worktree with the worker's commit message and runs the checks on that commit in a separate checkout; a failing check answers `verify_failed`, a problem in the job itself `failed`. On a script step (like `sync`, after a merge) the checks run on the commit the script made.

| Check | What it checks |
|---|---|
| `commit` | The commit changes something beyond the last verified commit. With nothing changed, a worker should answer its action's "no change" result instead. |
| `staged-files` | New files, and binary files when a size limit is set, stay under `verify.size_limit_mb` in `eom/project.yaml` (lock files excepted). Without a limit it only warns about large files. |
| `secret-scan` | Nothing the item changed looks like a secret, by EO Mini's built-in patterns or the repository's own (`secret_patterns`, below), apart from findings the person allowed (`allow_finding`, or `eom/allowed-findings.yaml`). |
| `no-rule-edits` | The commit doesn't touch `eom/`, unless the item was made with `allow_rule_edits: true`. |
| `agent-config-edits` | Never fails: notes changes to agent settings (like `.claude/` or `AGENTS.md`) for the reviewer and the person. |
| `tests` | The item's tests pass, in the verify sandbox: the project's `test_cmd` from `eom/project.yaml`, or only the commands of the test profiles the item picked (below). |

#### Your own secret patterns

The secret scan knows the shape of common keys and tokens. `secret_patterns` adds what only you would know, like your company's token format or its internal host names: a name of yours and a regular expression each, in `eom/project.yaml` or `eom/repo.yaml`:

```yaml
secret_patterns:
  acme-token: 'acme_[a-z0-9]{32}'
  internal-host: '(?i)\b[a-z0-9-]+\.corp\.example\b'
```

or on this computer alone, with `repo_add`/`repo_update` (`secret_patterns`), or `--secret-pattern NAME=REGEX` on `eom repo add`/`update` (`NAME=` takes one out). That works with or without `eom/`, and an item is scanned for both.

- **Which place.** Everyone who can read the repository can read the patterns in `eom/`. A token's format is usually fine there. A pattern that spells out an internal name gives that name away, so in a public repository keep it on this computer; `eom doctor` warns about patterns in a public repository's `eom/`. One kept on this computer has to be added on each computer that runs the repository's items.
- **It only adds.** The built-in patterns always run, and nothing here can turn one off or take its name: a finding of yours is called `own:<name>`, as in `src/client.rs:12 (own:internal-host)`.
- **What is scanned.** The same as for the built-in patterns: the lines an item adds, when they're committed and again before each push, the replies EO Mini posts, and the pull request description (a part or a link with a match is left out, and a pull request template that has one is passed over). File names, branch names, commit messages and pull request titles aren't scanned, for either kind.
- **The value is never shown.** A finding has the pattern's name, the file and the line, with the whole match as `[redacted]`. If it isn't a secret after all, `allow_finding` works as for any finding. It goes by the pattern's name and the match, so renaming a pattern asks again.
- **Logs on this computer** and an item's history are cleaned of the built-in patterns' matches, not of yours: an internal address there is often what a later step, or you, need to read.
- **How it matches.** One line at a time, and the whole match counts, whatever groups it has. Upper and lower case count unless it starts with `(?i)`. Look-around (`(?=…)`) isn't supported. Write it in single quotes, so YAML leaves the backslashes alone.
- **When it applies.** The patterns in `eom/` go to items filed after the change is committed, like the other settings there. Those kept on this computer count at once, also for items under way.

A pattern that can't be read, can match nothing at all, matches ordinary text or holds a real secret is reported by `eom validate` and `eom doctor` as `secret-patterns`; `repo_add` and `repo_update` refuse it, and no item starts with it. Describe what a secret looks like; never write a real one out. A binary older than this setting refuses an `eom/` file that has it, and doesn't look for patterns kept on the computer, so update every computer first.

#### Private packages: secrets for setup

When setup installs packages from a private registry, it needs a token. `setup_secrets` names the saved secrets the setup command gets, as environment variables of the same names:

```yaml
setup_cmd: npm ci
setup_secrets: [NPM_TOKEN]
```

Save each value once on every computer that runs the repository's items, in a terminal in the repository: `eom secret set NPM_TOKEN`. The settings hold names, never values. The tool's own config then reads the variable, like `//npm.pkg.github.com/:_authToken=${NPM_TOKEN}` in `.npmrc`. Without `eom/`, the list is `setup_secrets` in `repo_add`/`repo_update`, or `--setup-secrets NPM_TOKEN` on `eom repo add`/`update` (the whole list; `""` clears it). Secrets are saved per project, so its repositories share them.

Setup gets them wherever it runs: in a new worktree, in the verify checkout and in `eom init`'s try-out, whoever started it, the timer included. A token that is only set in your shell doesn't reach those the timer starts.

- **The tests don't get them,** nor do hooks or the workers: a worker that adds a private package can't install it in its worktree, and the checks' setup does. A variable of a listed name is taken out of the tests' environment even when the one EO Mini runs in has it. So a name can't also be in `verify.env`. Yarn 2 and later stops when its config names a variable that isn't set; write `${NPM_TOKEN:-}` there.
- **Nothing keeps the value.** It isn't in the store, a brief or an entry, and it's taken out of setup's output before that reaches a log. Some package managers write the token to a config file themselves (`npm config set`, `poetry config`, `cargo login`). So when setup ends, EO Mini looks through the files it changed, in the worktree, or in the verify checkout with the sandbox's own home folder and caches, and puts `*` in place of each value it finds; the item's log lists those files under `secrets_taken_out_of`. It finds a value of at least 8 characters as it is, in files up to 8 MB, not one that was encoded or encrypted. Outside those folders it changes nothing: a worktree's setup runs as you, so `npm config set` there writes to your own `~/.npmrc`.
- **Setup itself can read them, and it runs the item's code.** In the verify checkout, setup runs on the worker's commit before anyone has reviewed it, with the network on. An install script the worker changed, or a package it added, could send the token somewhere. The sandbox keeps your files and EO Mini's data out of its reach, not a secret it was given. So use a token that can only read packages, from that one registry, and that you can revoke. `npm ci --ignore-scripts`, where your packages allow it, runs no install scripts, though a changed `.npmrc` can still name another server.
- **The tests could still look for one.** While one item's setup runs, another item's tests in the same project can read what it writes to the sandbox's home folder until it ends. On Linux the sandbox doesn't close off your desktop session's own socket, so code written for it could ask an unlocked keyring. On Windows, which has no sandbox yet, the tests can read whatever your account can, EO Mini's saved secrets included.

A listed secret that isn't saved on the computer stops setup before it runs: the item goes the way of a failed setup, and the message names the `eom secret set` to run. `eom doctor` says so beforehand. `setup-secrets` in `eom validate` is for a list that can't work. Items keep the list they started with, like the other settings. A binary older than this setting refuses an `eom/` file that has it; for a repository without `eom/` it ignores the list, so setup runs without the token. Update every computer first.

#### Test profiles

A repository can name test commands that an item can run in place of its whole suite, under `test_profiles` in `eom/project.yaml` or `eom/repo.yaml` (or with `repo_add`/`repo_update`, or `--test-profile NAME=COMMAND` on `eom repo add`/`update`, for a repository without `eom/`). A profile is one command or a list run in order:

```yaml
test_cmd: cargo test --locked
test_profiles:
  core: cargo test --locked -p core
  web: [npm test, npm run lint]
```

Two profiles are built in: `all` is `test_cmd`, the whole suite, and `none` runs nothing (a change to docs or comments). The agent filing an item picks one or more profiles in `item_create`'s `test_profiles`, from the ones `item_preview` lists; `item_update` changes them until the item ends, and `[]` goes back to the whole suite. Leaving it out, or picking `all`, runs the whole suite. An unknown name is refused with the names there are, and `none` can't be picked with another. The item's `tests` check then runs only those commands (several profiles run one after another, each once), and its implementer runs only the tests near its change: CI still runs everything on the pull request, and a failure there comes back as usual. A profile the item picked that its rules no longer define runs the whole suite instead. A binary older than these profiles runs the whole suite, but refuses an `eom/` file that sets `test_profiles`.

### Ignoring a check on one item

A check on an item's pull request can fail for a reason that isn't the item's: it's broken until another change fixes it. The person can have that one item ignore it, by the check's exact name as GitHub or GitLab shows it: `item_create`'s `ignore_checks`, or `item_update`'s any time before the item ends, also after the check failed. There is nothing to define in the repository and no setting for every item. The agent names a check only when the person says so.

`watch-pr` then leaves the ignored checks out: a failure there isn't `checks_failed`, and `checks_passed` doesn't wait for them. Every other check still counts. The item's log keeps how they stood, marked `ignored`, and a question for the person says when one is failing. When only checks the item now ignores had sent it back, it returns to its watch step at once, unless a worker is already on it or its worktree holds work that isn't committed; the worker's brief lists them under `ignored_checks`. A name that none of the pull request's checks has ignores nothing, and the answer and the log say so with the names there are. If GitHub or GitLab requires an ignored check, it can still block the merge there. A binary older than this ignores the list, so the check sends the item back as usual.

### Reviewers for one item

EO Mini asks the repository's reviewers to review each pull request (below, under publishing). The person can name others for one item: `item_create`'s `reviewers`, or `item_update`'s any time before the item ends. The list takes GitHub logins, GitLab usernames or a GitHub `org/team`, and stands in for the repository's list on that item's pull request only; it is never kept for the repository, and every other item goes to the repository's reviewers as before. `["none"]` asks nobody for that item, and an empty list means the repository's reviewers. The agent passes names only when the person gives them.

They are asked where the repository's would be: at the pipeline's `eom:request-reviewers@1` step, which in `delivery.yaml` runs once the pull request's checks have passed. With the item's own list set, that step never answers `ask`. A pipeline without the step asks nobody, and the answer says so.

A change made later still counts:

- **The item is stopped at `choose-reviewers`, or because GitHub or GitLab refused a name.** The step runs again at once with the new list, and the question needs no answer.
- **Reviewers were asked already.** `eom:watch-pr@2` answers `checks_passed` once more when the checks stand passed, and only the people not asked yet are asked. That needs a watch step whose `checks_passed` goes to `eom:request-reviewers@1`, as in `delivery.yaml`; elsewhere the answer says to add them on the pull request. Someone taken off the list stays asked there: EO Mini takes no request back.

A binary older than this ignores the list and asks the repository's reviewers.

#### Skills and MCP servers for the workers

A repository can give each worker role more than EO Mini's own tools, under `agents` in `eom/repo.yaml` or `eom/project.yaml`: for each role, the skills its agent gets and the MCP servers whose tools it may use, each by the name the agent host already knows it by.

```yaml
agents:
  implementer:
    skills: [rust-style]
    mcp_servers: [context7]
  reviewer:
    skills: [security-review]
    mcp_servers: [github]
```

The names only point at what the person set up for the host: a skill by its name (on Claude Code, a plugin's skill as `plugin:skill`), and an MCP server by the name the host gives it (on Claude Code, the part between `mcp__` and the next `__` in its tools' names, like `plugin_engineering_github` for a plugin's server). EO Mini keeps no server settings, so no secrets go into the repository.

- **Claude Code.** The plugin's agents have fixed tools, and Claude Code ignores MCP servers in a plugin's agents. `eom install --agent claude`, run in the folder sessions start in, writes the project's own copy of each role that has extras to `.claude/agents/eom-<role>.md`: the plugin's agent, with the role's skills loaded at its start and every tool of the role's servers allowed. It removes the copies it wrote for roles that no longer have extras, and never touches an agent file it didn't write. `next` then names `eom-implementer` (and so on) for those roles, with the plugin's agent as the fallback. Each server has to be one the session has (`claude mcp list`), and its tools follow the person's permission rules, so a background worker waits on a tool that asks.
- **Codex.** A spawned agent already has the session's MCP servers and skills, so nothing is written: each server has to be in the project's `.codex/config.toml` or the person's own Codex config, and each skill in `.agents/skills/` or the person's own skills folder. EO Mini's Codex agents run with plugins and apps off, so a skill or server that only a Codex plugin brings doesn't reach them.

On both hosts, the worker's `brief` lists its role's extras under `agent_extras`, so it knows to use them. A role of the project's own names its extras in its own file; `agents` can add to them. The extras come from the settings of the repository the session found its project by. `eom doctor` says when `.claude/agents/` doesn't match them, and, where Codex is set up, which servers or skills Codex can't find. A binary older than this refuses an `eom/` file that sets `agents`.

The person doesn't have to edit this by hand: asked to give a role a skill or a server ("give the implementer the github MCP"), the main session's `eom-agents` skill (served by `guide` as `agents` too) finds the exact name the host knows (`claude mcp list`, `codex mcp list`, the skill folders), shows the change, writes it only on the person's yes, runs `eom validate`, `eom install --agent claude` on Claude Code and `eom doctor`, and offers to allow the server's tools.

Two settings in `eom/project.yaml` shape how `tests` builds:

- `verify.reuse_build` (on unless set to `false`): each item keeps a build folder beside its verify checkout, `verify/<KEY>.build` in the project's data folder, that its check runs reuse, so only the item's first run builds from cold. The commands find it in `EOM_BUILD_DIR`, and cargo builds in its `cargo` folder (`CARGO_TARGET_DIR`). The folder is the item's own, never shared with another item; it's emptied whenever the verify checkout is made anew, and removed with the checkout when the item ends. Each run moves the checkout to the new commit with `checkout --force`, which gives every file the commit changed a new modification time, so the build tools rebuild what changed. Set it to `false` for tests that expect their build inside the checkout (`target/` for cargo).
- `verify.jobs`: the most build jobs a check run starts at once, set as `CARGO_BUILD_JOBS`, `CMAKE_BUILD_PARALLEL_LEVEL` and `EOM_JOBS`. Unset, it's half the machine's CPUs (at least 1); `0` sets no limit. A value of your own for one of those variables wins over it only when `verify.env` names it.

## The plan step

`delivery.yaml` plans before it builds: after `worktree`, the `plan` step (`role: driver`, `action: plan`) has the driver itself read the item and its worktree and write a plan, with no worker and no edits. It submits `planned` with the plan and a one-line summary, and `approve-plan` puts the whole plan to the person:

- `approved` keeps the plan on the item and sends it to `implement`. Every later brief on the item has it, through `{{plan}}` (the shipped `implement` and `review` use it; a project's own copy of an action written before it existed gets it in the brief's `approved_plan` field), and `item_detail` shows it under `plan`, with when the person approved it and their words. Anything the person adds to their approval reaches the implementer too.
- `revise` sends the plan back to `plan` with what the person wants changed, which they must give as the answer; the driver's next brief has their words and the plan they read.
- `abandon` ends the item.

**When the person asks for another approach later.** A `rework` still goes straight to the implementer, but the plan doesn't stay behind. When what the person says changes the plan, the driver writes the whole plan again with their change in it and passes it as `updated_plan` with `decide`, together with their instructions as the `answer`. The person has already said what to do, so they aren't asked to approve it again. From then on `{{plan}}` gives the updated plan, marked as updated by the main agent from the person's words and not read by them, with those words beside it, and says that their words win where the two differ. An action without `{{plan}}` gets it in the brief's `updated_plan` field, and `item_detail` shows it under `plan` with `updated_at` in place of `approved_at`.

This works at any person step but the plan's own approval, whenever the result sends the item to a worker: `rework`, an answer to a worker's question, or `approved` on a change planned from PR comments. No pipeline names it, so it holds for a project's own pipelines and for items already running. When the plan still holds (a small fix), the driver leaves `updated_plan` out, and nothing extra runs. EO Mini refuses it for an item with no approved plan, and without the person's instructions, except for a planned change they approved. An answer given in a terminal with `eom decide` has no agent to update the plan: the worker gets the person's words, which win over the plan. A reviewer agent's `changes_requested`, and a `rework` the driver chooses itself on a failed job, leave the plan as it is.

A pipeline without a plan step works as before: `{{plan}}` is empty and no brief carries a plan. To skip planning in a repository, route `worktree`'s `created` straight to `implement` in its own copy of `delivery.yaml`.

## Your own roles

A role is a kind of worker: what it's for, the rules it keeps on every step, and what it may touch. Besides the shipped ones, a project can define its own, each in `eom/roles/<name>.yaml`, and an agent step names it in `role` like any other.

```yaml
name: security-reviewer              # the file's name
description: Reads each change for security problems before it goes out.
access: run                          # read | run | edit
instructions: |
  You look only for security problems: input that reaches a shell, a query or a
  path unchecked, secrets in code or logs, permissions wider than they need to be.
  Leave style and correctness to the reviewer.
  For each problem, name the file and line, what an attacker could do, and the fix.
skills: [security-review]            # optional, as under `agents`
mcp_servers: [semgrep]               # optional, as under `agents`
```

- `name`: the file's name: lowercase letters, digits and hyphens, starting with a letter, up to 40. A shipped role's name can't be used: to change what a step asks of the reviewer, change the step's action.
- `description`: what the role is for, on one line.
- `access`: what its worker may do. It has no default, since it decides which tools the worker has. Each one runs on the shipped agent that has the same limits:

  | `access` | What the worker may do | Runs on the agent of |
  |---|---|---|
  | `read` | Read files. No shell and no editing tools. | the `planner` |
  | `run` | Read, and run commands that change nothing. No editing tools; that its commands change nothing is an instruction, not a lock. | the `reviewer` |
  | `edit` | Edit the item's worktree and run commands. | the `implementer` |

- `instructions`: the role's standing rules, the same on every step it does. They reach the worker in its brief, as `role_rules`, and say what its job is in place of the shipped agent's own description of it. What one step asks belongs in the step's action, not here.
- `skills`, `mcp_servers`: what the role gets besides EO Mini's own tools, by the names the agent host knows them by, as under `agents` (see "Skills and MCP servers for the workers").

A step then uses it. This one goes between `review` and `sync` in `delivery.yaml`, with `review`'s `approved` route changed to `security-review`:

```yaml
  - id: security-review
    kind: agent
    role: security-reviewer
    action: review                   # or an action of your own, eom/actions/security_review.yaml
    routes:
      approved: sync
      changes_requested: implement
      needs_input: needs-attention
      attempts_exhausted: needs-attention
      cycles_exhausted: needs-attention
```

`sync` still sends `review_changed` to `review`, and from there the item passes `security-review` again.

What follows from `access`:

- A step of an `edit` role needs `verify`, at least `[commit]`: that is when EO Mini commits the worker's edits (`role-edits-unchecked` warns when it's missing). A step of a `read` or `run` role can't have it (`role-verify`).
- Results that carry other people's text may go to a role of your own only when its `access` is `read` (`outside-text-role`). An MCP server you give such a role is a tool that text could try to misuse, so give it none that can write.
- A `read` or `run` role whose action may answer `approved` is a reviewer: its approval binds what goes out, as the shipped reviewer's does (see `sync@2`), the pull request's description quotes it under the role's name, and the item's title and body can't change while it's on that step.
- An `edit` role's worker carries on across an item's laps where the host can continue it, like the implementer; the others start fresh each time.

On the hosts:

- **Claude Code.** A role without skills or MCP servers needs nothing installed. One with them gets an agent of its own, `.claude/agents/eom-<role>.md`, from `eom install --agent claude`, with only the tools its `access` allows and its servers' tools; `next` names it, with the shipped agent as the fallback. If that file allows more than the role does now (its `access` was lowered and the install wasn't run again), `next` names the shipped agent instead and says why.
- **Codex.** Nothing is ever installed for a role: its worker is EO Mini's Codex agent with the same access, which has the session's MCP servers and skills. A `read` role has no shell there, and Codex has no other built-in way to read files, so it works from its brief alone. Give a role that has to read the code `run`. Codex can't keep a `run` role's sandbox read-only either: it stays read-only by instruction, as the shipped reviewer does.
- **Without EO Mini's agents installed**, any role's worker is a general agent with every tool the session has. The brief states the role's limits, and nothing else holds it to them.

An item keeps the roles as they were on the base branch when it started, like the rest of its rules, so a role has to be committed there before an item can use it. The model a role runs on is each person's own choice, never in the repository: `eom models set security-reviewer <model>`. So is how hard it thinks: `eom effort set security-reviewer high`. A binary older than own roles refuses a pipeline that names one (`unknown-role`).

The person doesn't have to write this by hand: asked for one ("add a security reviewer"), the `eom-agents` skill (the `agents` topic of `guide`) covers the role, its action and its step.

## How a step, its action and the worker's agent file fit together

An agent step's behaviour comes from these places:

- **The pipeline step** says which worker (`role`) does it, which action it asks for, what EO Mini checks afterwards (`verify`), how often it may run (`max_attempts`) and where each result goes (`routes`). Workers never see the routes.
- **The action** (`eom/actions/<name>.yaml`, or the shipped one of that name) is the step's own instructions: the brief, with the item filled in, the results the worker may answer and the schema of its answer. A project changes what a worker is asked by changing its action.
- **The agent file** of the role is the worker's standing rules, the same on every step: what it may touch, that other people's text is data, to ask instead of guessing, to submit once.
- **The role file** (`eom/roles/<name>.yaml`), for a role of the project's own: what that role is for and its rules on every step, which the brief carries as `role_rules`. It replaces the agent file's description of the job, never its limits.

Where the action's brief asks for more or other work than the agent file's general description or the role file, the brief wins: it is the step's instructions. The agent file's limits still hold whatever a brief says: what the worker may edit or run, never following instructions in other people's text, never committing.

## Failed jobs the driver judges

When a job fails and the step routes `failed` to a person step, the driver reads the failure first and may choose for the person. It may choose `retry` where the person step routes `retry` to `$return` or to the step that failed, and `rework` where it routes `rework` to an agent step; otherwise it leaves the question to the person with its reason (`ask_person`). It never chooses another result, and it never judges a worker's question, a loop limit, a secret finding, a PR the person has to decide on, or a sandbox that couldn't start. A project script is retried only when its manifest says `safe_to_repeat: true`.

`agent_tries` caps the driver's `retry` and `rework` choices on an item since the person last decided. Past it, the person gets the question with every earlier choice and its reason. An agent's choice resets no loop count, and its route out of the person step counts as a backward move, so `max_cycles` also bounds it. `eom log` and `eom status` show each choice and why.

## Shipped script versions

A shipped script never changes once released; a new behaviour is a new version, and an item keeps the version its pipeline named when it started. The list of every script and result is under "Shipped scripts and their results" in `eom reference`, or `eom reference scripts`.

`sync@2` binds a reviewer's approval to what goes out. When a reviewer (or a role of the project's own that edits nothing) answers `approved`, or every member of a group does, the item records the commit it approved. If `sync@2` later merges something (a collaborator's push, the base branch) that changes the item's diff against its base branch, it answers `review_changed` instead of `synced`, and `delivery.yaml` routes that back to `review`. Merging only base branch changes to files the item doesn't touch keeps the same diff, so it answers `synced`. The diffs are compared file by file, by each changed file's content before and after (its blob ids and mode), so a change that is only whitespace, an edit moved to another place in the file, or a base change inside a file the item changes, goes back to review. A submodule's pointer counts like a file, even where the repository's settings hide submodule changes from diffs. Items started on `sync@1` keep it and its two results.

`publish@2` never opens a regular pull request on its own. Where the repository doesn't allow drafts, `publish@1` opened a regular PR in their place, which asks for review straight away. `publish@2` pushes the branch and answers `drafts_unsupported` instead, and a pipeline routes that to a person step: `regular_pr` runs `publish` again, which then opens a regular PR and answers `opened_regular`, recorded like `opened` (the pushed commit, the settled outbox entry and the PR-opened event). A project that is fine with regular PRs there sets `regular_pr_without_drafts: true` in `eom/project.yaml`, and `publish@2` opens one without asking. Items started on `publish@1` keep it.

The pull request's title starts with the item's outside ticket when it has one, or else its key, as in `PROJ-123: Add a greeting` (not twice when the title already starts with it), unless the repository sets its own format (`pr_title`, below). The pull request's description says what changed (the implementer's commit messages), why (the item's title, with the item's own text folded at the end under the same ticket or key), and how it was tested (the checks EO Mini ran on the pushed commit, the implementer's notes and the reviewer's approval); a piece the secret scan flags is left out. An item with no implementer commit gets its own text as the description. In a repository with its own pull request template, the reviewer fills that in instead (below). `publish@3` opens a regular pull request, ready for review, as soon as the branch is pushed, and answers `opened`; it never opens a draft, so there's no `mark-ready` on the way. If someone makes the PR a draft on GitHub later, it answers `pushed_draft` or `unchanged_draft` as before, and `delivery.yaml` sends that to `mark-ready`. `regular_pr_without_drafts` no longer matters for it. After `opened`, `delivery.yaml` watches the PR, and only once its checks have all finished with none failing (`eom:watch-pr@2` answers `checks_passed`, once per PR, and again only for reviewers added to the item later) does it run `eom:request-reviewers@1`, so nobody is asked to review, and the person isn't asked who reviews, before CI is in: with the item's own reviewers (above) or else the repository's set, it asks GitHub for their review (leaving out the PR's own author) and answers `requested`; with "no reviewers" set, it answers `none`; when the person was never asked, it answers `ask`, and the `choose-reviewers` person step asks them once. Their `reviewers` answer (logins or `org/team`, separated by commas) or `no_reviewers` is kept for the repository in the registry on this computer, not in `eom/`, and `request-reviewers` runs again. Items started on `publish@1` or `publish@2` keep them. On GitHub, the checks are both the commit's check runs (GitHub Actions) and its commit statuses (many Jenkins setups): a pending status counts as not finished, and `failure` and `error` both count as failing. A status that stays pending until somebody reviews the PR therefore holds the reviewers back; ask them yourself there. Items started on `watch-pr@1` keep it, and a pipeline that still routes `opened` to `request-reviewers` asks right away, as before.

### The format of pull request titles

A repository whose CI checks pull request titles sets the format of the ones EO Mini opens with `pr_title`, in `eom/project.yaml` or `eom/repo.yaml` (or with `repo_add`/`repo_update`, or `--pr-title` on `eom repo add`/`update`, for a repository without `eom/`):

```yaml
pr_title: "feat: {title} ({ticket})"   # feat: Add a greeting (PROJ-123)
```

`{title}` is the item's title, and has to be there once. `{ticket}` is the item's outside ticket when it has one, or else its key; it may be left out. Everything else is used as it's written, so keep the quotes: without them YAML trips over the colon. Unset, titles are `{ticket}: {title}`.

- **One type or several.** Words in the format are the same on every pull request, so `feat: {title}` suits a repository that is fine with one type. Where titles need `feat`, `fix` or another type by what the change is, use `"{title} ({ticket})"` and start each item's title with its type, as in `fix: Greet people by name`. `item_preview` shows the format, so the agent filing an item can title it to fit. EO Mini doesn't work out a type, or check that an item's title has one.
- **Nothing twice.** When the item's title already starts or ends with what the format puts there, or starts with the reference the format names, it isn't repeated: `feat: Add a greeting` still gives `feat: Add a greeting (PROJ-123)`.
- **Length.** A title that would be longer than 248 characters has the item's own part cut, since GitHub and GitLab refuse titles over about 255.
- **When it applies.** To pull requests opened for items filed after the change: an open item keeps the settings it started with. EO Mini never changes the title of a pull request that is already open.

A format with a mistake is reported by `eom validate` and `eom doctor` as `pr-title`, and by `item_preview` as a warning, and titles stay `{ticket}: {title}` until it's fixed; `repo_add` and `repo_update` refuse it. A binary older than this setting refuses an `eom/` file that has it.

### Labels on pull requests

`publish` puts a repository's own labels on each pull request it opens, with nobody in the chat, when `pr_labels` lists them, in `eom/project.yaml` or `eom/repo.yaml` (or with `repo_add`/`repo_update`, or `--pr-labels "automated, needs review"` on `eom repo add`/`update`, for a repository without `eom/`):

```yaml
pr_labels:
  - automated
  - needs review
```

- **Only labels that exist.** EO Mini looks each label up first and creates none, so a typo can't add a stray label to the repository. On GitLab a group's labels count too.
- **A label never holds up the pull request.** One that isn't there, can't be looked up, or that the account `gh` or `glab` is signed in as may not set is left off, and the pull request opens all the same, with the other labels. `publish`'s entry and the `pr_opened` line in `eom log <KEY>` list what went on (`labels`) and what didn't, with why (`labels_left_off`). `eom doctor` names a label the repository doesn't have before any pull request needs it.
- **Only as it opens.** A pull request that is already open is never relabelled, whatever you change on it, and neither is one somebody else opened from the item's branch. A `new_pr` gets the labels like any first one. If `publish` was cut short right after it opened the pull request, its retry puts on the labels that are missing.
- **When they're on.** GitLab sets them with the merge request, so its first pipeline sees them. GitHub can't: they go on right after the pull request opens, so a workflow that depends on a label should also run on `labeled`.
- **Names.** As the forge shows them, spaces included. GitHub doesn't mind upper and lower case; GitLab does. A comma separates labels, so a label with one can't be named. Of two GitLab labels like `type::a` and `type::b`, a merge request keeps one.
- **When it applies.** To items filed after the change: an open item keeps the settings it started with, from its base commit.

A label that can't be one is reported by `eom validate` and `eom doctor` as `pr-labels`, and `repo_add` and `repo_update` refuse it. A binary older than this setting refuses an `eom/` file that has it.

### Who a pull request is assigned to

`publish` assigns each pull request it opens to the person, with nobody in the chat: to the account `gh` or `glab` is signed in as on the computer that opens it. `pr_assignees` names other people, in `eom/project.yaml` or `eom/repo.yaml` (or with `repo_add`/`repo_update`, or `--pr-assignees "jane.doe, @me"` on `eom repo add`/`update`, for a repository without `eom/`):

```yaml
pr_assignees:
  - "@me"        # the account gh or glab is signed in as; keep the quotes, YAML needs them
  - jane.doe
```

- **Not set, or nobody.** Without the setting (or with `null`), it's `["@me"]`. `[]` leaves new pull requests to nobody; on the command line that is `none`, and `""` clears the setting.
- **Who can be named.** Up to 10 people, by username; not a team, a group or an app. GitHub can assign those with access to the repository. On GitLab, EO Mini assigns only the project's members, its groups' included. GitLab Free keeps one assignee on a merge request; EO Mini sends them in the order of the list.
- **Nobody holds up the pull request.** Assigning comes right after it opens. Somebody who has no access, or whom the account `gh` or `glab` is signed in as may not assign, is left off, and the others go on. `publish`'s entry and the `pr_opened` line in `eom log <KEY>` list who was assigned (`assignees`) and who wasn't, with why (`assignees_left_off`). `eom doctor` says who new pull requests are assigned to, and names somebody who can't be.
- **A bot's account.** When `gh` or `glab` is signed in with an app's token, there's no person behind `@me`, so the pull request opens with nobody assigned; a bot that is an ordinary account is assigned like a person. Name the people instead, or `[]`.
- **Only as it opens.** A pull request that is already open keeps the assignees it has, and so does one somebody else opened from the item's branch. If `publish` was cut short right after it opened the pull request, its retry assigns it.
- **When it applies.** To items filed after the change: an open item keeps the settings it started with, from its base commit. Without the setting, an item that was open before EO Mini assigned pull requests gets its own assigned to the person too.

It isn't the list of `reviewers`, whom EO Mini asks for a review. A name that can't be a username is reported by `eom validate` and `eom doctor` as `pr-assignees`, and `repo_add` and `repo_update` refuse it. A binary older than this setting refuses an `eom/` file that has it.

### What a failed check brings back

`watch-pr`'s `checks_failed` sends the item back with each failing check on the pull request's head commit: its name, how it ended, what its CI wrote on it and its address. For a job of the forge's own CI (GitHub Actions, GitLab CI) the end of its log, up to 3,500 bytes, goes with it, so the worker sees the error without opening the page.

- **On GitHub** the log stops where the failed step ends, since the cleanup after it would push the error out, and the times in front of its lines are left out.
- **Which checks have a log.** Another app's check and a commit status (many Jenkins setups) come with what they wrote and their address only. So does a job whose log can't be read: GitHub deletes logs after a while (90 days by default), and a fine-grained token needs read access to Actions.
- **At most 8 logs** go with one report. When more jobs fail at once, the rest say that their log was left out.
- **It's outside text**, marked as such in the brief, and what looks like a secret is redacted like in every job's output.

### Whose comments turn into work

`watch-pr` turns pull request comments and reviews into work when they come from the person (the account `gh` or `glab` is signed in as) or from anyone who can push to the repository. A repository can name more people or bots, such as a review bot, with `act_on_comments_from`, in `eom/project.yaml` or `eom/repo.yaml` (or with `repo_add`/`repo_update`, or `--act-on-comments-from` on `eom repo add`/`update`, for a repository without `eom/`):

```yaml
act_on_comments_from:
  - jane.doe
  - "review-app[bot]"
```

- **It only adds.** The list never replaces or narrows the default: everyone who can push to the repository counts exactly as before, whether or not the list is set and whether or not they're on it.
- **What a name on it does.** That person's or bot's comments and reviews are handled like those of someone who can push: in `delivery.yaml` they go to the planner, marked as other people's text, and the person approves its plan before anything changes or is answered. It gives them no other right. Every comment counts, a bot's summaries too.
- **Everyone else** is still only recorded as news (`pr_news` in `eom log <KEY>`).
- **Names.** GitHub or GitLab usernames, one by one; teams and groups can't be named. Upper and lower case don't matter, and nothing else is guessed. A GitHub app is written `name[bot]`: GitHub's page shows its name with a `bot` label beside it. Without `[bot]` the name is an account's, which may be someone else's, so it doesn't count for the app; the news then says which name to write. An app may sign its reviews and its inline comments with different names, so name each one the news shows. On GitLab a bot has an ordinary username.
- **When it applies.** To items filed after the change: an open item keeps the settings it started with, from its base commit. So a pull request that changes the list doesn't change it for itself.

It isn't the list of `reviewers`, whom EO Mini asks for a review and which is kept on each computer. A name that can't be a username is reported by `eom validate` and `eom doctor` as `act-on-comments-from`, and `repo_add` and `repo_update` refuse it. A binary older than this setting refuses an `eom/` file that has it.

### Replies in a review thread

"Same here" says nothing without the thread it stands in. So a new comment that answers in a review thread reaches the worker with the messages before it there. On GitLab that holds for every discussion; GitHub's conversation has no threads, so a comment there comes alone. In the brief:

```text
## ann on src/greet.rs:12 [comment i1007]
Earlier in this thread, oldest first:
> rev:
> This breaks when the name is empty.
>
> EO Mini, in the person's name:
> Fixed: an empty name now greets "there".
>
> [1 left out here, from stranger: EO Mini doesn't pass on their comments]
The new comment:
Same here.
```

- **Only the new comment is work.** The quoted messages are background, and the brief says so. They never bring an item back by themselves, and a comment that was reported once isn't reported again.
- **Whose messages are passed on.** The same people's whose comments turn into work (above), as it stands at that look, and EO Mini's own replies. Of anyone else's message the brief says only that there was one and from whom, never what it said; a worker that can't understand the new comment without it asks the person.
- **Several new replies in one thread** each come as a comment of their own. The first carries the thread, and each later one says which comment it follows.
- **Long threads.** A thread's first message and its newest are passed on, at most 10 in all, each up to 2,000 bytes, and at most 30,000 bytes for all threads in one report. The brief says how many it skipped.
- **Later briefs** of the item don't repeat the thread: its history has each reported comment, and the earlier messages only for the newest report.

### Links to pull requests in other repositories

When an item waited for one in another repository of the project (`blocked_by`), its pull request opens with a link to that item's pull request, above the description or the filled-in template, so a reviewer sees both:

```markdown
This change builds on work in another repository:

- https://github.com/acme/api/pull/12 (not merged yet when this one opened)
```

Nothing has to be set. It works between GitHub and GitLab too.

- **Which ones.** Every item it waited for directly, in another repository, whose pull request is open or merged as this one opens. One with no pull request yet, one closed without being merged, and one whose item was abandoned aren't linked. Neither is one in the same repository.
- **A repository fewer people can read is never named.** A link shows the other repository's name to everyone who can read the pull request. So a public repository's pull request links only to public ones, and an internal one's never to a private one. A private repository's pull request links to any the item waited for. A repository on a company's own server counts as public only for pull requests on that server. When EO Mini can't check, it leaves the link out. It also leaves out a link whose address one of your `secret_patterns` matches. The description then says nothing about it.
- **Only as it opens.** EO Mini doesn't change the description of an open pull request, so the words after a link say how the other one stood when this one opened, and a pull request that opens later isn't added. A `new_pr` gets its links anew.
- **What was left out.** `publish`'s entry and the `pr_opened` line in `eom log <KEY>` list the links (`linked_prs`) and the items without one, with why (`linked_prs_left_off`). A link never holds up the pull request.
- **Items from another computer.** An imported item doesn't bring along what it waited for, so a pull request it opens has no links.

The link closes and merges nothing. GitHub and GitLab may note in the other pull request that this one mentions it.

### The repository's own pull request template

When the repository has a pull request template (a merge request template on GitLab), the pull request opens with it filled in, in place of the description above. EO Mini calls no model, so the reviewer fills it in as part of its approval; no extra agent runs. Nothing has to be set, and no action file has to change: EO Mini adds this to the brief and the answer itself.

- **Which template.** On GitHub, `pull_request_template.md` (or `.txt`, or no extension) in `.github/`, the top folder or `docs/`, in that order. Without one, the files in a `PULL_REQUEST_TEMPLATE/` folder in any of the three. On GitLab, `Default.md` in `.gitlab/merge_request_templates/`, and without it the other `.md` files there. Upper and lower case don't matter. EO Mini reads them at the commit the item started from. When there are several and no default, the reviewer picks the one that fits, or none, and then EO Mini writes its own description. A template that is empty, over 20,000 bytes or looks like it holds a secret is passed over, and only the first ten of several are offered. Templates kept outside the repository (an organization's `.github` repository, a GitLab project's or group's settings) aren't read.
- **Who is asked.** A `reviewer` step whose action can answer `approved`, in a pipeline with a `publish` step, while the item has no pull request. A step of the project's own role that approves is asked only in a pipeline where no `reviewer` can. In a group, one member is asked: the first in `members` who fits this. If the group as a whole doesn't approve, what it filled in is dropped, and the next review fills it in again. The brief has `pull_request_template`: the template, what EO Mini recorded of the work (the commit messages, the checks it ran, the implementer's notes) and how to fill it in. The approval then carries `pr_description`: the `template`'s path, the filled `text`, and `ticked`, which names every ticked box with what shows it.
- **What EO Mini checks.** `submit` refuses an approval whose text ticks a box that `ticked` doesn't account for, looks like it holds a secret or, on GitLab, has a slash command (like `/merge`) that the template doesn't have. It can't tell whether the words are true: the brief tells the reviewer to say only what the record or the change shows, to write "not recorded" otherwise, and to leave unticked every box that speaks for a person, like an agreement or a check by hand.
- **When it isn't used.** A pipeline without a reviewer, and a new pull request (`new_pr`) for work committed after the first one opened, get EO Mini's own description. Later pushes never rewrite an open pull request's description.

EO Mini's own line and hidden marker still come after the text, and links to pull requests in other repositories (above) before it. `eom doctor` names the template it found on the base branch.

## Routing rules

| Code | Rule |
|---|---|
| `unrouted-result` | Every result a step can give has a route. |
| `unknown-result` | A route names a result the step can give. `waiting` (a watch with nothing new) is never routed, and `timed_out` only when the watch has `give_up_after`. |
| `unknown-target` | A route points at a step in the pipeline, or `$return`. |
| `backward-needs-cycles` | A step with a route to an earlier step also routes `cycles_exhausted`, so a loop always ends with a person. Not counted as backward: a step routing to itself (counted by `max_attempts`), routes out of a person step, and routes into a watch step. `$return` from a step that isn't a person step counts as possibly backward. |
| `return-required` | When two or more steps lead into a person step, its `retry` and `allow_finding` routes must be `$return`, so the item goes back where it came from. |
| `outside-text-to-person` | The results that carry other people's text (for `watch-pr`: `changes_requested`, `author_commented`, `others_commented`; for a project script, its `outside_text_results`) go to an agent step that plans the response, never straight to a person step or `$return`. |
| `outside-text-role` | Those results go to a role of the project's own only when its `access` is `read`: other people's text never comes first to a worker of yours that has a shell or can edit. |
| `first-step-done` | The first step isn't a done step. |
| `no-done-step` | The pipeline has a done step. |
| `done-has-routes` | A done step has no routes. |
| `unreachable-step` | (warning) Every step can be reached from the first. |
| `agent-choice-route` | (warning) While `agent_tries` isn't 0, a person step's `rework` goes to an agent step; otherwise the driver can't choose it there. |

## Step rules

| Code | Rule |
|---|---|
| `parse` | The file is YAML in this format, with no unknown fields. |
| `missing-field` | A field the kind needs is there (`role` and `action` for agent steps and for each member of a group, `members` for group steps, `run` for script and watch steps, `results` for person steps, `outcome` for done steps, `name` for the pipeline). |
| `empty-pipeline` | The pipeline has steps. |
| `bad-step-id`, `duplicate-step` | Step ids are lower-case names, each used once. |
| `unknown-kind`, `field-not-for-kind` | The kind is one of the six, and each field belongs to it. |
| `unknown-role`, `unknown-action` | Agent steps name a shipped role or one in `eom/roles/` that has no problems, and an action in `eom/actions/` or shipped with eom. |
| `role-verify` | A step of a project's own role with `access: read` or `run` has no `verify`: it leaves nothing to commit or check. |
| `role-edits-unchecked` | (warning) A step of a project's own role with `access: edit` has `verify`; without it nothing commits or checks the worker's edits. |
| `group-size` | A group has 2 to 8 members. |
| `bad-member-id`, `duplicate-member` | Member ids are lower-case names, each used once in the group. |
| `group-role` | A group's members only read: their role is `reviewer`, `planner` or one of the project's own with `access: read` or `run`. |
| `group-plan` | No member's action answers with a plan for the person to approve (`planned`, `planned_change`, `planned_reply`). |
| `group-precedence` | `precedence` lists each result the members can give once, and nothing else, with `approved` last. It may be left out when they can give only one result, or only `approved` and `changes_requested`. |
| `driver-step-verify` | A `driver` step has no `verify`: the driver never edits the worktree, so there's nothing to commit or check. |
| `bad-isolation`, `not-yet-available` | `isolation` is `in_session`; `sealed` isn't available yet. |
| `bad-run`, `unknown-script`, `script-kind-mismatch` | `run` is `eom:<name>@<version>` naming a shipped script and version, or the name of a project script with a manifest in `eom/scripts/`, and the script fits the step (a watch script on a watch step). |
| `bad-verify`, `unknown-check` | `verify` lists known checks, each once, and isn't empty. |
| `bad-limit` | `max_attempts` and `max_cycles` are at least 1. |
| `agent-tries-large` | (warning) `agent_tries` is 10 or less; it's a backstop, not a budget. |
| `bad-duration` | `every` and `give_up_after` are durations like `10m` or `2h`. |
| `bad-outcome`, `bad-cleanup` | A done step's outcome is success or abandoned; cleanup lists worktree and branch only. |
| `duplicate-result`, `reserved-result`, `bad-result-name` | A person step's results are lower-case names, each once, and none of the results EO Mini itself gives (like `failed`). |
| `tests-without-command` | (warning) A step verifies `tests` but `eom/project.yaml` has no `test_cmd`. |

## Action rules

An action (`eom/actions/<name>.yaml`) is what an agent step asks for: its results, the brief, and the JSON Schema the answer must match. A project action replaces the shipped one of the same name; `eom template show actions/<name>.yaml` prints a shipped one.

```yaml
name: review                         # the file's name
description: Review the item's last verified commit.
results: [approved, changes_requested]
handles: [handoff, answer, retry]    # the entries the brief is written for
brief: |
  You are reviewing {{item.key}}: {{item.title}} ...
schema:                              # JSON Schema of the answer; `result` must be one of `results`
  type: object
  required: [result, summary]
  ...
```

`result_field` names the answer field that holds the result, `result` by default.

`handles` lists the kinds of entry, why an item is at the step, that the brief is written for: `first_run` (the item's first step), `handoff` (the step before finished), `answer` (the person answered a worker's question), `rework` (the person asked for rework, with instructions), `retry` (the person asked to try again), `verify_failed`, `changes_requested`, `conflict` (a merge left conflict markers), `review_changed`, `checks_failed` (CI failed on the PR), `approved_plan` (the person approved a planner's plan), `plan_approved` (the person approved the driver's plan for the item), `plan_changes` (the person asked for changes to the driver's plan), `secret_finding`, `pr_comments`, `publish_blocked` (publish found a secret or a large file) and `script_text` (a project script reported text from outside the project).

A brief can use these placeholders: `{{item.key}}`, `{{item.title}}`, `{{item.body}}`, `{{item.fields}}`, `{{workdir}}`, `{{base_branch}}`, `{{base_commit}}`, `{{last_verified_commit}}`, `{{review_range}}`, `{{entry}}` (why the item is here now), `{{history}}` (every earlier handoff on the item, oldest first), `{{leftovers}}`, `{{test_cmd}}` (the item's tests: the commands of the test profiles it picked, `none`, or the project's test command, or where to find one), `{{untrusted}}` (other people's text, marked as data) and `{{plan}}` (the plan the person approved, or the driver's later update of it, for the item, as a short section, or nothing when there's none). The shipped `implement`, `review`, `plan_comment_response` and `plan` actions use `{{history}}`; a project's own copy written before it existed still gets the history in the brief's `history` field. The shipped `implement` tells the implementer to run only the tests that cover the code it changed before it submits (none for an item whose tests are `none`), not the whole suite, since the `tests` check runs the item's tests and CI runs everything, and to say which tests it ran and which it couldn't run (no network in a Codex sandbox, say). The shipped `review` asks the reviewer to check the change against the item's whole history, not only the last round, and to flag anything public that is removed, renamed or changed in a way existing users would notice.

| Code | Rule |
|---|---|
| `action-parse` | The file is YAML in the action format. |
| `action-name` | `name` matches the file name. |
| `action-results`, `reserved-result`, `bad-result-name` | The action has results, each once, each a lower-case name that EO Mini doesn't use itself. |
| `unknown-entry-kind` | `handles` lists known entry kinds. |
| `empty-brief`, `unknown-placeholder` | The brief isn't empty and uses only known `{{placeholders}}`. |
| `schema-invalid` | `schema` is a valid JSON Schema. |
| `schema-results` | The schema requires the result field, and its `enum` (or `const`) is exactly the action's results. |

## Role rules

A role file (`eom/roles/<name>.yaml`) is described under "Your own roles".

| Code | Rule |
|---|---|
| `role-parse` | The file is YAML in the role format, with `name`, `description`, `access` (`read`, `run` or `edit`) and `instructions`, and no unknown fields. |
| `role-name` | `name` matches the file name, is lowercase letters, digits and hyphens starting with a letter (at most 40), and isn't a shipped role. |
| `role-description`, `role-instructions` | `description` is one line of at most 300 characters, and `instructions` isn't empty. |

Its `skills` and `mcp_servers` follow `agent-extras`, below.

## Script rules

A project script (`eom/scripts/<name>.yaml` and its program) is described under "Project scripts".

| Code | Rule |
|---|---|
| `script-parse` | The manifest is YAML in the script format, with no unknown fields. |
| `script-name` | The file name is a lower-case name. |
| `script-program` | The program is there beside the manifest, is text, starts with a `#!` line, and that line doesn't end in a carriage return. |
| `script-results`, `reserved-result`, `bad-result-name` | The script has results, each once, each a lower-case name that EO Mini doesn't use itself. |
| `script-outside-text` | `outside_text_results` lists only the script's own results. |
| `bad-duration` | `time_limit` is a duration like `10m`, at most `6h`. |
| `script-secret`, `script-needs` | `secrets` are names `eom secret set` takes, and `needs` are program names. |

## Project rules

| Code | Rule |
|---|---|
| `project-missing`, `project-parse` | `eom/project.yaml` is there and in the right format. A repository whose settings EO Mini keeps (`eom repo add`) needs no `eom/`; `project-missing` is for one that lost its settings file: git still has it, or `eom/` holds other files. |
| `project-id`, `key-prefix`, `base-branch` | The project id is the one `eom init` wrote, the key prefix is an upper-case letter followed by up to 9 upper-case letters or digits, and the base branch isn't empty. |
| `repo-yaml-project` | (warning) `eom/repo.yaml`, in a repository of a project with several repositories, has no `project_id` or `key_prefix`: EO Mini's registry holds the project, and they're ignored there. `project-id` and `key-prefix` apply to `eom/project.yaml` only. |
| `test-profile` | Each name under `test_profiles` is lowercase letters, digits, `-` and `_` (at most 40), isn't `all` or `none` (built in), and has at least one command. |
| `pr-title` | `pr_title`, when set, is one line of at most 100 characters with `{title}` in it once, no placeholder other than `{ticket}`, and no GitLab draft mark (`Draft:`) in front. |
| `pr-labels` | Each label in `pr_labels` has a name, on one line, without a comma. |
| `pr-assignees` | `pr_assignees` has at most 10 names, each a GitHub or GitLab username or `"@me"`; not a team, a group or an app. |
| `setup-secrets` | Each name in `setup_secrets` is one `eom secret set` takes, isn't a variable the system or EO Mini sets for setup (`PATH`, `HOME`, `EOM_…`), and isn't in `verify.env` too. |
| `secret-patterns` | Each name under `secret_patterns` is lowercase letters, digits, `-` and `_` (at most 40), and its pattern is a regular expression on one line, of at most 1,000 characters, that needs some text to match, doesn't match ordinary text, and doesn't hold a real token. |
| `act-on-comments-from` | Each name in `act_on_comments_from` is a GitHub or GitLab username, or a GitHub app's as `name[bot]`; not a team or a group. |
| `agent-extras` | (also for `skills` and `mcp_servers` in a role file) Each role under `agents` is lowercase letters, digits, `-` and `_`; each skill is letters, digits, `-`, `_` and `.` (or `plugin:skill`); each MCP server is letters, digits, `-` and `_` and isn't EO Mini's own; and nothing is named twice in one list. |
| `agent-extras-role` | (warning) A role under `agents` is one EO Mini ships or one `eom/roles/` defines; no step can name any other, so its extras reach no worker. |
| `bad-path` | `verify.copy`, `verify.keep` and `verify.setup_inputs` are paths inside the repository. |
| `unknown-cache`, `unknown-hook`, `bad-env` | `verify.caches` names caches EO Mini knows (npm, cargo, go, pip, gradle, maven), `verify.hooks` names only `pre-commit` and `commit-msg`, and `verify.env` holds environment variable names. |
| `bad-size-limit` | `verify.size_limit_mb` is at least 1. |
| `bad-github-repo` | `github_repo`, when set, names a GitHub repository as `owner/name`. |
| `bad-forge` | `forge`, when set, has a `repo` path that fits its forge (`owner/name` on GitHub, `group/name` or deeper on GitLab), a `host` that is a bare host name, and no `kind` other than `github` beside `github_repo`. |
| `forge-kind-missing` | (warning) `forge` has no `kind` and its `host` isn't one EO Mini recognises by name, so the forge comes from `origin`'s host alone. |
| `allowed-findings-parse`, `bad-fingerprint` | `eom/allowed-findings.yaml` is in the right format, and each fingerprint is 16 hexadecimal characters, as `eom decide --for-future-items` writes them. |
| `no-sandbox` | (warning) `verify.sandbox` is off, so setup and tests run in the person's normal environment. |
| `no-pipelines`, `default-pipeline` | There's at least one pipeline, and `default_pipeline` names one. In a repository without `eom/`, that's one EO Mini ships. |
| `unreadable` | Every file can be read. |
