use std::io::IsTerminal;
use std::path::{Path, PathBuf};
use std::process::ExitCode;

use clap::{Parser, Subcommand};

use eom::commands::{self, exit};
use eom::contract::{self, CONTRACT_ENV};
use eom::engine::Engine;
use eom::{actions, claude, doctor, gc, ids, init, jobs, mcp, stats, validate};

#[derive(Parser)]
#[command(
    name = "eom",
    version = eom::VERSION,
    long_version = long_version(),
    about = "EO Mini (working name): the control for a pipeline that your agent session drives",
    propagate_version = true
)]
struct Cli {
    /// The contracts the caller supports, like 1 or 1-2. The plugin's shim sets
    /// this; eom refuses to run outside it.
    #[arg(long, global = true, env = CONTRACT_ENV, value_name = "RANGE", hide_env_values = true)]
    contract_range: Option<String>,

    #[command(subcommand)]
    command: Command,
}

fn long_version() -> &'static str {
    Box::leak(
        commands::version_line()
            .trim_start_matches("eom ")
            .to_string()
            .into_boxed_str(),
    )
}

#[derive(Clone, Copy, clap::ValueEnum)]
enum AgentHost {
    Codex,
    Claude,
}

// One value, made once per run: `eom repo`'s many options taking room in it
// cost nothing.
#[allow(clippy::large_enum_variant)]
#[derive(Subcommand)]
enum Command {
    /// Record this binary's path for the plugin and migrate every project store.
    Install {
        /// Also set up an agent host in this repository. `codex` writes the
        /// project's .codex/config.toml entry, agent files and skills.
        /// `claude` writes the project's own worker agents in .claude/agents/
        /// for the roles eom/'s `agents` gives skills or MCP servers.
        #[arg(long, value_enum, value_name = "HOST")]
        agent: Option<AgentHost>,
        /// With `--agent codex`: let Codex's sandbox write in the project's
        /// worktree folder (writable_roots in your Codex config). Only with
        /// the person's yes.
        #[arg(long, requires = "agent")]
        allow_worktree_folder: bool,
        /// With `--agent codex`: for the Codex plugin, write only the worker
        /// agents, to your own Codex folder (~/.codex/agents), and nothing in
        /// the repository. Once per machine.
        #[arg(long, requires = "agent")]
        user: bool,
        #[arg(long)]
        json: bool,
    },
    /// Download the newest release, check its checksum, replace this eom and the tray beside it, and migrate the stores.
    #[command(name = "self-update")]
    SelfUpdate {
        /// A release tag, like v0.2.0 (default: the newest release).
        #[arg(long, value_name = "TAG")]
        tag: Option<String>,
        /// Install from a release tarball on disk, with its .sha256 file beside it.
        #[arg(long, value_name = "TARBALL", conflicts_with_all = ["tag", "check"])]
        from: Option<PathBuf>,
        /// Only say whether a newer release is out.
        #[arg(long)]
        check: bool,
        /// Reinstall the same release, or install one that drops a script version items in flight use.
        #[arg(long)]
        force: bool,
        #[arg(long)]
        json: bool,
    },
    /// Remove eom and the path it recorded. Shows what it would do unless you pass --yes.
    Uninstall {
        /// Do it.
        #[arg(long)]
        yes: bool,
        /// Remove the recorded path but keep the binary.
        #[arg(long)]
        keep_binary: bool,
        #[arg(long)]
        json: bool,
    },
    /// List the shipped scripts this eom carries (self-update asks the new binary).
    #[command(hide = true)]
    ShippedScripts,
    /// Bring every project store up to this version's schema.
    Migrate {
        #[arg(long)]
        json: bool,
    },
    /// Set up EO Mini in the current git repository.
    Init {
        /// The project's test command, run on every commit EO Mini makes. Empty for none.
        #[arg(long, value_name = "CMD")]
        test_cmd: Option<String>,
        /// The command that prepares a new worktree, like `npm ci`. Empty for none.
        #[arg(long, value_name = "CMD")]
        setup_cmd: Option<String>,
        /// The branch items start from (default: the remote's default branch).
        #[arg(long, value_name = "BRANCH")]
        base: Option<String>,
        /// The prefix of item keys, like EOM for EOM-12.
        #[arg(long, value_name = "PREFIX")]
        key_prefix: Option<String>,
        /// An untracked file the tests need, copied into the verify checkout. Repeatable.
        #[arg(long, value_name = "PATH", conflicts_with = "no_verify_copy")]
        verify_copy: Vec<String>,
        /// Copy no untracked files into the verify checkout, without asking.
        #[arg(long)]
        no_verify_copy: bool,
        /// Ask nothing; use the options given and what eom detects.
        #[arg(long, short = 'y')]
        yes: bool,
        /// Run setup and tests without the OS sandbox, for a machine that has none.
        #[arg(long)]
        no_sandbox: bool,
        /// Don't run the setup and tests once under the sandbox.
        #[arg(long)]
        no_dry_run: bool,
        /// A git hook (pre-commit, commit-msg) to run as a verify check. Repeatable.
        #[arg(long, value_name = "HOOK")]
        run_hook: Vec<String>,
        /// Write `delivery.yaml` with an `approve-push` step, so each push
        /// waits for your yes. Without it, EO Mini pushes each verified,
        /// scanned commit on its own.
        #[arg(long)]
        ask_before_push: bool,
        #[arg(long)]
        json: bool,
    },
    /// Check pipelines, actions and project.yaml against EO Mini's rules.
    Validate {
        /// Files to check. Without any, checks the project's eom/ folder.
        files: Vec<PathBuf>,
        /// Check the pipelines and actions built into this binary instead.
        #[arg(long, conflicts_with = "files")]
        builtin: bool,
        #[arg(long)]
        json: bool,
    },
    /// Show the project's items and the decisions waiting for you.
    Status {
        #[arg(long)]
        json: bool,
    },
    /// Show the event log, for one item or the whole project.
    Log {
        /// An item key, like EOM-12.
        item: Option<String>,
        #[arg(long)]
        json: bool,
    },
    /// What EO Mini has done, in numbers: items finished, problems the
    /// reviewer and the tests caught before a pull request, tries and review
    /// rounds. For every project and repository, or for one project,
    /// repository or item.
    Stats {
        /// One item, like EOM-12.
        item: Option<String>,
        /// Only this project, by name or id, with a line for each item.
        #[arg(long, value_name = "NAME")]
        project: Option<String>,
        /// Only the repositories of this name, with a line for each item.
        #[arg(long, value_name = "NAME", conflicts_with = "item")]
        repo: Option<String>,
        /// Everything as JSON, each item included.
        #[arg(long)]
        json: bool,
    },
    /// Check the setup and say what to fix.
    Doctor {
        #[arg(long)]
        json: bool,
    },
    /// What each agent session's `eom mcp` saw of its host: the client, whether
    /// it ran outside the host's sandbox, and the tools it was called with
    /// (the phase 3 experiment, docs/watches.md).
    Hosts {
        /// How many runs to show, newest first.
        #[arg(long, default_value_t = 20)]
        limit: usize,
        #[arg(long)]
        json: bool,
    },
    /// List an item's logs: each job's run log (what its script got, the git
    /// and gh commands it ran, what it wrote) and the kept logs of failed
    /// verify commands.
    Logs {
        /// The item, like EOM-12.
        item: String,
        /// Print the newest log, without terminal color codes.
        #[arg(long)]
        last: bool,
        /// Show the output of the item's tests while they run, until the run
        /// ends: the setup, the tests and the hooks, a line at a time, with
        /// what looks like a secret hidden. Waits for the next run when none
        /// is under way. Ctrl-C stops watching, not the tests.
        #[arg(long, conflicts_with_all = ["last", "json"])]
        follow: bool,
        #[arg(long)]
        json: bool,
    },
    /// The log of MCP tool calls EO Mini answered here, newest first: what
    /// each agent sent, what EO Mini answered (briefs, orders, replies to
    /// submit) and how long each took.
    Calls {
        /// Only the calls about this item, like EOM-12.
        item: Option<String>,
        /// Only the calls of this tool, like brief or submit.
        #[arg(long)]
        tool: Option<String>,
        /// How many calls to show.
        #[arg(long, default_value_t = 20)]
        limit: usize,
        /// Show only calls older than this call number.
        #[arg(long)]
        before: Option<i64>,
        /// The whole stored text of each call, as JSON.
        #[arg(long)]
        full: bool,
        #[arg(long)]
        json: bool,
    },
    /// Show an item's decisions: what EO Mini asked, what the person was
    /// shown, and what they chose, in their words.
    Decisions {
        /// The item, like EOM-12.
        item: String,
        #[arg(long)]
        json: bool,
    },
    /// Add a file to the item a worker is on, to show its result: a
    /// screenshot, a log. Pipe the bytes in, or give the path of a file the
    /// worker saved in the temp folder, which is deleted once it's copied.
    Attach {
        /// The worker's order token, from its prompt.
        #[arg(long)]
        token: String,
        /// What the file shows, in a sentence.
        #[arg(long)]
        note: String,
        /// The name it's kept under, like after.png (default: the file's own;
        /// needed for piped bytes). Its type comes from the name.
        #[arg(long)]
        name: Option<String>,
        /// The file, when it isn't piped in.
        path: Option<PathBuf>,
        #[arg(long)]
        json: bool,
    },
    /// Find items by their text or state, open the files an item carries, hand
    /// one to another computer, or carry on one that was handed to this one.
    Item {
        #[command(subcommand)]
        command: ItemCommand,
    },
    /// Show the Claude Code permission rules EO Mini proposes here, the
    /// project's worktree folder among them.
    Permissions {
        /// Add the missing rules to the settings file. Only with the person's yes.
        #[arg(long)]
        write: bool,
        /// Use your own Claude Code settings (~/.claude/settings.json), which
        /// every session reads, rather than .claude/settings.local.json in
        /// this folder (the repository's top inside one).
        #[arg(long)]
        user: bool,
        #[arg(long)]
        json: bool,
    },
    /// The projects EO Mini knows and their repositories.
    Project {
        #[command(subcommand)]
        command: ProjectCommand,
    },
    /// A project's repositories: add, change or remove one.
    Repo {
        #[command(subcommand)]
        command: RepoCommand,
    },
    /// Serve the MCP tools on stdin and stdout (the plugin starts this).
    Mcp {
        /// The project to work in, by name or id (default: EOM_PROJECT, else
        /// the registered repository or home folder the session starts in).
        #[arg(long, value_name = "NAME")]
        project: Option<String>,
    },
    /// Print a line when an item needs this session (the plugin's monitor runs this).
    Wait {
        /// How often to look, in milliseconds.
        #[arg(long, default_value_t = 5000, hide = true)]
        round_ms: u64,
        /// Stop after this many seconds with a line that says to start it
        /// again, for a host that ends a watch at a deadline (Claude Code's
        /// Monitor tool, 30 minutes at most). Without it, run until stopped.
        #[arg(long)]
        stop_after_secs: Option<u64>,
    },
    /// One round while no session is open: start due PR checks and queued
    /// jobs, and say which items need an agent or you. The OS timer runs it.
    Poll {
        /// Poll all enabled projects in the registry, from any folder.
        #[arg(long)]
        all: bool,
        /// One round, then exit (the only mode; the timer repeats it).
        #[arg(long)]
        once: bool,
        /// Show a desktop notification for each item announced.
        #[arg(long)]
        notify: bool,
        #[arg(long)]
        json: bool,
    },
    /// The global OS timer that runs `eom poll --all --once --notify` every 10 minutes.
    Timer {
        #[command(subcommand)]
        command: TimerCommand,
    },
    /// Answer a decision that's waiting for you.
    Decide {
        /// The decision's id, as `eom status` shows it.
        id: String,
        /// One of the decision's results.
        result: String,
        /// Words to go with it, for the worker that picks the item up.
        #[arg(long)]
        answer: Option<String>,
        /// With allow_finding: also allow the finding for every later item,
        /// by adding it to eom/allowed-findings.yaml (commit that file).
        #[arg(long)]
        for_future_items: bool,
        #[arg(long)]
        json: bool,
    },
    /// The model each agent role runs on, per host: list them, or set one.
    Models {
        #[command(subcommand)]
        command: Option<ModelsCommand>,
        #[arg(long)]
        json: bool,
    },
    /// How hard each agent role's worker thinks, per host: list it, or set it.
    Effort {
        #[command(subcommand)]
        command: Option<EffortCommand>,
        #[arg(long)]
        json: bool,
    },
    /// The prefix of new items' branches (<prefix>/<KEY>, eom by default):
    /// show it, or set it for every project, one project or one repository.
    BranchPrefix {
        #[command(subcommand)]
        command: Option<BranchPrefixCommand>,
        /// Show this project's and its repositories' prefixes too.
        #[arg(long, value_name = "PROJECT")]
        project: Option<String>,
    },
    /// Keep secrets for this project's scripts and setup, in the OS keyring.
    Secret {
        #[command(subcommand)]
        command: SecretCommand,
    },
    /// Give back an order whose worker ended without submitting, like `release` in MCP.
    Release {
        /// The order's token, like t_ab12cd34ef56.1.
        order: String,
        /// Why, in a few words.
        #[arg(long)]
        reason: Option<String>,
        /// The host's id for the worker that held the order, so the item's next lap can carry on with it.
        #[arg(long)]
        worker_id: Option<String>,
        #[arg(long)]
        json: bool,
    },
    /// Work with EO Mini's jobs.
    Job {
        #[command(subcommand)]
        command: JobCommand,
    },
    /// Prune archives older than 30 days and other leftovers.
    Gc {
        /// Say what would be pruned, and prune nothing.
        #[arg(long)]
        dry_run: bool,
        #[arg(long)]
        json: bool,
    },
    /// The project's own scripts in eom/scripts/.
    Script {
        #[command(subcommand)]
        command: ScriptCommand,
    },
    /// The reference for pipelines, actions and scripts: every step kind and
    /// field, every check, and each shipped script with what its results mean.
    Reference {
        #[command(subcommand)]
        command: Option<ReferenceCommand>,
    },
    /// The pipelines and actions this eom ships, for comparing with a
    /// repository's eom/ after an update.
    Template {
        #[command(subcommand)]
        command: TemplateCommand,
    },
    /// Run one shipped script, reading its input on stdin (jobs use this).
    #[command(hide = true)]
    ScriptRun {
        /// The script and its version, like worktree@1.
        script: String,
        /// The job's run log, for the git and gh commands the script runs.
        #[arg(long)]
        record: Option<PathBuf>,
    },
}

#[derive(Subcommand)]
enum ItemCommand {
    /// List the project's items, newest first, or only the ones that hold
    /// some text in their key, title, description or plan.
    List {
        /// The text to look for, as one phrase; case and line breaks are
        /// ignored.
        text: Option<String>,
        /// Only items in this repository, by its name in the project.
        #[arg(long, value_name = "NAME")]
        repo: Option<String>,
        /// open, blocked, done, active (open or blocked) or any.
        #[arg(long)]
        state: Option<String>,
        /// Only ended items with this outcome: success or abandoned.
        #[arg(long)]
        outcome: Option<String>,
        /// Only items with a pull request (true) or without one (false).
        #[arg(long, value_name = "true|false")]
        has_pr: Option<bool>,
        /// How many items to show, 100 at most.
        #[arg(long, default_value_t = eom::browse::PAGE_DEFAULT)]
        limit: usize,
        /// Read on from where the page before ended, as it says.
        #[arg(long)]
        cursor: Option<String>,
        #[arg(long)]
        json: bool,
    },
    /// Write an item to a file: its history, attached files, branch and the
    /// edits in its worktree. The item is paused here, so it isn't worked in
    /// two places. The file can be read by anyone who has it.
    Export {
        /// The item, like EOM-12.
        item: String,
        /// The file to write, or a folder to put it in (default: your
        /// Downloads folder, as EOM-12.eom-item). Never replaces a file.
        #[arg(long, value_name = "PATH")]
        to: Option<PathBuf>,
        #[arg(long)]
        json: bool,
    },
    /// Carry on an exported item in this clone of its repository. It arrives
    /// paused: look at it, then start it with `eom item resume`. Its commands
    /// and pipeline come from this repository, never from the file.
    Import {
        /// The file `eom item export` wrote.
        file: PathBuf,
        /// Only say what the file holds.
        #[arg(long)]
        check: bool,
        /// The project's repository to work it in, when it has more than one
        /// (default: the one of the same name).
        #[arg(long, value_name = "NAME", conflicts_with = "check")]
        repo: Option<String>,
        #[arg(long)]
        json: bool,
    },
    /// List the files on an item, the ones you attached and the ones its
    /// workers added, or save one to open it.
    Files {
        /// The item, like EOM-12.
        item: String,
        /// The file to save, by its name or id (default: list them).
        file: Option<String>,
        /// Where to save it, a folder or a new file (default: your Downloads
        /// folder). Never replaces a file.
        #[arg(long, value_name = "PATH", requires = "file")]
        to: Option<PathBuf>,
        #[arg(long)]
        json: bool,
    },
    /// Let a paused item go on: one you imported, exported or paused.
    Resume {
        /// The item, like EOM-12.
        item: String,
        /// Carry on an item here that was exported. Only when the export was
        /// never imported, or that copy was cancelled: two copies would push
        /// to the same branch.
        #[arg(long)]
        take_back: bool,
        #[arg(long)]
        json: bool,
    },
}

#[derive(Subcommand)]
enum ReferenceCommand {
    /// Only the shipped scripts: each `eom:<name>@<version>` and what each of its results means.
    Scripts {
        /// One script, like publish or eom:publish@3 (every version of it).
        name: Option<String>,
        #[arg(long)]
        json: bool,
    },
}

#[derive(Subcommand)]
enum TemplateCommand {
    /// List the shipped files, by their path under eom/.
    List {
        #[arg(long)]
        json: bool,
    },
    /// Print one shipped file as `eom init` would write it today.
    Show {
        /// Its path under eom/, like pipelines/delivery.yaml or actions/implement.yaml.
        file: String,
        /// For pipelines/delivery.yaml: the version with `approve-push`, which asks before each push.
        #[arg(long)]
        ask_before_push: bool,
    },
}

#[derive(Subcommand)]
enum ScriptCommand {
    /// List the project's scripts, with their hashes and whether items can run them yet.
    List {
        #[arg(long)]
        json: bool,
    },
    /// Run the working tree's copy of a project script once on a sample input, as a job would.
    Test {
        /// The script's name, as a step's `run:` names it.
        name: String,
        /// A JSON file to use as its input instead of the sample.
        #[arg(long)]
        input: Option<PathBuf>,
        #[arg(long)]
        json: bool,
    },
}

#[derive(Subcommand)]
enum ProjectCommand {
    /// List every project and its repositories.
    List {
        #[arg(long)]
        json: bool,
    },
    /// Show a project: this folder's, or the one named.
    Show {
        /// The project's name or id (default: the project this folder is in).
        name: Option<String>,
        #[arg(long)]
        json: bool,
    },
    /// Add a project with no repositories yet; add them with `eom repo add`.
    Create {
        /// The project's name: letters, digits, spaces, - and _.
        name: String,
        /// What the project is, so an agent can tell it from the others.
        #[arg(long)]
        description: String,
        /// Item keys start with it, like API for API-12.
        #[arg(long)]
        key_prefix: String,
        /// Where new items' worktrees go (default: in EO Mini's data folder).
        #[arg(long)]
        worktree_folder: Option<PathBuf>,
        /// A folder that isn't a repository but means this project, such as
        /// the parent of its checkouts. Repeat for more.
        #[arg(long = "home-folder")]
        home_folders: Vec<PathBuf>,
        #[arg(long)]
        json: bool,
    },
    /// Change a project's name, description, worktree folder or home folders.
    Update {
        /// The project's name or id (default: the project this folder is in).
        project: Option<String>,
        #[arg(long)]
        name: Option<String>,
        #[arg(long)]
        description: Option<String>,
        /// Applies to new items; "" goes back to the default.
        #[arg(long)]
        worktree_folder: Option<PathBuf>,
        /// Replaces the home folders. Repeat for more.
        #[arg(long = "home-folder")]
        home_folders: Vec<PathBuf>,
        /// Clears the home folders.
        #[arg(long, conflicts_with = "home_folders")]
        no_home_folders: bool,
        #[arg(long)]
        json: bool,
    },
}

#[derive(Subcommand)]
enum RepoCommand {
    /// Add a repository (its main checkout) to a project. It needs no
    /// `eom/` folder: without one its items run the shipped pipelines on
    /// the settings given here.
    Add {
        /// The repository's folder.
        path: PathBuf,
        /// Its name in the project, like `api` or `web`.
        #[arg(long)]
        name: String,
        /// What's in it, so an agent can tell which repository a piece of
        /// work belongs in: "the Go payments service and its migrations".
        #[arg(long)]
        description: String,
        /// The project, by name or id (default: this folder's).
        #[arg(long)]
        project: Option<String>,
        /// The branch items start from (default: the repository's default).
        #[arg(long)]
        base_branch: Option<String>,
        /// owner/name on GitHub (default: taken from origin).
        #[arg(long)]
        github_repo: Option<String>,
        /// The test command, for a repository without eom/.
        #[arg(long)]
        test_cmd: Option<String>,
        /// The setup command a fresh worktree runs, for a repository without eom/.
        #[arg(long)]
        setup_cmd: Option<String>,
        /// Secrets the setup command gets as environment variables, so it
        /// can install private packages, for a repository without eom/:
        /// names separated by commas, like NPM_TOKEN. Save each value with
        /// `eom secret set NPM_TOKEN`. The tests don't get them.
        #[arg(long, value_name = "NAMES")]
        setup_secrets: Option<String>,
        /// A test profile an item can pick in place of the whole suite, as
        /// NAME=COMMAND, for a repository without eom/. Repeatable; a name
        /// given twice runs both commands in turn.
        #[arg(long = "test-profile", value_name = "NAME=COMMAND")]
        test_profile: Vec<String>,
        /// The format of its pull request titles, for a repository without
        /// eom/, like "feat: {title} ({ticket})": the item's title, and its
        /// outside ticket or else its key.
        #[arg(long, value_name = "FORMAT")]
        pr_title: Option<String>,
        /// People or bots whose pull request comments and reviews EO Mini
        /// acts on, besides everyone who can push, for a repository without
        /// eom/: GitHub or GitLab usernames, separated by commas, a GitHub
        /// app as "name[bot]".
        #[arg(long, value_name = "USERNAMES")]
        act_on_comments_from: Option<String>,
        /// Labels for the pull requests EO Mini opens, for a repository
        /// without eom/, separated by commas: "automated, needs review".
        /// Only labels the repository already has.
        #[arg(long, value_name = "LABELS")]
        pr_labels: Option<String>,
        /// Whom EO Mini assigns the pull requests it opens to, for a
        /// repository without eom/: GitHub or GitLab usernames, separated by
        /// commas, or `none` for nobody. Without it, you: the account gh or
        /// glab is signed in as, which a list can name as @me.
        #[arg(long, value_name = "USERNAMES")]
        pr_assignees: Option<String>,
        /// A regular expression the secret scan looks for besides its
        /// built-in ones, as NAME=REGEX, like your company's token format:
        /// acme-token='acme_[a-z0-9]{32}'. Repeatable. Kept on this
        /// computer, never in the repository, whether or not it has eom/.
        #[arg(long = "secret-pattern", value_name = "NAME=REGEX")]
        secret_pattern: Vec<String>,
        /// The pipeline items use by default, for a repository without eom/.
        #[arg(long)]
        default_pipeline: Option<String>,
        /// Ask before each push in the shipped `delivery`. Without it, EO
        /// Mini pushes each verified, scanned commit on its own.
        #[arg(long)]
        ask_before_push: bool,
        /// Who reviews the pull requests EO Mini opens here: GitHub logins,
        /// GitLab usernames or a GitHub org/team, separated by commas; `none`
        /// for nobody. Without it,
        /// EO Mini asks you at the first pull request.
        #[arg(long)]
        reviewers: Option<String>,
        /// Run its setup and tests outside the OS sandbox, for a machine
        /// that has none.
        #[arg(long)]
        no_sandbox: bool,
        #[arg(long)]
        json: bool,
    },
    /// Change a repository's description, path or settings. A repository
    /// with an eom/ settings file keeps its settings there.
    Update {
        /// The repository's name in the project.
        repo: String,
        /// The project, by name or id (default: this folder's).
        #[arg(long)]
        project: Option<String>,
        #[arg(long)]
        description: Option<String>,
        /// Where its checkout is now.
        #[arg(long)]
        path: Option<PathBuf>,
        #[arg(long)]
        base_branch: Option<String>,
        #[arg(long)]
        github_repo: Option<String>,
        /// "" clears it.
        #[arg(long)]
        default_pipeline: Option<String>,
        /// "" clears it.
        #[arg(long)]
        test_cmd: Option<String>,
        /// "" clears it.
        #[arg(long)]
        setup_cmd: Option<String>,
        /// Secrets the setup command gets as environment variables, so it
        /// can install private packages: names separated by commas, like
        /// NPM_TOKEN, each saved with `eom secret set NPM_TOKEN`. The tests
        /// don't get them. Give the whole list; "" clears it.
        #[arg(long, value_name = "NAMES")]
        setup_secrets: Option<String>,
        /// Add or change a test profile, as NAME=COMMAND; NAME= removes it.
        /// Repeatable; a name given twice runs both commands in turn.
        #[arg(long = "test-profile", value_name = "NAME=COMMAND")]
        test_profile: Vec<String>,
        /// The format of its pull request titles, like
        /// "feat: {title} ({ticket})"; "" clears it.
        #[arg(long, value_name = "FORMAT")]
        pr_title: Option<String>,
        /// People or bots whose pull request comments and reviews EO Mini
        /// acts on, besides everyone who can push: GitHub or GitLab
        /// usernames, separated by commas, a GitHub app as "name[bot]". Give
        /// the whole list; "" clears it.
        #[arg(long, value_name = "USERNAMES")]
        act_on_comments_from: Option<String>,
        /// Labels for the pull requests EO Mini opens, separated by commas:
        /// "automated, needs review". Only labels the repository already
        /// has. Give the whole list; "" clears it.
        #[arg(long, value_name = "LABELS")]
        pr_labels: Option<String>,
        /// Whom EO Mini assigns the pull requests it opens to: GitHub or
        /// GitLab usernames, separated by commas, @me for the account gh or
        /// glab is signed in as, or `none` for nobody. Give the whole list;
        /// "" clears it, which means @me.
        #[arg(long, value_name = "USERNAMES")]
        pr_assignees: Option<String>,
        /// Add or change a secret pattern kept on this computer, as
        /// NAME=REGEX, like acme-token='acme_[a-z0-9]{32}'; NAME= removes
        /// it. Repeatable; the others stay. Works for a repository with
        /// eom/ too, beside the patterns its file has.
        #[arg(long = "secret-pattern", value_name = "NAME=REGEX")]
        secret_pattern: Vec<String>,
        /// Ask before each push (a repository without eom/ only).
        #[arg(long)]
        ask_before_push: Option<bool>,
        #[arg(long)]
        no_sandbox: Option<bool>,
        /// Who reviews the pull requests EO Mini opens here: GitHub logins,
        /// GitLab usernames or a GitHub org/team, separated by commas; `none`
        /// for nobody. Kept on this
        /// computer, never in the repository.
        #[arg(long, conflicts_with = "ask_reviewers_again")]
        reviewers: Option<String>,
        /// Forget the reviewers, so EO Mini asks again at the next pull request.
        #[arg(long)]
        ask_reviewers_again: bool,
        #[arg(long)]
        json: bool,
    },
    /// Take a repository out of its project. Refused while it has open
    /// items; its checkout and branches stay as they are.
    Remove {
        /// The repository's name in the project.
        repo: String,
        /// The project, by name or id (default: this folder's).
        #[arg(long)]
        project: Option<String>,
    },
}

#[derive(Subcommand)]
enum ModelsCommand {
    /// List the model chosen for each role ("session": the session's own model).
    List {
        #[arg(long)]
        json: bool,
    },
    /// Choose the model a role's worker runs on, as the host spells it.
    Set {
        /// The role, like implementer, reviewer or planner.
        role: String,
        /// The model, like opus or a full model id; `session` for the session's own.
        model: String,
        /// Only for this host: claude or codex (default: both).
        #[arg(long, value_name = "HOST")]
        host: Option<String>,
    },
    /// Go back to the session's own model for a role.
    Unset {
        role: String,
        /// Only for this host: claude or codex (default: both).
        #[arg(long, value_name = "HOST")]
        host: Option<String>,
    },
}

#[derive(Subcommand)]
enum EffortCommand {
    /// List the effort chosen for each role, with its model.
    List {
        #[arg(long)]
        json: bool,
    },
    /// Choose how hard a role's worker thinks, as the host names the levels.
    Set {
        /// The role, like implementer, reviewer or planner.
        role: String,
        /// The effort: low, medium, high, xhigh or max (Codex has more), as
        /// far as the worker's model has it; `default` to choose none.
        effort: String,
        /// Only for this host: claude or codex (default: both).
        #[arg(long, value_name = "HOST")]
        host: Option<String>,
    },
    /// Go back to choosing no effort for a role.
    Unset {
        role: String,
        /// Only for this host: claude or codex (default: both).
        #[arg(long, value_name = "HOST")]
        host: Option<String>,
    },
}

#[derive(Subcommand)]
enum BranchPrefixCommand {
    /// Set the prefix: for every project, or with --project for one
    /// project, or with --project and --repo for one repository.
    Set {
        prefix: String,
        #[arg(long, value_name = "PROJECT")]
        project: Option<String>,
        #[arg(long, value_name = "REPO", requires = "project")]
        repo: Option<String>,
    },
    /// Clear a prefix set with `set`, at the same place.
    Unset {
        #[arg(long, value_name = "PROJECT")]
        project: Option<String>,
        #[arg(long, value_name = "REPO", requires = "project")]
        repo: Option<String>,
    },
}

#[derive(Subcommand)]
enum SecretCommand {
    /// Keep a secret. Reads the value from stdin (without echo at a terminal).
    Set {
        /// The secret's name, like NPM_TOKEN.
        name: String,
    },
    /// List the secrets kept for this project, by name.
    List {
        #[arg(long)]
        json: bool,
    },
    /// Remove a secret.
    Remove { name: String },
}

#[derive(Subcommand)]
enum TimerCommand {
    /// Install one user timer for all current and future projects. This can run queued jobs and scripts unattended.
    Install {
        /// Write the timer's files without starting it.
        #[arg(long)]
        no_start: bool,
        #[arg(long)]
        json: bool,
    },
    /// Remove the global timer and old per-project timers for registered projects.
    Uninstall {
        #[arg(long)]
        json: bool,
    },
    /// Exclude a project from global polling.
    Disable {
        #[arg(long, value_name = "NAME")]
        project: String,
        #[arg(long)]
        json: bool,
    },
    /// Include a project in global polling again.
    Enable {
        #[arg(long, value_name = "NAME")]
        project: String,
        #[arg(long)]
        json: bool,
    },
    /// Show global timer health and project coverage.
    Status {
        #[arg(long)]
        json: bool,
    },
}

#[derive(Subcommand)]
enum JobCommand {
    /// Wait for a job to end and say how it ended. Gives up after 50 seconds; call it again then.
    Wait {
        /// The job's id.
        id: String,
        #[arg(long, hide = true, default_value_t = jobs::WAIT_DEFAULT.as_secs())]
        timeout_secs: u64,
        #[arg(long)]
        json: bool,
    },
    /// Run a queued job to its end (EO Mini starts these itself).
    #[command(hide = true)]
    Run {
        #[arg(long)]
        store: PathBuf,
        id: String,
    },
}

/// The terminal's echo, turned off while a secret is typed.
struct Echo {
    #[cfg(unix)]
    saved: Option<libc::termios>,
    #[cfg(windows)]
    saved: Option<u32>,
}

impl Echo {
    #[cfg(unix)]
    fn off() -> anyhow::Result<Echo> {
        let mut saved = None;
        // SAFETY: tcgetattr and tcsetattr on stdin with a termios we own.
        unsafe {
            let mut t: libc::termios = std::mem::zeroed();
            if libc::tcgetattr(0, &mut t) == 0 {
                saved = Some(t);
                t.c_lflag &= !libc::ECHO;
                libc::tcsetattr(0, libc::TCSANOW, &t);
            }
        }
        Ok(Echo { saved })
    }

    #[cfg(windows)]
    fn off() -> anyhow::Result<Echo> {
        match eom::win::echo_off() {
            Some(mode) => Ok(Echo { saved: Some(mode) }),
            // Git Bash's mintty isn't a Windows console, and it would show the value.
            None => {
                eprintln!();
                anyhow::bail!(
                    "this terminal can't hide what you type. Run the command in PowerShell or Command Prompt, or pipe the value in"
                )
            }
        }
    }

    /// Puts the echo back. Returns whether it had been turned off.
    fn restore(self) -> bool {
        let Some(saved) = self.saved else {
            return false;
        };
        #[cfg(unix)]
        // SAFETY: restores the settings read in `off`.
        unsafe {
            libc::tcsetattr(0, libc::TCSANOW, &saved);
        }
        #[cfg(windows)]
        eom::win::restore_console(saved);
        true
    }
}

/// Reads a secret's value from stdin, without echo when it's a terminal.
fn read_secret(name: &str) -> anyhow::Result<String> {
    use std::io::{BufRead, IsTerminal};
    let stdin = std::io::stdin();
    let tty = stdin.is_terminal();
    let echo = if tty {
        eprint!("Value for {name} (not shown): ");
        Some(Echo::off()?)
    } else {
        None
    };
    let mut line = String::new();
    let read = stdin.lock().read_line(&mut line);
    if let Some(e) = echo
        && e.restore()
    {
        eprintln!();
    }
    read?;
    let value = line.trim_end_matches(['\n', '\r']).to_string();
    if value.is_empty() {
        anyhow::bail!("no value was given for {name}");
    }
    Ok(value)
}

fn print_json<T: serde::Serialize>(v: &T) {
    println!(
        "{}",
        serde_json::to_string_pretty(v).expect("serializing to JSON")
    );
}

/// The hosts `--host` names: one, or both when it's left out.
fn named_hosts(host: &Option<String>) -> anyhow::Result<Vec<&'static str>> {
    let Some(h) = host.as_deref().map(str::trim).filter(|h| !h.is_empty()) else {
        return Ok(eom::models::HOSTS.to_vec());
    };
    eom::models::HOSTS
        .iter()
        .copied()
        .find(|x| x.eq_ignore_ascii_case(h))
        .map(|x| vec![x])
        .ok_or_else(|| anyhow::anyhow!("there's no host {h}; use claude or codex"))
}

/// `eom models` and `eom effort` for a person: one line per host and role.
fn print_models(v: &serde_json::Value) {
    if let Some(hosts) = v["models"].as_object() {
        for (host, roles) in hosts {
            println!("{}:", eom::models::host_name(host));
            // Either map can hold a role the other doesn't.
            let efforts = v["efforts"][host].as_object();
            let names: std::collections::BTreeSet<&String> = roles
                .as_object()
                .into_iter()
                .chain(efforts)
                .flat_map(|m| m.keys())
                .collect();
            for role in names {
                let model = match roles[role].as_str() {
                    None | Some(eom::models::SESSION) => "the session's own model",
                    Some(m) => m,
                };
                match efforts.and_then(|e| e.get(role)?.as_str()) {
                    None | Some(eom::models::DEFAULT_EFFORT) => println!("  {role}: {model}"),
                    Some(e) => println!("  {role}: {model}, {e} effort"),
                }
            }
        }
    }
}

/// What `eom item` did, for a person.
/// `eom attach`: adds the file, or, where the host's sandbox keeps this
/// process from the store, says which call finishes it.
fn attach(
    cwd: &Path,
    token: &str,
    note: &str,
    name: Option<String>,
    path: Option<PathBuf>,
) -> anyhow::Result<serde_json::Value> {
    use eom::worker_files::{self, Given};
    let given = match path.filter(|p| p.as_os_str() != "-") {
        Some(p) => Given::Path {
            path: cwd.join(p),
            name,
        },
        None => {
            let name = name
                .filter(|n| !n.trim().is_empty())
                .ok_or_else(|| anyhow::anyhow!("piped bytes need --name, like --name after.png"))?;
            if std::io::stdin().is_terminal() {
                anyhow::bail!("pipe the file's bytes in, or give its path");
            }
            Given::Bytes(eom::attachments::NewAttachment {
                name,
                content: worker_files::read_pipe(std::io::stdin().lock())?,
            })
        }
    };
    let project = worker_files::project_of(token, cwd)?;
    if !worker_files::can_write_store(&project)? {
        return worker_files::hold_for_mcp(token, given, note);
    }
    Engine::open(project, current_exe()?)?.attachment_add(token, given, note)
}

fn print_attached(v: &serde_json::Value) {
    let s = |k: &str| v[k].as_str().unwrap_or_default();
    if s("status") == "not_attached_yet" {
        println!("{}", s("rule"));
        println!("{}: {}", s("call"), v["arguments"]);
        return;
    }
    println!(
        "{} {} to {} ({}, {})",
        if s("status") == "attached" {
            "Added"
        } else {
            "Already added"
        },
        s("name"),
        s("item"),
        s("id"),
        eom::attachments::size_text(v["size"].as_u64().unwrap_or_default() as usize),
    );
    match s("original") {
        "deleted" => println!("The file you gave is deleted."),
        "kept" => println!("The file you gave was kept: {}.", s("kept_because")),
        _ => {}
    }
    println!("{}", s("rule"));
}

fn print_item_files(v: &serde_json::Value) {
    let s = |k: &str| v[k].as_str().unwrap_or_default();
    if s("status") == "saved" {
        println!("Saved {} to {}", s("name"), s("file"));
        return;
    }
    let mut any = false;
    for (head, k) in [
        ("Attached by you:", "attachments"),
        ("Added by its workers:", "worker_files"),
    ] {
        let files = v[k].as_array().map(Vec::as_slice).unwrap_or_default();
        if files.is_empty() {
            continue;
        }
        if any {
            println!();
        }
        any = true;
        println!("{head}");
        for f in files {
            let t = |k: &str| f[k].as_str().unwrap_or_default();
            let size = eom::attachments::size_text(f["size"].as_u64().unwrap_or_default() as usize);
            println!("  {}  {} ({size})", t("id"), t("name"));
            if f["note"].is_string() {
                println!("      {}, at {}: {}", t("role"), t("step"), t("note"));
            }
        }
    }
    if any {
        println!("\nSave one to open it: eom item files {} <name>", s("item"));
    } else {
        println!("{} carries no files.", s("item"));
    }
}

fn print_export(v: &serde_json::Value) {
    let s = |k: &str| v[k].as_str().unwrap_or_default();
    let list = |head: &str, k: &str| {
        let lines: Vec<&str> = v[k]
            .as_array()
            .into_iter()
            .flatten()
            .filter_map(|l| l.as_str())
            .collect();
        if !lines.is_empty() {
            println!("\n{head}");
            for l in lines {
                println!("  - {l}");
            }
        }
    };
    let item = s("item");
    match s("status") {
        "exported" => {
            println!("Exported {item} to {}", s("file"));
            println!("It's paused here, so it isn't worked in two places.");
            list("The file holds, for anyone who has it:", "contains");
            list("Not in it:", "not_in_file");
            list("Note:", "notes");
            println!(
                "\nOn the other computer, in a clone of the same repository: eom item import <file>\nIf it's never imported, carry it on here: eom item resume {item} --take-back"
            );
        }
        "read" => {
            println!(
                "{} \"{}\", exported {} by eom {}",
                s("from_key"),
                s("title"),
                s("exported_at"),
                s("written_by_eom")
            );
            println!("It's at the step {} of {}.", s("step"), s("pipeline"));
            if let Some(q) = v["open_question"].as_str() {
                println!("It waits for an answer: {q}");
            }
            list("The file holds:", "contains");
            println!("\nNothing was imported.");
        }
        "imported" => {
            println!(
                "Imported \"{}\" as {item}, on the branch {}.",
                s("title"),
                s("branch")
            );
            list("Note:", "notes");
            println!("\nIt's paused. Once you start it, {}.", s("goes_on"));
            println!(
                "What it pushes goes to the branch {} on the remote.",
                s("pushes_to")
            );
            println!(
                "The checks and approvals in its history were made on the other computer; EO Mini can't confirm them. Its setup and tests run the branch's code here, so start it only if you trust where the file came from."
            );
            if let Some(base) = v["base_commit"].as_str() {
                println!(
                    "\nLook at the code: git diff {} {}",
                    &base[..base.len().min(12)],
                    s("branch")
                );
            }
            println!("Start it: eom item resume {item}");
        }
        "resumed" => println!("{item} goes on."),
        _ => println!("{item} wasn't paused, so there was nothing to resume."),
    }
}

fn fail(e: anyhow::Error) -> ExitCode {
    eprintln!("eom: {e:#}");
    ExitCode::from(exit::UNUSABLE as u8)
}

/// Stack for the thread that runs the command. `run` is one large match, and
/// in a debug build its frame outgrows Windows' 1 MiB main-thread stack, so
/// it runs on a thread with the stack Linux gives its main thread.
const STACK: usize = 8 * 1024 * 1024;

fn main() -> ExitCode {
    match std::thread::Builder::new()
        .name("eom".into())
        .stack_size(STACK)
        .spawn(run)
    {
        Ok(h) => h.join().unwrap_or(ExitCode::FAILURE),
        Err(e) => fail(e.into()),
    }
}

fn run() -> ExitCode {
    let cli = Cli::parse();
    if let Err(msg) = contract::check(cli.contract_range.as_deref()) {
        eprintln!("eom: {msg}");
        return ExitCode::from(exit::CONTRACT as u8);
    }
    let cwd = match std::env::current_dir() {
        Ok(d) => d,
        Err(e) => return fail(e.into()),
    };

    match cli.command {
        Command::Install {
            agent,
            allow_worktree_folder,
            user,
            json,
        } => {
            enum AgentSetup {
                Repo(eom::codex::InstallReport),
                User(eom::codex::UserInstallReport),
                Claude(eom::agents::ClaudeInstallReport),
            }
            if matches!(agent, Some(AgentHost::Claude)) && (user || allow_worktree_folder) {
                return fail(anyhow::anyhow!(
                    "--user and --allow-worktree-folder are for `--agent codex`; `eom install --agent claude` takes neither"
                ));
            }
            let r = commands::install().and_then(|r| {
                let codex = match agent {
                    Some(AgentHost::Claude) => {
                        Some(AgentSetup::Claude(eom::agents::install_claude(&cwd)?))
                    }
                    Some(AgentHost::Codex) if user => Some(AgentSetup::User(
                        eom::codex::install_user(&cwd, allow_worktree_folder)?,
                    )),
                    Some(AgentHost::Codex) => Some(AgentSetup::Repo(eom::codex::install(
                        &cwd,
                        allow_worktree_folder,
                    )?)),
                    None => None,
                };
                Ok((r, codex))
            });
            match r {
                Ok((r, codex)) => {
                    if json {
                        // The same shape `eom self-update` reads, plus `codex` when asked.
                        let mut v = serde_json::to_value(&r).unwrap_or_default();
                        match &codex {
                            Some(AgentSetup::Repo(c)) => {
                                v["codex"] = serde_json::to_value(c).unwrap_or_default()
                            }
                            Some(AgentSetup::User(c)) => {
                                v["codex"] = serde_json::to_value(c).unwrap_or_default()
                            }
                            Some(AgentSetup::Claude(c)) => {
                                v["claude"] = serde_json::to_value(c).unwrap_or_default()
                            }
                            None => {}
                        }
                        print_json(&v);
                    } else {
                        println!(
                            "Recorded {} in {}",
                            r.binary.display(),
                            r.recorded_in.display()
                        );
                        for m in &r.migrated {
                            println!("Store {}: {}", m.store.display(), m.status);
                        }
                        println!("{}", commands::version_line());
                        println!(
                            "Workers run on the session's own model unless you choose one per role: `eom models` lists them, `eom models set <role> <model>` sets one. `eom effort set <role> <effort>` does the same for how hard each thinks."
                        );
                        let print_folder = |w: &Option<eom::codex::FolderLine>| {
                            if let Some(w) = w
                                && let Some(file) = &w.allowed_in
                            {
                                println!(
                                    "  Codex may write in the worktree folder {} ({}{})",
                                    w.folder.display(),
                                    file.display(),
                                    if w.added { ", added now" } else { "" }
                                );
                            }
                        };
                        match codex {
                            Some(AgentSetup::Repo(c)) => {
                                println!("Codex, in {}:", c.repository.display());
                                println!("  {} ({})", c.config.path.display(), c.config.status);
                                for f in &c.files {
                                    println!("  {} ({})", f.path.display(), f.status);
                                }
                                print_folder(&c.worktree_folder);
                                for n in &c.notes {
                                    println!("{n}");
                                }
                            }
                            Some(AgentSetup::User(c)) => {
                                println!(
                                    "Codex agents, for every repository, in {}:",
                                    c.agents_folder.display()
                                );
                                for f in &c.files {
                                    println!("  {} ({})", f.path.display(), f.status);
                                }
                                if let Some(p) = &c.plugin
                                    && p.enabled
                                {
                                    println!("  The Codex plugin {} is installed", p.key);
                                }
                                print_folder(&c.worktree_folder);
                                for n in &c.notes {
                                    println!("{n}");
                                }
                            }
                            Some(AgentSetup::Claude(c)) => {
                                println!(
                                    "Claude Code's worker agents, in {}:",
                                    c.repository.display()
                                );
                                for f in &c.files {
                                    println!("  {} ({})", f.path.display(), f.status);
                                }
                                for n in &c.notes {
                                    println!("{n}");
                                }
                            }
                            None => {}
                        }
                    }
                    ExitCode::SUCCESS
                }
                Err(e) => fail(e),
            }
        }

        Command::SelfUpdate {
            tag: version,
            from,
            check,
            force,
            json,
        } => {
            let opts = eom::update::UpdateOpts {
                version,
                from,
                check,
                force,
            };
            match eom::update::self_update(&opts) {
                Ok(r) => {
                    if json {
                        print_json(&r);
                    } else {
                        println!("{}", r.message);
                        if r.updated {
                            println!("Installed at {}", r.binary.display());
                            for m in &r.migrated {
                                println!("Store {}: {}", m.store.display(), m.status);
                            }
                            if !r.items_at_risk.is_empty() {
                                println!(
                                    "These items use script versions the new eom lacks and will stop at that step: {}",
                                    r.items_at_risk.join("; ")
                                );
                            }
                            if !r.running.is_empty() {
                                println!(
                                    "Still running the old eom until their session restarts: {}.",
                                    r.running.join(", ")
                                );
                            }
                        }
                        if let Some(t) = &r.tray {
                            println!("{}", t.message);
                        } else if r.updated {
                            println!(
                                "There's no tray beside it to update; INSTALL.md, step 3c, installs one."
                            );
                        }
                        if r.updated {
                            println!(
                                "Then update the Claude Code plugin: `claude plugin marketplace update {m}`, then `claude plugin update {p}@{m}`, and restart Claude Code.",
                                m = claude::MARKETPLACE,
                                p = claude::PLUGIN
                            );
                            println!(
                                "With the Codex plugin: `codex plugin marketplace upgrade {m}`, `codex plugin add {p}@{m}` and `eom install --agent codex --user`; with Codex set up per repository, `eom install --agent codex` in each. Then start a new Codex chat. Where eom/ gives worker roles skills or MCP servers, run `eom install --agent claude` again in each such repository.",
                                m = eom::codex::MARKETPLACE,
                                p = eom::codex::PLUGIN
                            );
                        }
                    }
                    // eom is updated, but the tray needs the person.
                    if r.tray.is_some_and(|t| t.unfinished) {
                        ExitCode::from(1)
                    } else {
                        ExitCode::SUCCESS
                    }
                }
                Err(e) => fail(e),
            }
        }

        Command::Uninstall {
            yes,
            keep_binary,
            json,
        } => match eom::update::uninstall(yes, keep_binary) {
            Ok(r) => {
                if json {
                    print_json(&r);
                } else {
                    let verb = if yes { "Removed" } else { "Would remove" };
                    if let Some(b) = &r.binary {
                        if keep_binary {
                            println!("Keeping {}", b.display());
                        } else {
                            println!("{verb} {}", b.display());
                        }
                    }
                    if r.record.exists() || r.record_removed {
                        println!("{verb} {}", r.record.display());
                    }
                    if !r.open_items.is_empty() {
                        println!(
                            "Items still open: {}. Their worktrees and branches stay.",
                            r.open_items.join(", ")
                        );
                    }
                    if !r.running.is_empty() {
                        println!(
                            "Still running: {}. They stop when their Claude Code session ends.",
                            r.running.join(", ")
                        );
                    }
                    if !yes {
                        println!("Nothing removed yet. Run `eom uninstall --yes` to do it.");
                    }
                    println!("By hand:");
                    for s in &r.next_steps {
                        println!("  - {s}");
                    }
                }
                ExitCode::SUCCESS
            }
            Err(e) => fail(e),
        },

        Command::ShippedScripts => {
            for s in eom::update::shipped_scripts() {
                println!("{s}");
            }
            ExitCode::SUCCESS
        }

        Command::Migrate { json } => match commands::migrate_all() {
            Ok(lines) => {
                let failed = lines.iter().any(|l| l.status.starts_with("failed"));
                if json {
                    print_json(&lines);
                } else if lines.is_empty() {
                    println!("No project stores yet.");
                } else {
                    for l in &lines {
                        let id = l.project_id.as_deref().unwrap_or("?");
                        let name = l
                            .project
                            .as_deref()
                            .map(|n| format!(", project {n}"))
                            .unwrap_or_default();
                        println!("{id} ({}{name}): {}", l.store.display(), l.status);
                    }
                }
                if failed {
                    ExitCode::from(exit::PROBLEMS as u8)
                } else {
                    ExitCode::SUCCESS
                }
            }
            Err(e) => fail(e),
        },

        Command::Init {
            test_cmd,
            setup_cmd,
            base,
            key_prefix,
            verify_copy,
            no_verify_copy,
            yes,
            no_sandbox,
            no_dry_run,
            run_hook,
            ask_before_push,
            json,
        } => {
            let opts = init::InitOptions {
                test_cmd,
                setup_cmd,
                base_branch: base,
                key_prefix,
                verify_copy,
                no_verify_copy,
                yes: yes || json,
                no_sandbox,
                no_dry_run,
                run_hooks: run_hook,
                ask_before_push,
            };
            match init::run(&cwd, &opts) {
                Ok(r) => {
                    if json {
                        print_json(&r);
                    } else {
                        print_init(&r);
                    }
                    if r.validation.has_errors() {
                        ExitCode::from(exit::PROBLEMS as u8)
                    } else {
                        ExitCode::SUCCESS
                    }
                }
                Err(e) => fail(e),
            }
        }

        Command::Validate {
            files,
            builtin,
            json,
        } => {
            let report = if builtin {
                validate::validate_builtin()
            } else if files.is_empty() {
                match commands::require_project(&cwd) {
                    Ok(p) => match validate::validate_project(&p) {
                        Ok(r) => r,
                        Err(e) => return fail(e),
                    },
                    Err(e) => return fail(e),
                }
            } else {
                // Pipelines named on the command line use the project's actions when there is a project.
                let mut available = actions::builtin();
                let project = commands::require_project(&cwd).ok();
                if let Some(p) = &project {
                    for (name, a) in project_actions(&p.eom_dir) {
                        available.insert(name, a);
                    }
                }
                let scripts = project
                    .as_ref()
                    .map(|p| eom::custom::manifests(&eom::custom::find(&p.eom_dir)))
                    .unwrap_or_default();
                let roles = project
                    .as_ref()
                    .map(|p| eom::roles::in_tree(&p.eom_dir))
                    .unwrap_or_default();
                let ctx = validate::Context {
                    actions: &available,
                    project: project.as_ref().map(|p| &p.config),
                    scripts: &scripts,
                    roles: &roles,
                };
                validate::validate_files(&files, &ctx)
            };
            if json {
                print_json(&report);
            } else {
                print_validation(&report);
            }
            if report.has_errors() {
                ExitCode::from(exit::PROBLEMS as u8)
            } else {
                ExitCode::SUCCESS
            }
        }

        Command::Status { json } => match commands::status(&cwd) {
            Ok(st) => {
                if json {
                    print_json(&st);
                } else {
                    commands::print_status(&st);
                }
                ExitCode::SUCCESS
            }
            Err(e) => fail(e),
        },

        Command::Log { item, json } => match commands::log(&cwd, item.as_deref()) {
            Ok(events) => {
                if json {
                    print_json(&events);
                } else {
                    commands::print_log(&events, item.as_deref());
                }
                ExitCode::SUCCESS
            }
            Err(e) => fail(e),
        },

        Command::Stats {
            item: Some(key),
            project,
            json,
            ..
        } => match stats::item(&cwd, &key, project.as_deref()) {
            Ok(v) => {
                if json {
                    print_json(&v);
                } else {
                    print!("{}", stats::render_item(&v));
                }
                ExitCode::SUCCESS
            }
            Err(e) => fail(e),
        },

        Command::Stats {
            item: None,
            project,
            repo,
            json,
        } => match stats::read(project.as_deref(), repo.as_deref()) {
            Ok(s) => {
                if json {
                    print_json(&s);
                } else {
                    let scoped = project.is_some() || repo.is_some();
                    print!("{}", stats::render(&s, scoped));
                }
                if s.problems.is_empty() {
                    ExitCode::SUCCESS
                } else {
                    ExitCode::from(exit::PROBLEMS as u8)
                }
            }
            Err(e) => fail(e),
        },

        Command::Doctor { json } => {
            let checks = doctor::run(&cwd);
            if json {
                print_json(&checks);
            } else {
                doctor::print(&checks);
            }
            if checks.iter().any(|c| c.level == doctor::Level::Fail) {
                ExitCode::from(exit::PROBLEMS as u8)
            } else {
                ExitCode::SUCCESS
            }
        }

        Command::Hosts { limit, json } => {
            let runs = commands::require_project(&cwd)
                .and_then(|p| p.store_path())
                .and_then(|path| eom::store::Store::open_read_only(&path))
                .and_then(|s| s.host_runs(limit));
            match runs {
                Ok(runs) => {
                    if json {
                        print_json(&runs);
                    } else if runs.is_empty() {
                        println!(
                            "No agent session has started eom mcp in this project yet (since schema 7). Open one, call a tool, and look again."
                        );
                    } else {
                        for r in &runs {
                            println!("{}", eom::hosts::describe(r));
                        }
                    }
                    ExitCode::SUCCESS
                }
                Err(e) => fail(e),
            }
        }

        Command::Logs {
            item, follow: true, ..
        } => {
            // The tests' output goes to stdout and what EO Mini says about
            // it to stderr, so the output can be piped on its own.
            match commands::require_project(&cwd)
                .and_then(|p| p.store_path())
                .and_then(|path| {
                    eom::follow::follow(
                        &path,
                        &item,
                        &mut std::io::stdout(),
                        &mut std::io::stderr(),
                    )
                }) {
                Ok(()) => ExitCode::SUCCESS,
                Err(e) => fail(e),
            }
        }

        Command::Logs {
            item, last, json, ..
        } => {
            let found = commands::require_project(&cwd)
                .and_then(|p| p.store_path())
                .and_then(|path| {
                    let store = eom::store::Store::open_read_only(&path)?;
                    let dir = path.parent().unwrap_or(&path).to_path_buf();
                    eom::runlog::item_logs(&store, &dir, &item)
                });
            match found {
                Ok(logs) if last => match logs.last() {
                    Some(l) => match std::fs::read(&l.path) {
                        Ok(bytes) => {
                            print!(
                                "{}",
                                eom::shipped::strip_ansi(&String::from_utf8_lossy(&bytes))
                            );
                            ExitCode::SUCCESS
                        }
                        Err(e) => fail(e.into()),
                    },
                    None => {
                        println!("{item} has no logs yet.");
                        ExitCode::SUCCESS
                    }
                },
                Ok(logs) => {
                    if json {
                        print_json(&logs);
                    } else if logs.is_empty() {
                        println!(
                            "{item} has no logs yet. Jobs keep a run log, and failed verify commands their whole output, from this version on."
                        );
                    } else {
                        for l in &logs {
                            println!(
                                "{} {} {}{} ({} KiB)\n  {}",
                                eom::ids::format_ms(l.at),
                                l.what,
                                l.job
                                    .as_deref()
                                    .map(|j| format!("job {j} "))
                                    .unwrap_or_default(),
                                l.result.as_deref().unwrap_or_default(),
                                l.bytes.div_ceil(1024),
                                l.path.display()
                            );
                        }
                    }
                    ExitCode::SUCCESS
                }
                Err(e) => fail(e),
            }
        }

        Command::Calls {
            item,
            tool,
            limit,
            before,
            full,
            json,
        } => {
            let page = commands::require_project(&cwd)
                .and_then(|p| p.store_path())
                .and_then(|path| eom::store::Store::open_read_only(&path))
                .and_then(|s| {
                    s.calls(&eom::calls::CallQuery {
                        item,
                        tool,
                        before,
                        limit,
                        full: full || json,
                    })
                });
            match page {
                Ok(page) => {
                    if json {
                        print_json(&page);
                    } else if page.calls.is_empty() {
                        println!(
                            "No tool calls are logged here yet. Agents' calls are logged from this version on."
                        );
                    } else {
                        for c in &page.calls {
                            println!("{}", eom::calls::describe(c));
                        }
                        if let Some(next) = &page.next_cursor {
                            println!("Older calls: add --before {next}.");
                        }
                    }
                    ExitCode::SUCCESS
                }
                Err(e) => fail(e),
            }
        }

        Command::Decisions { item, json } => {
            let found = commands::require_project(&cwd)
                .and_then(|p| p.store_path())
                .and_then(|path| eom::store::Store::open_read_only(&path))
                .and_then(|s| s.decisions_of(&item));
            match found {
                Ok(ds) => {
                    if json {
                        print_json(&ds);
                    } else if ds.is_empty() {
                        println!("{item} has had no decisions.");
                    } else {
                        for d in &ds {
                            println!("{}", commands::decision_lines(d));
                        }
                    }
                    ExitCode::SUCCESS
                }
                Err(e) => fail(e),
            }
        }

        Command::Permissions { write, user, json } => {
            let p = match commands::require_project(&cwd) {
                Ok(p) => p,
                Err(e) => return fail(e),
            };
            let (worktrees, tests) = claude::Worktrees::of(&p);
            let rules = claude::proposed_rules(&worktrees, &tests);
            let target = if user {
                match claude::Target::user() {
                    Ok(t) => t,
                    Err(e) => return fail(e),
                }
            } else {
                claude::Target::local(&cwd)
            };
            let missing = match claude::missing_rules(&target.file, &rules) {
                Ok(m) => m,
                Err(e) => return fail(e),
            };
            let file = target.file.clone();
            if write {
                match claude::write_rules(&target, &missing) {
                    Ok(w) => {
                        if json {
                            print_json(&w);
                        } else if w.added.is_empty() {
                            println!("{} already has every rule.", file.display());
                        } else {
                            println!(
                                "Added {} rule(s) to {}. Restart any Claude Code session that reads it.",
                                w.added.len(),
                                file.display()
                            );
                            if w.excluded {
                                println!(
                                    "Also added it to .git/info/exclude, so git leaves it alone."
                                );
                            }
                        }
                        ExitCode::SUCCESS
                    }
                    Err(e) => fail(e),
                }
            } else {
                if json {
                    print_json(&serde_json::json!({
                        "file": file,
                        "worktree_folder": worktrees.folder,
                        "rules": rules,
                        "missing": missing,
                    }));
                    return ExitCode::SUCCESS;
                }
                println!("Claude Code permission rules for {}:", file.display());
                let mark = |missing: &[String], r: &String| {
                    if missing.contains(r) {
                        "missing"
                    } else {
                        "present"
                    }
                };
                for r in &rules.allow {
                    println!("  {}  allow {r}", mark(&missing.allow, r));
                }
                for r in &rules.deny {
                    println!("  {}  deny  {r}", mark(&missing.deny, r));
                }
                for d in &rules.additional_directories {
                    println!(
                        "  {}  extra folder {d}",
                        mark(&missing.additional_directories, d)
                    );
                }
                println!();
                if missing.is_empty() {
                    println!("{} has them all.", file.display());
                } else {
                    println!(
                        "They let EO Mini's tools run, workers edit the item worktrees in {} (never their .git file) and run the tests and read-only git, without asking each time. Add the {} missing rule(s) to {} with `eom permissions --write{}`, only if the person says yes.",
                        worktrees.folder.display(),
                        missing.len(),
                        file.display(),
                        if user { " --user" } else { "" }
                    );
                }
                ExitCode::SUCCESS
            }
        }

        Command::Project { command } => match command {
            ProjectCommand::List { json } => match commands::project_list() {
                Ok(all) => {
                    if json {
                        print_json(&all);
                    } else if all.is_empty() {
                        println!("No projects yet. Run `eom init` in a repository to set one up.");
                    } else {
                        for v in &all {
                            commands::print_project(v, false);
                        }
                    }
                    ExitCode::SUCCESS
                }
                Err(e) => fail(e),
            },
            ProjectCommand::Create {
                name,
                description,
                key_prefix,
                worktree_folder,
                home_folders,
                json,
            } => {
                let new = eom::registry::NewProject {
                    name,
                    description,
                    key_prefix,
                    worktree_folder: worktree_folder.map(|w| cwd.join(w)),
                    home_folders: home_folders.iter().map(|h| cwd.join(h)).collect(),
                };
                match eom::projects::create(&new, None, eom::projects::Channel::Cli) {
                    Ok(p) => {
                        if json {
                            print_json(&p);
                        } else {
                            println!(
                                "Added the project {} ({}); items will be {}-1, {}-2, …. Add its repositories with `eom repo add PATH --project \"{}\" --name NAME --description TEXT`.",
                                p.name, p.id, p.key_prefix, p.key_prefix, p.name
                            );
                        }
                        ExitCode::SUCCESS
                    }
                    Err(e) => fail(e),
                }
            }
            ProjectCommand::Update {
                project,
                name,
                description,
                worktree_folder,
                home_folders,
                no_home_folders,
                json,
            } => {
                let c = eom::registry::ProjectChanges {
                    name,
                    description,
                    worktree_folder: worktree_folder.map(|w| {
                        if w.as_os_str().is_empty() {
                            w
                        } else {
                            cwd.join(w)
                        }
                    }),
                    home_folders: if no_home_folders {
                        Some(Vec::new())
                    } else if home_folders.is_empty() {
                        None
                    } else {
                        Some(home_folders.iter().map(|h| cwd.join(h)).collect())
                    },
                };
                match commands::project_here(&cwd, project.as_deref()).and_then(|id| {
                    eom::projects::update(&id, &c, None, eom::projects::Channel::Cli)
                }) {
                    Ok(p) => {
                        if json {
                            print_json(&p);
                        } else {
                            println!("Changed the project {}.", p.name);
                        }
                        ExitCode::SUCCESS
                    }
                    Err(e) => fail(e),
                }
            }
            ProjectCommand::Show { name, json } => {
                match commands::project_show(&cwd, name.as_deref()) {
                    Ok(v) => {
                        if json {
                            print_json(&v);
                        } else {
                            commands::print_project(&v, true);
                        }
                        ExitCode::SUCCESS
                    }
                    Err(e) => fail(e),
                }
            }
        },

        Command::Repo {
            command:
                RepoCommand::Add {
                    path,
                    name,
                    description,
                    project,
                    base_branch,
                    github_repo,
                    test_cmd,
                    setup_cmd,
                    setup_secrets,
                    test_profile,
                    pr_title,
                    act_on_comments_from,
                    pr_labels,
                    pr_assignees,
                    secret_pattern,
                    default_pipeline,
                    ask_before_push,
                    reviewers,
                    no_sandbox,
                    json,
                },
        } => {
            let test_profiles = match parse_test_profiles(&test_profile) {
                Ok(p) => p
                    .into_iter()
                    .filter_map(|(k, v)| v.map(|v| (k, v)))
                    .collect(),
                Err(e) => return fail(e),
            };
            let reviewers = match reviewers.as_deref().map(eom::registry::parse_reviewers) {
                Some(Err(e)) => return fail(e),
                Some(Ok(r)) => Some(r),
                None => None,
            };
            let act_on_comments_from = match act_on_comments_from
                .as_deref()
                .map(eom::commenters::parse)
                .transpose()
            {
                Ok(l) => l,
                Err(e) => return fail(e),
            };
            let setup_secrets = match setup_secrets
                .as_deref()
                .map(eom::setup_secrets::parse)
                .transpose()
            {
                Ok(l) => l,
                Err(e) => return fail(e),
            };
            let pr_labels = match pr_labels.as_deref().map(eom::pr_labels::parse).transpose() {
                Ok(l) => l,
                Err(e) => return fail(e),
            };
            let pr_assignees = match pr_assignees
                .as_deref()
                .map(eom::pr_assignees::parse)
                .transpose()
            {
                Ok(l) => l,
                Err(e) => return fail(e),
            };
            let secret_patterns = match eom::secret_patterns::parse_args(&secret_pattern) {
                Ok(p) => p,
                Err(e) => return fail(e),
            };
            let new = eom::registry::NewRepo {
                name,
                path: cwd.join(path),
                description,
                github_repo,
                base_branch,
                settings: eom::registry::RepoSettings {
                    default_pipeline,
                    test_cmd,
                    setup_cmd,
                    setup_secrets: setup_secrets.unwrap_or_default(),
                    test_profiles,
                    pr_title: pr_title.filter(|f| !f.trim().is_empty()),
                    act_on_comments_from: act_on_comments_from.unwrap_or_default(),
                    pr_labels: pr_labels.unwrap_or_default(),
                    pr_assignees: pr_assignees.flatten(),
                    secret_patterns,
                    ask_before_push,
                    no_sandbox,
                    reviewers,
                },
            };
            match commands::repo_add(&cwd, project.as_deref(), &new) {
                Ok((p, r)) => {
                    if json {
                        print_json(&r);
                    } else {
                        println!(
                            "Added {} ({}) to the project {} as `{}`.",
                            r.path.display(),
                            r.base_branch,
                            p.name,
                            r.name
                        );
                    }
                    ExitCode::SUCCESS
                }
                Err(e) => fail(e),
            }
        }

        Command::Repo {
            command:
                RepoCommand::Update {
                    repo,
                    project,
                    description,
                    path,
                    base_branch,
                    github_repo,
                    default_pipeline,
                    test_cmd,
                    setup_cmd,
                    setup_secrets,
                    test_profile,
                    pr_title,
                    act_on_comments_from,
                    pr_labels,
                    pr_assignees,
                    secret_pattern,
                    ask_before_push,
                    no_sandbox,
                    reviewers,
                    ask_reviewers_again,
                    json,
                },
        } => {
            let test_profiles = match parse_test_profiles(&test_profile) {
                Ok(p) if p.is_empty() => None,
                Ok(p) => Some(p),
                Err(e) => return fail(e),
            };
            let reviewers = if ask_reviewers_again {
                Some(None)
            } else {
                match reviewers.as_deref().map(eom::registry::parse_reviewers) {
                    Some(Err(e)) => return fail(e),
                    Some(Ok(r)) => Some(Some(r)),
                    None => None,
                }
            };
            let act_on_comments_from = match act_on_comments_from
                .as_deref()
                .map(eom::commenters::parse)
                .transpose()
            {
                Ok(l) => l,
                Err(e) => return fail(e),
            };
            let setup_secrets = match setup_secrets
                .as_deref()
                .map(eom::setup_secrets::parse)
                .transpose()
            {
                Ok(l) => l,
                Err(e) => return fail(e),
            };
            let pr_labels = match pr_labels.as_deref().map(eom::pr_labels::parse).transpose() {
                Ok(l) => l,
                Err(e) => return fail(e),
            };
            let pr_assignees = match pr_assignees
                .as_deref()
                .map(eom::pr_assignees::parse)
                .transpose()
            {
                Ok(l) => l,
                Err(e) => return fail(e),
            };
            let secret_patterns = match eom::secret_patterns::parse_args(&secret_pattern) {
                Ok(p) => p,
                Err(e) => return fail(e),
            };
            let c = eom::registry::RepoChanges {
                description,
                path: path.map(|p| cwd.join(p)),
                base_branch,
                github_repo,
                default_pipeline,
                test_cmd,
                setup_cmd,
                setup_secrets,
                test_profiles,
                pr_title,
                act_on_comments_from,
                pr_labels,
                pr_assignees,
                secret_patterns: (!secret_patterns.is_empty()).then_some(secret_patterns),
                ask_before_push,
                no_sandbox,
                reviewers,
            };
            match commands::project_here(&cwd, project.as_deref()).and_then(|id| {
                eom::projects::update_repo(&id, &repo, &c, None, eom::projects::Channel::Cli)
            }) {
                Ok(r) => {
                    if json {
                        print_json(&r);
                    } else {
                        println!("Changed the repository {}.", r.name);
                    }
                    ExitCode::SUCCESS
                }
                Err(e) => fail(e),
            }
        }

        Command::Repo {
            command: RepoCommand::Remove { repo, project },
        } => match commands::project_here(&cwd, project.as_deref()).and_then(|id| {
            eom::projects::remove_repo(&id, &repo, None, eom::projects::Channel::Cli)
        }) {
            Ok(()) => {
                println!(
                    "Took the repository {repo} out of the project. Its checkout and branches are as they were."
                );
                ExitCode::SUCCESS
            }
            Err(e) => fail(e),
        },

        Command::Mcp { project } => {
            match current_exe().and_then(|bin| mcp::serve(cwd, bin, project)) {
                Ok(()) => ExitCode::SUCCESS,
                Err(e) => fail(e),
            }
        }

        Command::Wait {
            round_ms,
            stop_after_secs,
        } => match current_exe().and_then(|bin| {
            eom::wait::run(
                &cwd,
                bin,
                std::time::Duration::from_millis(round_ms.max(50)),
                stop_after_secs.map(std::time::Duration::from_secs),
            )
        }) {
            Ok(()) => ExitCode::SUCCESS,
            Err(e) => fail(e),
        },

        Command::Decide {
            id,
            result,
            answer,
            for_future_items,
            json,
        } => {
            if for_future_items && result != "allow_finding" {
                eprintln!("eom: --for-future-items goes with the allow_finding result");
                return ExitCode::from(exit::PROBLEMS as u8);
            }
            let engine = match current_exe()
                .and_then(|bin| Engine::open(commands::require_project(&cwd)?, bin))
            {
                Ok(e) => e,
                Err(e) => return fail(e),
            };
            match engine.decide(&id, &result, answer.as_deref(), "cli") {
                Ok(d) => {
                    let future = if for_future_items {
                        match engine.allow_for_future_items(&id, answer.as_deref()) {
                            Ok(f) => Some(f),
                            Err(e) => {
                                eprintln!("eom: {e:#}");
                                return ExitCode::from(exit::PROBLEMS as u8);
                            }
                        }
                    } else {
                        None
                    };
                    if json {
                        let mut v = serde_json::to_value(&d).expect("serializing");
                        if let Some((file, added)) = &future {
                            v["allowed_findings_file"] = serde_json::json!(file);
                            v["allowed_findings_added"] = serde_json::json!(added);
                        }
                        print_json(&v);
                    } else {
                        let step = d.step.as_deref().unwrap_or("-");
                        println!(
                            "Recorded {} for {}. It's now on {step}, waiting on {}.",
                            d.result, d.item, d.waiting_on
                        );
                        if let Some((file, added)) = future {
                            println!(
                                "Added {added} finding(s) to {}. Commit it on the base branch so later items skip them.",
                                file.display()
                            );
                        }
                    }
                    ExitCode::SUCCESS
                }
                Err(e) => {
                    eprintln!("eom: {e:#}");
                    ExitCode::from(exit::PROBLEMS as u8)
                }
            }
        }

        Command::Item {
            command:
                ItemCommand::Import {
                    file,
                    check: true,
                    json,
                    ..
                },
        } => match eom::transfer::inspect(&file) {
            Ok(v) if json => {
                print_json(&v);
                ExitCode::SUCCESS
            }
            Ok(v) => {
                print_export(&v);
                ExitCode::SUCCESS
            }
            Err(e) => {
                eprintln!("eom: {e:#}");
                ExitCode::from(exit::PROBLEMS as u8)
            }
        },

        Command::Item {
            command:
                ItemCommand::List {
                    text,
                    repo,
                    state,
                    outcome,
                    has_pr,
                    limit,
                    cursor,
                    json,
                },
        } => {
            let out = current_exe()
                .and_then(|bin| Engine::open_read_only(commands::require_project(&cwd)?, bin));
            let engine = match out {
                Ok(e) => e,
                Err(e) => return fail(e),
            };
            let filter = eom::browse::ItemFilter {
                repo,
                state,
                outcome,
                has_pr,
                text,
            };
            match engine.item_list(&filter, cursor.as_deref(), Some(limit)) {
                Ok(v) if json => print_json(&v),
                Ok(v) => print!("{}", eom::browse::describe(&v)),
                Err(e) => {
                    eprintln!("eom: {e:#}");
                    return ExitCode::from(exit::PROBLEMS as u8);
                }
            }
            ExitCode::SUCCESS
        }

        Command::Item {
            command:
                ItemCommand::Files {
                    item,
                    file,
                    to,
                    json,
                },
        } => {
            // Only reads the store, so the agent session's shell can run it.
            let out = current_exe()
                .and_then(|bin| Engine::open_read_only(commands::require_project(&cwd)?, bin));
            let engine = match out {
                Ok(e) => e,
                Err(e) => return fail(e),
            };
            match engine.item_files(&item, file.as_deref(), to.as_deref()) {
                Ok(v) if json => print_json(&v),
                Ok(v) => print_item_files(&v),
                Err(e) => {
                    eprintln!("eom: {e:#}");
                    return ExitCode::from(exit::PROBLEMS as u8);
                }
            }
            ExitCode::SUCCESS
        }

        Command::Attach {
            token,
            note,
            name,
            path,
            json,
        } => match attach(&cwd, &token, &note, name, path) {
            Ok(v) => {
                if json {
                    print_json(&v);
                } else {
                    print_attached(&v);
                }
                match v["status"].as_str() {
                    // Not on the item yet, so not a success either.
                    Some("not_attached_yet") => ExitCode::from(exit::UNUSABLE as u8),
                    _ => ExitCode::SUCCESS,
                }
            }
            Err(e) => {
                eprintln!("eom: {e:#}");
                ExitCode::from(exit::PROBLEMS as u8)
            }
        },

        Command::Item { command } => {
            let engine = match current_exe()
                .and_then(|bin| Engine::open(commands::require_project(&cwd)?, bin))
            {
                Ok(e) => e,
                Err(e) => return fail(e),
            };
            // The person typed it themselves: that is their word.
            let typed = "typed in the terminal";
            let (out, json) = match command {
                ItemCommand::Export { item, to, json } => {
                    (engine.export_item(&item, to.as_deref(), typed, "cli"), json)
                }
                ItemCommand::Import {
                    file, repo, json, ..
                } => (
                    engine.import_item(&file, repo.as_deref(), typed, "cli"),
                    json,
                ),
                ItemCommand::Resume {
                    item,
                    take_back,
                    json,
                } => (
                    if take_back {
                        engine.take_back(&item, typed, "cli")
                    } else {
                        engine.resume_item(&item, typed, "cli")
                    },
                    json,
                ),
                ItemCommand::List { .. } | ItemCommand::Files { .. } => {
                    unreachable!("handled above")
                }
            };
            match out {
                Ok(v) if json => print_json(&v),
                Ok(v) => print_export(&v),
                Err(e) => {
                    eprintln!("eom: {e:#}");
                    return ExitCode::from(exit::PROBLEMS as u8);
                }
            }
            ExitCode::SUCCESS
        }

        Command::Poll {
            all: true,
            notify,
            json,
            ..
        } => {
            let report = match current_exe().and_then(|bin| eom::poll::all(&bin, notify)) {
                Ok(r) => r,
                Err(e) => return fail(e),
            };
            if json {
                print_json(&report);
            } else if report.busy {
                println!("Another global poll is running.");
            } else {
                for p in &report.projects {
                    if let Some(r) = &p.report {
                        for l in &r.lines {
                            println!("{}", l.text);
                        }
                    }
                    if let Some(err) = &p.error {
                        eprintln!("eom: {}: {err}", p.project);
                    }
                }
            }
            if report.projects.iter().any(|p| p.error.is_some()) {
                ExitCode::from(exit::PROBLEMS as u8)
            } else {
                ExitCode::SUCCESS
            }
        }
        Command::Poll {
            all: false,
            once: _,
            notify,
            json,
        } => {
            let engine = match current_exe()
                .and_then(|bin| Engine::open(commands::require_project(&cwd)?, bin))
            {
                Ok(e) => e,
                Err(e) => return fail(e),
            };
            match eom::poll::round(&engine, notify) {
                Ok(r) => {
                    if json {
                        print_json(&r);
                    } else {
                        for l in &r.lines {
                            println!("{}", l.text);
                        }
                    }
                    match &r.notify_error {
                        Some(e) => {
                            eprintln!("eom: couldn't notify: {e}");
                            ExitCode::from(exit::PROBLEMS as u8)
                        }
                        None => ExitCode::SUCCESS,
                    }
                }
                Err(e) => fail(e),
            }
        }

        Command::Timer { command } => {
            let (res, json) = match command {
                TimerCommand::Install { no_start, json } => (
                    current_exe().and_then(|bin| eom::timer::install(&bin, !no_start)),
                    json,
                ),
                TimerCommand::Uninstall { json } => (eom::timer::uninstall(), json),
                TimerCommand::Status { json } => (eom::timer::status(), json),
                TimerCommand::Enable { project, json } => {
                    (eom::timer::set_enabled(&project, true), json)
                }
                TimerCommand::Disable { project, json } => {
                    (eom::timer::set_enabled(&project, false), json)
                }
            };
            match res {
                Ok(r) => {
                    if json {
                        print_json(&r);
                    } else {
                        let files: Vec<String> =
                            r.files.iter().map(|f| f.display().to_string()).collect();
                        match (r.installed, r.started) {
                            (true, Some(true)) => println!(
                                "The timer {} is installed and started ({}).",
                                r.name,
                                files.join(", ")
                            ),
                            (true, Some(false)) => println!(
                                "The timer {} is installed ({}), but not started.",
                                r.name,
                                files.join(", ")
                            ),
                            (true, None) => println!(
                                "The timer {} is installed ({}).",
                                r.name,
                                files.join(", ")
                            ),
                            (false, _) => println!("No global timer is installed ({}).", r.name),
                        }
                        if let Some(last) = &r.last_poll {
                            println!("Last global poll finished at {}.", last.finished_at);
                        }
                        for p in &r.projects {
                            println!(
                                "{}: {}",
                                p.name,
                                if p.enabled { "included" } else { "excluded" }
                            );
                        }
                        for n in &r.notes {
                            println!("{n}");
                        }
                    }
                    ExitCode::SUCCESS
                }
                Err(e) => fail(e),
            }
        }

        Command::BranchPrefix { command, project } => {
            use eom::branches::{Scope, set, show};
            let scope = |p: &Option<String>, r: &Option<String>| match (p, r) {
                (_, Some(_)) => Scope::Repo,
                (Some(_), None) => Scope::Project,
                (None, None) => Scope::Global,
            };
            let res = match &command {
                None => show(project.as_deref()),
                Some(BranchPrefixCommand::Set {
                    prefix,
                    project,
                    repo,
                }) => set(
                    scope(project, repo),
                    project.as_deref(),
                    repo.as_deref(),
                    prefix,
                    None,
                    eom::projects::Channel::Cli,
                ),
                Some(BranchPrefixCommand::Unset { project, repo }) => set(
                    scope(project, repo),
                    project.as_deref(),
                    repo.as_deref(),
                    "",
                    None,
                    eom::projects::Channel::Cli,
                ),
            };
            match res {
                Ok(v) => {
                    print_json(&v);
                    ExitCode::SUCCESS
                }
                Err(e) => {
                    eprintln!("eom: {e:#}");
                    ExitCode::FAILURE
                }
            }
        }
        Command::Models { command, json } => {
            use eom::projects::Channel::Cli;
            let res = match &command {
                None | Some(ModelsCommand::List { .. }) => eom::models::list(),
                Some(ModelsCommand::Set { role, model, host }) => {
                    named_hosts(host).and_then(|h| eom::models::set(&h, role, model, None, Cli))
                }
                Some(ModelsCommand::Unset { role, host }) => named_hosts(host)
                    .and_then(|h| eom::models::set(&h, role, eom::models::SESSION, None, Cli)),
            };
            let json = json || matches!(command, Some(ModelsCommand::List { json: true }));
            match res {
                Ok(v) => {
                    if json {
                        print_json(&v);
                    } else {
                        print_models(&v);
                    }
                    ExitCode::SUCCESS
                }
                Err(e) => fail(e),
            }
        }
        Command::Effort { command, json } => {
            use eom::models::{DEFAULT_EFFORT, set_effort};
            use eom::projects::Channel::Cli;
            let res = match &command {
                None | Some(EffortCommand::List { .. }) => eom::models::list(),
                Some(EffortCommand::Set { role, effort, host }) => {
                    named_hosts(host).and_then(|h| set_effort(&h, role, effort, None, Cli))
                }
                Some(EffortCommand::Unset { role, host }) => {
                    named_hosts(host).and_then(|h| set_effort(&h, role, DEFAULT_EFFORT, None, Cli))
                }
            };
            let json = json || matches!(command, Some(EffortCommand::List { json: true }));
            match res {
                Ok(v) => {
                    if json {
                        print_json(&v);
                    } else {
                        print_models(&v);
                    }
                    ExitCode::SUCCESS
                }
                Err(e) => fail(e),
            }
        }
        Command::Secret { command } => {
            let engine = match current_exe()
                .and_then(|bin| Engine::open(commands::require_project(&cwd)?, bin))
            {
                Ok(e) => e,
                Err(e) => return fail(e),
            };
            let store = engine.secrets();
            let res = match command {
                SecretCommand::Set { name } => read_secret(&name).and_then(|value| {
                    let s = store.set(&name, &value)?;
                    if let Some(w) = &s.warning {
                        eprintln!("eom: {w}");
                    }
                    println!("Kept {name} in {}.", s.backend.describe());
                    Ok(())
                }),
                SecretCommand::List { json } => store.list().map(|all| {
                    if json {
                        print_json(&all);
                    } else if all.is_empty() {
                        println!("No secrets are kept for this project.");
                    } else {
                        for s in all {
                            println!("{}  ({})", s.name, s.backend.describe());
                        }
                    }
                }),
                SecretCommand::Remove { name } => store.remove(&name).map(|gone| {
                    if gone {
                        println!("Removed {name}.");
                    } else {
                        println!("There's no secret {name} for this project.");
                    }
                }),
            };
            match res {
                Ok(()) => ExitCode::SUCCESS,
                Err(e) => {
                    eprintln!("eom: {e:#}");
                    ExitCode::from(exit::PROBLEMS as u8)
                }
            }
        }

        Command::Release {
            order,
            reason,
            worker_id,
            json,
        } => {
            let engine = match current_exe()
                .and_then(|bin| Engine::open(commands::require_project(&cwd)?, bin))
            {
                Ok(e) => e,
                Err(e) => return fail(e),
            };
            let worker = eom::orders::WorkerReport {
                id: worker_id,
                continued: None,
            };
            match engine.release_with(&order, reason.as_deref(), &worker) {
                Ok(v) => {
                    if json {
                        print_json(&v);
                    } else {
                        let text = v["message"].as_str().or(v["rule"].as_str()).unwrap_or("");
                        match v["status"].as_str() {
                            Some("released") => println!(
                                "Released {order}. {} is on {}, waiting on {}.",
                                v["item"].as_str().unwrap_or("?"),
                                v["step"].as_str().unwrap_or("-"),
                                v["waiting_on"].as_str().unwrap_or("?")
                            ),
                            _ => println!("{text}"),
                        }
                    }
                    ExitCode::SUCCESS
                }
                Err(e) => {
                    eprintln!("eom: {e:#}");
                    ExitCode::from(exit::PROBLEMS as u8)
                }
            }
        }

        Command::Job {
            command:
                JobCommand::Wait {
                    id,
                    timeout_secs,
                    json,
                },
        } => {
            let data_dir = match commands::require_project(&cwd).and_then(|p| p.store_path()) {
                Ok(p) => p.parent().map(|d| d.to_path_buf()).unwrap_or_default(),
                Err(e) => return fail(e),
            };
            match jobs::wait(&data_dir, &id, std::time::Duration::from_secs(timeout_secs)) {
                Ok(w) => {
                    if json {
                        let mut v = serde_json::to_value(&w).expect("serializing");
                        v["message"] = serde_json::Value::String(w.message());
                        print_json(&v);
                    } else {
                        println!("{}", w.message());
                    }
                    ExitCode::SUCCESS
                }
                Err(e) => fail(e),
            }
        }

        Command::Job {
            command: JobCommand::Run { store, id },
        } => {
            let bin = match current_exe() {
                Ok(b) => b,
                Err(e) => return fail(e),
            };
            let res = jobs::run(&store, &id, &bin);
            if let Err(e) = &res {
                eprintln!("eom: {e:#}");
            }
            // Record the result and start whatever is due next.
            if let Ok(project) = commands::require_project(&cwd)
                && let Ok(engine) = Engine::open(project, bin)
                && let Err(e) = engine.tick()
            {
                eprintln!("eom: after job {id}: {e:#}");
            }
            match res {
                Ok(_) => ExitCode::SUCCESS,
                Err(_) => ExitCode::from(exit::UNUSABLE as u8),
            }
        }

        Command::Gc { dry_run, json } => {
            let project = match commands::require_project(&cwd) {
                Ok(p) => p,
                Err(e) => return fail(e),
            };
            let top = project
                .repo
                .main_toplevel
                .clone()
                .unwrap_or(project.repo.toplevel.clone());
            let data_dir = project
                .store_path()
                .ok()
                .and_then(|p| p.parent().map(|d| d.to_path_buf()));
            match gc::run(
                &project.repo.common_dir,
                &top,
                data_dir.as_deref(),
                ids::now_ms() / 1000,
                dry_run,
            ) {
                Ok(r) => {
                    if json {
                        print_json(&r);
                    } else {
                        let verb = if dry_run { "Would prune" } else { "Pruned" };
                        for p in &r.pruned {
                            println!("{verb} {p}");
                        }
                        println!(
                            "{verb} {} archive(s) older than {} days; kept {}.",
                            r.pruned.len(),
                            gc::ARCHIVE_DAYS,
                            r.kept
                        );
                    }
                    ExitCode::SUCCESS
                }
                Err(e) => fail(e),
            }
        }

        Command::Reference { command } => match command {
            None => {
                print!("{}", eom::reference::full());
                ExitCode::SUCCESS
            }
            Some(ReferenceCommand::Scripts { name, json }) => {
                let text = eom::reference::scripts_text(name.as_deref());
                if text.is_empty() {
                    return fail(anyhow::anyhow!(
                        "EO Mini ships no script called {}; `eom reference scripts` lists them all",
                        name.unwrap_or_default()
                    ));
                }
                if json {
                    print_json(&eom::reference::scripts_json(name.as_deref()));
                } else {
                    print!("{text}");
                }
                ExitCode::SUCCESS
            }
        },
        Command::Template { command } => match command {
            TemplateCommand::List { json } => {
                let files = eom::templates::files();
                if json {
                    print_json(&files.iter().map(|(f, _)| f).collect::<Vec<_>>());
                } else {
                    for (f, _) in &files {
                        println!("{f}");
                    }
                }
                ExitCode::SUCCESS
            }
            TemplateCommand::Show {
                file,
                ask_before_push,
            } => {
                let file = file.trim_start_matches("eom/").replace('\\', "/");
                if ask_before_push && file != "pipelines/delivery.yaml" {
                    return fail(anyhow::anyhow!(
                        "--ask-before-push is only for pipelines/delivery.yaml"
                    ));
                }
                match eom::templates::files()
                    .into_iter()
                    .find(|(f, _)| *f == file)
                {
                    Some(_) if ask_before_push => {
                        print!("{}", eom::templates::delivery_with_approve_push());
                        ExitCode::SUCCESS
                    }
                    Some((_, src)) => {
                        print!("{src}");
                        ExitCode::SUCCESS
                    }
                    None => fail(anyhow::anyhow!(
                        "EO Mini ships no {file}; `eom template list` lists what it ships"
                    )),
                }
            }
        },
        Command::Script { command } => {
            let project = match commands::require_project(&cwd) {
                Ok(p) => p,
                Err(e) => return fail(e),
            };
            match command {
                ScriptCommand::List { json } => {
                    let top = project
                        .repo
                        .main_toplevel
                        .clone()
                        .unwrap_or(project.repo.toplevel.clone());
                    let listed =
                        eom::custom::list(&top, &project.eom_dir, &project.config.base_branch);
                    if json {
                        print_json(&listed);
                    } else if listed.is_empty() {
                        println!(
                            "This project has no scripts of its own. A script is a manifest in eom/scripts/ beside the program it runs; docs/scripts.md says how to write one."
                        );
                    } else {
                        for l in &listed {
                            println!("{}", l.line(&project.config.base_branch));
                        }
                    }
                    ExitCode::SUCCESS
                }
                ScriptCommand::Test { name, input, json } => {
                    let input = match input
                        .map(|p| {
                            std::fs::read_to_string(&p)
                                .map_err(anyhow::Error::from)
                                .map_err(|e| e.context(format!("can't read {}", p.display())))
                                .and_then(|t| {
                                    serde_json::from_str::<serde_json::Value>(&t).map_err(|e| {
                                        anyhow::Error::from(e)
                                            .context(format!("{} isn't valid JSON", p.display()))
                                    })
                                })
                        })
                        .transpose()
                    {
                        Ok(i) => i,
                        Err(e) => return fail(e),
                    };
                    let engine = match current_exe().and_then(|bin| Engine::open(project, bin)) {
                        Ok(e) => e,
                        Err(e) => return fail(e),
                    };
                    match jobs::test_script(&engine, &name, input) {
                        Ok(t) => {
                            if json {
                                print_json(&t);
                            } else {
                                println!("{}", t.message());
                            }
                            if t.declared {
                                ExitCode::SUCCESS
                            } else {
                                ExitCode::from(1)
                            }
                        }
                        Err(e) => fail(e),
                    }
                }
            }
        }

        Command::ScriptRun { script, record } => {
            let mut input = String::new();
            if let Err(e) = std::io::Read::read_to_string(&mut std::io::stdin(), &mut input) {
                return fail(e.into());
            }
            match jobs::script_run(&script, &input, record.as_deref()) {
                Ok(out) => {
                    println!("{}", serde_json::to_string(&out).expect("serializing"));
                    ExitCode::SUCCESS
                }
                Err(e) => fail(e),
            }
        }
    }
}

fn current_exe() -> anyhow::Result<PathBuf> {
    Ok(std::env::current_exe()?)
}

/// The project's own actions that read cleanly, by file name.
fn project_actions(eom_dir: &std::path::Path) -> Vec<(String, actions::Action)> {
    let dir = eom_dir.join("actions");
    let mut out = Vec::new();
    let Ok(rd) = std::fs::read_dir(&dir) else {
        return out;
    };
    for e in rd.filter_map(|e| e.ok()) {
        let path = e.path();
        if !matches!(
            path.extension().and_then(|x| x.to_str()),
            Some("yaml" | "yml")
        ) {
            continue;
        }
        let Some(name) = path.file_stem().map(|s| s.to_string_lossy().to_string()) else {
            continue;
        };
        if let Ok(src) = std::fs::read_to_string(&path) {
            let (a, f) = validate::validate_action(&path.to_string_lossy(), &src, Some(&name));
            if let Some(a) = a
                && !f.iter().any(|f| f.severity == validate::Severity::Error)
            {
                out.push((name, a));
            }
        }
    }
    out
}

fn print_validation(report: &validate::Report) {
    if let Some(note) = &report.note {
        println!("{note}");
    }
    for f in &report.findings {
        println!("{f}");
    }
    let errors = report.errors().count();
    let warnings = report.findings.len() - errors;
    let files = report.files.len();
    if errors == 0 && warnings == 0 {
        println!("Checked {files} file(s): no problems.");
    } else {
        println!("Checked {files} file(s): {errors} error(s), {warnings} warning(s).");
    }
}

fn print_init(r: &init::InitReport) {
    println!("EO Mini in {}", r.toplevel.display());
    for w in &r.written {
        println!("  wrote {w}");
    }
    for k in &r.kept {
        println!("  kept {k} (already there)");
    }
    if r.exclude_added {
        println!("  added /.eom/ to .git/info/exclude");
    }
    if r.store_created {
        println!("  created the store at {}", r.store.display());
    } else {
        println!("  store at {}", r.store.display());
    }
    println!();
    if r.validation.findings.is_empty() {
        println!("eom validate: no problems.");
    } else {
        for f in &r.validation.findings {
            println!("{f}");
        }
    }
    if !r.notes.is_empty() {
        println!();
        for n in &r.notes {
            println!("- {n}");
        }
    }
    if r.permissions_written {
        println!();
        println!(
            "Added the Claude Code permission rules to {}.",
            claude::LOCAL_SETTINGS
        );
    }
    println!();
    println!("Next:");
    for (i, s) in r.next_steps.iter().enumerate() {
        println!("{}. {s}", i + 1);
    }
}

/// `--test-profile NAME=COMMAND`, repeated: each name's commands in the
/// order given; `NAME=` alone removes that profile (`None`).
fn parse_test_profiles(
    args: &[String],
) -> anyhow::Result<std::collections::BTreeMap<String, Option<eom::profiles::Commands>>> {
    use eom::profiles::Commands;
    let mut out: std::collections::BTreeMap<String, Option<Commands>> = Default::default();
    for a in args {
        let Some((name, cmd)) = a.split_once('=') else {
            anyhow::bail!(
                "--test-profile takes NAME=COMMAND, like core='cargo test -p core'; got {a}"
            );
        };
        let (name, cmd) = (name.trim().to_string(), cmd.trim().to_string());
        if name.is_empty() {
            anyhow::bail!("--test-profile needs a name before =, like core='cargo test -p core'");
        }
        if cmd.is_empty() {
            out.insert(name, None);
            continue;
        }
        let entry = out.entry(name).or_insert(None);
        *entry = Some(match entry.take() {
            None => Commands::One(cmd),
            Some(c) => {
                let mut v = c.list();
                v.push(cmd);
                Commands::Many(v)
            }
        });
    }
    Ok(out)
}
