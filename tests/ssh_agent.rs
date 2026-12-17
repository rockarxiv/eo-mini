//! The SSH agent under a host that doesn't pass SSH_AUTH_SOCK on (Codex):
//! git's own commands get the agent EO Mini finds, and `eom doctor` says
//! when the last session's server had none (ssh_agent.rs).

mod common;

use std::path::Path;
use std::process::Command;

use common::client::Client;
use common::{Repo, eom_bin, git, text};
use serde_json::json;

/// `eom doctor` in `dir`.
fn doctor(dir: &Path) -> String {
    text(
        &Command::new(eom_bin())
            .arg("doctor")
            .current_dir(dir)
            .output()
            .unwrap(),
    )
}

/// Runs one tool call through `eom mcp` started as Codex, with no
/// SSH_AUTH_SOCK and the agent sockets EO Mini may look at named by `places`.
fn codex_session(dir: &Path, places: &str) {
    let mut cmd = Command::new(eom_bin());
    cmd.arg("mcp")
        .env_remove("SSH_AUTH_SOCK")
        .env("EOM_SSH_AGENT_PLACES", places);
    let mut c = Client::spawn(cmd, dir, "codex-mcp-client");
    let (_, is_error) = c.call("project_status", json!({}));
    assert!(!is_error);
}

#[test]
fn doctor_says_whether_the_last_codex_server_reached_an_agent() {
    let repo = Repo::new(&[]);
    // A repository that pushes over HTTPS needs no agent: nothing to say.
    git(
        &repo.dir,
        &["remote", "add", "origin", "https://github.com/o/r.git"],
    );
    codex_session(&repo.dir, "");
    let t = doctor(&repo.dir);
    assert!(!t.contains("SSH agent"), "{t}");

    git(
        &repo.dir,
        &["remote", "set-url", "origin", "git@github.com:o/r.git"],
    );
    let t = doctor(&repo.dir);
    if cfg!(windows) {
        assert!(
            t.contains("could reach an SSH agent (Windows needs no agent variable)"),
            "{t}"
        );
        return;
    }
    assert!(
        t.contains("This repository pushes to origin over SSH; EO Mini's server in the last Codex session couldn't reach an SSH agent (it had no SSH_AUTH_SOCK and found no agent)"),
        "{t}"
    );
    assert!(
        t.contains("codex plugin marketplace upgrade eo-mini"),
        "{t}"
    );

    #[cfg(unix)]
    {
        // Keep Unix socket paths short even when verify sets a long TMPDIR.
        let tmp = tempfile::tempdir_in("/tmp")
            .or_else(|_| tempfile::tempdir_in("."))
            .unwrap();
        let sock = tmp.path().join("agent.sock");
        let _agent = std::os::unix::net::UnixListener::bind(&sock).unwrap();
        let missing = tmp.path().join("missing.sock");
        let places = std::env::join_paths([&missing, &sock]).unwrap();
        codex_session(&repo.dir, places.to_str().unwrap());
        let t = doctor(&repo.dir);
        assert!(
            t.contains(&format!(
                "the last Codex session could reach an SSH agent (it found the agent at {})",
                sock.display()
            )),
            "{t}"
        );
        assert!(!t.contains("couldn't reach an SSH agent"), "{t}");
    }
}

/// git's commands get the agent EO Mini found, and keep one the process
/// already has: `eom init` makes a test signature with SSH signing, through a
/// stand-in for ssh-keygen that writes down the SSH_AUTH_SOCK it saw.
#[cfg(unix)]
#[test]
fn git_signs_with_the_agent_eom_finds() {
    use std::os::unix::fs::PermissionsExt;

    common::shared();
    let tmp = tempfile::tempdir().unwrap();
    let seen = tmp.path().join("seen");
    let program = tmp.path().join("fake-ssh-keygen");
    std::fs::write(
        &program,
        format!(
            "#!/bin/sh\nprintf '%s' \"$SSH_AUTH_SOCK\" > '{}'\nfor last; do :; done\nprintf -- '-----BEGIN SSH SIGNATURE-----\\nAAAA\\n-----END SSH SIGNATURE-----\\n' > \"$last.sig\"\n",
            seen.display()
        ),
    )
    .unwrap();
    std::fs::set_permissions(&program, std::fs::Permissions::from_mode(0o755)).unwrap();
    let key = tmp.path().join("key");
    std::fs::write(&key, "not a real key\n").unwrap();
    let sockets = tempfile::tempdir_in("/tmp")
        .or_else(|_| tempfile::tempdir_in("."))
        .unwrap();
    let sock = sockets.path().join("agent.sock");
    let _agent = std::os::unix::net::UnixListener::bind(&sock).unwrap();

    let init = |name: &str, sock_var: Option<&str>, places: &str| -> String {
        let dir = tmp.path().join(name);
        std::fs::create_dir_all(&dir).unwrap();
        git(&dir, &["init", "-q", "-b", "main"]);
        std::fs::write(dir.join("README.md"), "app\n").unwrap();
        git(&dir, &["add", "."]);
        git(&dir, &["commit", "-q", "-m", "first"]);
        for (k, v) in [
            ("commit.gpgsign", "true"),
            ("gpg.format", "ssh"),
            ("user.signingkey", key.to_str().unwrap()),
            ("gpg.ssh.program", program.to_str().unwrap()),
        ] {
            git(&dir, &["config", k, v]);
        }
        let _ = std::fs::remove_file(&seen);
        let mut cmd = Command::new(eom_bin());
        cmd.args(["init", "--yes", "--no-dry-run", "--key-prefix", "APP"])
            .current_dir(&dir)
            .env("EOM_SSH_AGENT_PLACES", places);
        match sock_var {
            Some(v) => cmd.env("SSH_AUTH_SOCK", v),
            None => cmd.env_remove("SSH_AUTH_SOCK"),
        };
        let out = cmd.output().unwrap();
        assert!(out.status.success(), "{}", text(&out));
        assert!(
            text(&out).contains("a test signature worked without a prompt"),
            "{}",
            text(&out)
        );
        std::fs::read_to_string(&seen).unwrap()
    };

    let found = init("found", None, sock.to_str().unwrap());
    assert_eq!(
        found,
        sock.to_str().unwrap(),
        "git got the agent EO Mini found"
    );
    let kept = init("kept", Some("/the/persons/agent"), sock.to_str().unwrap());
    assert_eq!(
        kept, "/the/persons/agent",
        "a variable already set is left alone"
    );
    let none = init("none", None, "");
    assert_eq!(none, "", "no agent is made up");
}
