---
name: eom-projects
description: Read an EO Mini project and its repositories, pick the repository a piece of work belongs in, say how the work will be delivered, and add or change projects and repositories when the person asks. Use before filing work in a project with more than one repository, and when the person asks about or wants to change their EO Mini projects ("which repo would this go in?", "add the web client to the Shop project").
---

# EO Mini projects

An EO Mini project is a set of repositories with one item list. Each repository has a name and a description that says what lives in it. The session can start in any folder; the project's items are worked in worktrees in the project's worktree folder, one folder per repository.

## Reading the project

- Call `project_read` before you file work, and decide from what it says, not from folder names. It gives the project's description, each repository's description, path, GitHub repository, base branch, pipelines and anything that's wrong with it.
- When the session has no project yet (`next` answers `no_project`), call `project_list`, ask the person which project they mean, and call `project_use` with it. Never pick one for them.
- If `project_read` lists problems (a repository with no description, a missing path, a remote that doesn't match), tell the person in a line before you file work there.

## Picking the repository

- Match the person's request against each repository's description.
- When one repository plainly fits, use it as `repo` in `item_create` and tell the person which in one line ("This goes in `web`, the browser client.").
- When two repositories could fit, or none does, ask the person which one before you call `item_create`. Never guess between them.
- Work that spans repositories is one item per repository. File them in the order they should merge, and pass the earlier item's key in `blocked_by`, so the later one starts once the earlier one is merged. Say so to the person: "Two items: `api` first, then `web` once that's merged." Within one repository, work that builds on an unmerged item can instead wait for a step of it (`{item, step}`), which stacks the later item's branch and PR on the earlier one.

## Saying how the work is delivered

Before or right after you file an item, tell the person in a line how it will end, using `project_read`'s line for the pipeline the item runs (`default_pipeline` unless you pass another):

- `delivery` pushes without asking and ends in a pull request on the repository's GitHub repository, ready for review, then the PR watch; it asks before each push only where the person asked for that (`ask_before_push`). The first pull request in a repository asks the person who should review that repository's pull requests; `project_read` shows `reviewers` as null until then. If the person names reviewers (or says nobody) while filing work, set them with `repo_update` and their words as `quote`, so EO Mini doesn't ask.
- Any other pipeline: say what `project_read`'s line says. A repository may still have `minimal`, a local pipeline EO Mini shipped until December 2026; its work stays on a local branch and nothing is pushed.

## Changing projects

- Add or change a project or repository (`project_create`, `project_update`, `repo_add`, `repo_update`, `repo_remove`) only when the person asks.
- A repository's test profiles (`test_profiles`: a name for each set of test commands an item can run in place of the whole suite, like `core: cargo test -p core`) are set like its other settings, only when the person asks: in its `eom/` file, or with `repo_add`/`repo_update` when it has none. `all` and `none` are built in.
- When the person wants EO Mini to act on a review bot's comments, or on those of someone who can't push to the repository, that is `act_on_comments_from`, set the same way: a list of usernames, a GitHub app as `name[bot]`. It only adds: everyone who can push counts without being on it. `reviewers` is another list, the people asked for a review.
- When the person wants labels on the pull requests EO Mini opens, that is `pr_labels`, set the same way: a list of labels the repository already has, since EO Mini creates none.
- EO Mini assigns the pull requests it opens to the person (the account `gh` or `glab` is signed in as). When they want somebody else there, or nobody, that is `pr_assignees`, set the same way: a list of usernames, where `"@me"` is the person, or `[]` for nobody. `reviewers` is another list.
- When setup has to install private packages with a token, that is `setup_secrets`, set the same way: the names of saved secrets, like `NPM_TOKEN`, that the setup command gets as environment variables. The tests don't get them. Never ask for a token's value or take one in chat: tell the person to save it in a terminal in the repository with `eom secret set NPM_TOKEN`, on each computer that runs its items. Say that setup runs each item's code before it's reviewed, so the token should be one that can only read packages.
- When the person wants the secret scan to catch something of theirs too, like their company's token format or internal host names, that is `secret_patterns`: a name and a regular expression for each. Write the expression from what they say such a secret looks like, never from a real one. With `repo_update` it's kept on this computer, with or without `eom/`; in the repository's `eom/` file everyone who works on it gets it, and everyone who can read the repository can read it. For a name that is itself internal, suggest this computer.
- Extra skills and MCP servers for EO Mini's workers are set under `agents` in a repository's `eom/` file; the `eom-agents` skill covers changing them.
- Show them the change first: the project or repository, each setting and its new value. Make it only on their yes, and pass their own words as `quote`.
- Never invent a description. If one is missing, ask the person for it, in their words.
- A repository that keeps its settings in `eom/repo.yaml` or `eom/project.yaml` takes them from that file, so `repo_update` refuses them, but for `secret_patterns` and `reviewers`; the file is changed like any other committed file, on the person's yes.
- `repo_remove` is refused while the repository has items open; tell the person which ones.
- From a terminal, the person can do the same with `eom project create`, `eom project update`, `eom repo add`, `eom repo update` and `eom repo remove`, and see everything with `eom project list` and `eom project show`.

## The worktree folder

Workers edit item worktrees in the project's worktree folder (`project_read` gives it), outside the repositories. The agent host has to allow that folder. If a worker can't edit there, tell the person to run `eom doctor`, which says what's missing: for Claude Code, `eom permissions` shows the rules and adds them with `--write` on their yes; for Codex, `eom install --agent codex --allow-worktree-folder` adds the folder to its sandbox on their yes, or with EO Mini's Codex plugin `eom install --agent codex --user --allow-worktree-folder`, run in a repository of the project.
