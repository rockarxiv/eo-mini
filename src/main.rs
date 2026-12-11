use std::path::PathBuf;
use std::process::ExitCode;

use clap::{Parser, Subcommand};

use eom::commands::{self, exit};
use eom::contract::{self, CONTRACT_ENV};
use eom::{actions, doctor, init, validate};

#[derive(Parser)]
#[command(
    name = "eom",
    version,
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

#[derive(Subcommand)]
enum Command {
    /// Record this binary's path for the plugin and migrate every project store.
    Install {
        #[arg(long)]
        json: bool,
    },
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
    /// Check the setup and say what to fix.
    Doctor {
        #[arg(long)]
        json: bool,
    },
}

fn print_json<T: serde::Serialize>(v: &T) {
    println!(
        "{}",
        serde_json::to_string_pretty(v).expect("serializing to JSON")
    );
}

fn fail(e: anyhow::Error) -> ExitCode {
    eprintln!("eom: {e:#}");
    ExitCode::from(exit::UNUSABLE as u8)
}

fn main() -> ExitCode {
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
        Command::Install { json } => match commands::install() {
            Ok(r) => {
                if json {
                    print_json(&r);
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
                }
                ExitCode::SUCCESS
            }
            Err(e) => fail(e),
        },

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
                        println!("{id} ({}): {}", l.store.display(), l.status);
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
                    Ok(p) => validate::validate_project_dir(&p.eom_dir, &p.repo.toplevel),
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
                let ctx = validate::Context {
                    actions: &available,
                    project: project.as_ref().map(|p| &p.config),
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
    }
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
    println!();
    println!("Next:");
    for (i, s) in r.next_steps.iter().enumerate() {
        println!("{}. {s}", i + 1);
    }
}
