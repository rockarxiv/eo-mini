# Pipelines and what `eom validate` checks

A pipeline is a YAML file in `eom/pipelines/`. Its steps run in the order listed; each step ends with a **result**, and the step's `routes` say which step comes next for each result. The design behind this is [plan §5](plan.md#5-pipelines). This page is the reference for the file format and for every rule `eom validate` checks.

`eom validate` checks `eom/project.yaml`, every file in `eom/pipelines/`, every file in `eom/actions/` and every manifest in `eom/scripts/`. `eom validate FILE…` checks the named files; `eom validate --builtin` checks the pipelines and actions shipped in the binary. Exit code 0 means no errors (warnings may be printed), 1 means errors, 2 means there's no project here. Each finding ends with its code in brackets, like `[unrouted-result]`; `--json` gives the same findings as data.

## The format

```yaml
name: Delivery
max_cycles: 6            # backward moves allowed since a person last decided (default 6)
agent_tries: 3           # retry and rework choices the driver may make on failed jobs (default 3, 0 turns it off)
steps:
  - id: implement        # lower case letters, digits and hyphens
    kind: agent          # agent | script | watch | person | done
    ...
    routes: { done: review, needs_input: needs-attention, ... }
```

| Kind | Fields | Results it can give |
|---|---|---|
| `agent` | `role` (implementer, reviewer, planner), `action`, optional `isolation` (`worktree`; `sealed` is an optional backlog item), `verify`, `max_attempts` | the action's results, `needs_input`, `attempts_exhausted`; with `verify`, also `verify_failed` and `failed`; with `isolation: sealed`, `failed` |
| `script` | `run` (`eom:<name>@<version>`, or a project script's name), `verify`, `max_attempts` | the script's results, `failed`; with `verify`, `verify_failed`; with `max_attempts`, `attempts_exhausted` |
| `watch` | `run` (a watch script), `every` (default 10m), `give_up_after` | the script's results, `failed`; with `give_up_after`, `timed_out` |
| `person` | `question`, `results` | exactly the `results` listed |
| `done` | `outcome` (success, abandoned), `cleanup` (worktree, branch) | none |

Agent, script and watch steps also take `agent_judges: false`, which keeps their failed jobs with the person (see below).

Any step that can move back may also route `cycles_exhausted`. A route's target is a step id or `$return`, which sends the item back to the step that sent it here.

`verify` lists checks EO Mini runs on the step's work: `commit`, `staged-files`, `secret-scan`, `no-rule-edits`, `agent-config-edits`, `tests`. When a worker submits on such a step, EO Mini commits the worktree with the worker's commit message and runs the checks on that commit; a failing check answers `verify_failed`, a problem in the job itself `failed`. Phase 1 runs every check but `secret-scan` (phase 2), on `agent` steps only, and `staged-files` only warns about large files.

Shipped scripts: `worktree@1`, `sync@1`, `sync@2`, `publish@1`, `publish@2`, `ready-pr@1`, `reply-pr@1`, `reopen-pr@1`, `cleanup@1`, and the watch script `watch-pr@1`. A project's own scripts are in [scripts.md](scripts.md).

`sync@2` binds a reviewer's approval to what goes out. When a reviewer answers `approved`, the item records the commit it approved. If `sync@2` later merges something (a collaborator's push, the base branch) that changes the item's diff against its base branch, it answers `review_changed` instead of `synced`, and `delivery.yaml` routes that back to `review`. Merging only base branch changes to files the item doesn't touch keeps the same diff, so it answers `synced`. The diffs are compared file by file, by each changed file's content before and after (its blob ids and mode), so a change that is only whitespace, an edit moved to another place in the file, or a base change inside a file the item changes, goes back to review. A submodule's pointer counts like a file, even where the repository's settings hide submodule changes from diffs. Items started on `sync@1` keep it and its two results.

`publish@2` never opens a regular pull request on its own. Where the repository doesn't allow drafts, `publish@1` opened a regular PR in their place, which asks for review straight away. `publish@2` pushes the branch and answers `drafts_unsupported` instead, and `delivery.yaml` routes that to the `no-drafts` person step: `regular_pr` runs `publish` again, which then opens a regular PR and answers `opened_regular`, recorded like `opened` (the pushed commit, the settled outbox entry and the PR-opened event); `rework` and `abandon` work as elsewhere. A project that is fine with regular PRs there sets `regular_pr_without_drafts: true` in `eom/project.yaml`, and `publish@2` opens one without asking. Items started on `publish@1` keep it.

`publish@3` opens a regular pull request, ready for review, as soon as the branch is pushed, and answers `opened`; it never opens a draft, so there's no `mark-ready` on the way. If someone makes the PR a draft on GitHub later, it answers `pushed_draft` or `unchanged_draft` as before, and `delivery.yaml` sends that to `mark-ready`. `regular_pr_without_drafts` no longer matters for it. After `opened`, `delivery.yaml` runs `eom:request-reviewers@1`: with the repository's reviewers set, it asks GitHub for their review (leaving out the PR's own author) and answers `requested`; with "no reviewers" set, it answers `none`; when the person was never asked, it answers `ask`, and the `choose-reviewers` person step asks them once. Their `reviewers` answer (logins or `org/team`, separated by commas) or `no_reviewers` is kept for the repository in the registry on this computer, not in `eom/`, and `request-reviewers` runs again. Items started on `publish@1` or `publish@2` keep them.

## Failed jobs the driver judges

When a job fails and the step routes `failed` to a person step, the driver reads the failure first and may choose for the person ([plan §12](plan.md#12-person-decisions)). It may choose `retry` where the person step routes `retry` to `$return` or to the step that failed, and `rework` where it routes `rework` to an agent step; otherwise it leaves the question to the person with its reason (`ask_person`). It never chooses another result, and it never judges a worker's question, a loop limit, a secret finding, a PR the person has to decide on, or a sandbox that couldn't start. A project script is retried only when its manifest says `safe_to_repeat: true`.

`agent_tries` caps the driver's `retry` and `rework` choices on an item since the person last decided. Past it, the person gets the question with every earlier choice and its reason. An agent's choice resets no loop count, and its route out of the person step counts as a backward move, so `max_cycles` also bounds it. `eom log` and `eom status` show each choice and why.

## Routing rules

| Code | Rule |
|---|---|
| `unrouted-result` | Every result a step can give has a route. |
| `unknown-result` | A route names a result the step can give. `waiting` (a watch with nothing new) is never routed, and `timed_out` only when the watch has `give_up_after`. |
| `unknown-target` | A route points at a step in the pipeline, or `$return`. |
| `backward-needs-cycles` | A step with a route to an earlier step also routes `cycles_exhausted`, so a loop always ends with a person. Not counted as backward: a step routing to itself (counted by `max_attempts`), routes out of a person step, and routes into a watch step. `$return` from a step that isn't a person step counts as possibly backward. |
| `return-required` | When two or more steps lead into a person step, its `retry` and `allow_finding` routes must be `$return`, so the item goes back where it came from. |
| `outside-text-to-person` | The results that carry other people's text (for `watch-pr`: `changes_requested`, `author_commented`, `others_commented`; for a project script, its `outside_text_results`) go to a planner step, never straight to a person step or `$return`. |
| `first-step-done` | The first step isn't a done step. |
| `no-done-step` | The pipeline has a done step. |
| `done-has-routes` | A done step has no routes. |
| `unreachable-step` | (warning) Every step can be reached from the first. |
| `agent-choice-route` | (warning) While `agent_tries` isn't 0, a person step's `rework` goes to an agent step; otherwise the driver can't choose it there. |

## Step rules

| Code | Rule |
|---|---|
| `parse` | The file is YAML in this format, with no unknown fields. |
| `missing-field` | A field the kind needs is there (`role` and `action` for agent steps, `run` for script and watch steps, `results` for person steps, `outcome` for done steps, `name` for the pipeline). |
| `empty-pipeline` | The pipeline has steps. |
| `bad-step-id`, `duplicate-step` | Step ids are lower-case names, each used once. |
| `unknown-kind`, `field-not-for-kind` | The kind is one of the five, and each field belongs to it. |
| `unknown-role`, `unknown-action` | Agent steps name a shipped role and an action in `eom/actions/` or shipped with eom. |
| `bad-isolation`, `not-yet-available` | `isolation` is `worktree`; `sealed` isn't available (it's an optional backlog item). |
| `bad-run`, `unknown-script`, `script-kind-mismatch` | `run` is `eom:<name>@<version>` naming a shipped script and version, or the name of a project script with a manifest in `eom/scripts/` ([scripts.md](scripts.md)), and the script fits the step (a watch script on a watch step). |
| `bad-verify`, `unknown-check` | `verify` lists known checks, each once, and isn't empty. |
| `bad-limit` | `max_attempts` and `max_cycles` are at least 1. |
| `agent-tries-large` | (warning) `agent_tries` is 10 or less; it's a backstop, not a budget. |
| `bad-duration` | `every` and `give_up_after` are durations like `10m` or `2h`. |
| `bad-outcome`, `bad-cleanup` | A done step's outcome is success or abandoned; cleanup lists worktree and branch only. |
| `duplicate-result`, `reserved-result`, `bad-result-name` | A person step's results are lower-case names, each once, and none of the results EO Mini itself gives (like `failed`). |
| `tests-without-command` | (warning) A step verifies `tests` but `eom/project.yaml` has no `test_cmd`. |

## Action rules

An action (`eom/actions/<name>.yaml`) is what an agent step asks for: its results, the brief, and the JSON Schema the answer must match. A project action replaces the shipped one of the same name.

A brief can use these placeholders: `{{item.key}}`, `{{item.title}}`, `{{item.body}}`, `{{item.fields}}`, `{{workdir}}`, `{{base_branch}}`, `{{base_commit}}`, `{{last_verified_commit}}`, `{{review_range}}`, `{{entry}}` (why the item is here now), `{{history}}` (every earlier handoff on the item, oldest first), `{{leftovers}}`, `{{test_cmd}}` (the project's test command, or where to find one) and `{{untrusted}}`. The shipped `implement`, `review` and `plan_comment_response` actions use `{{history}}`; a project's own copy written before it existed still gets the history in the brief's `history` field. The shipped `implement` tells the implementer to run the project's whole test suite before it submits, and to say which tests it couldn't run (no network in a Codex sandbox, say). The shipped `review` also asks the reviewer to flag anything public that is removed, renamed or changed in a way existing users would notice.

| Code | Rule |
|---|---|
| `action-parse` | The file is YAML in the action format. |
| `action-name` | `name` matches the file name. |
| `action-results`, `reserved-result`, `bad-result-name` | The action has results, each once, each a lower-case name that EO Mini doesn't use itself. |
| `unknown-entry-kind` | `handles` lists known entry kinds. |
| `empty-brief`, `unknown-placeholder` | The brief isn't empty and uses only known `{{placeholders}}`. |
| `schema-invalid` | `schema` is a valid JSON Schema. |
| `schema-results` | The schema requires the result field, and its `enum` (or `const`) is exactly the action's results. |

## Script rules

A project script (`eom/scripts/<name>.yaml` and its program) is described in [scripts.md](scripts.md).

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
| `project-missing`, `project-parse` | `eom/project.yaml` is there and in the right format. |
| `project-id`, `key-prefix`, `base-branch` | The project id is the one `eom init` wrote, the key prefix is an upper-case letter followed by up to 9 upper-case letters or digits, and the base branch isn't empty. |
| `repo-yaml-project` | (warning) `eom/repo.yaml` (phase 6) has no `project_id` or `key_prefix`: EO Mini's registry holds the project, and they're ignored there. `project-id` and `key-prefix` apply to `eom/project.yaml` only. |
| `bad-path` | `verify.copy`, `verify.keep` and `verify.setup_inputs` are paths inside the repository. |
| `unknown-cache`, `unknown-hook`, `bad-env` | `verify.caches` names caches EO Mini knows (npm, cargo, go, pip, gradle, maven), `verify.hooks` names only `pre-commit` and `commit-msg`, and `verify.env` holds environment variable names. |
| `bad-size-limit` | `verify.size_limit_mb` is at least 1. |
| `bad-github-repo` | `github_repo`, when set, names a GitHub repository as `owner/name`. |
| `allowed-findings-parse`, `bad-fingerprint` | `eom/allowed-findings.yaml` is in the right format, and each fingerprint is 16 hexadecimal characters, as `eom decide --for-future-items` writes them. |
| `no-sandbox` | (warning) `verify.sandbox` is off, so setup and tests run in the person's normal environment. |
| `no-pipelines`, `default-pipeline` | There's at least one pipeline, and `default_pipeline` names one. |
| `unreadable` | Every file can be read. |
