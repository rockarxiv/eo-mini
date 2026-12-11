//! What EO Mini asks GitHub, through the `gh` CLI.

use std::process::{Command, Stdio};
use std::time::{Duration, Instant};

use crate::git::Repo;

/// `owner/name` from a GitHub remote URL (`https://github.com/o/r.git`,
/// `git@github.com:o/r.git`, `ssh://git@github.com/o/r`).
pub fn slug_from_url(url: &str) -> Option<String> {
    let url = url.trim();
    let rest = url
        .strip_prefix("https://github.com/")
        .or_else(|| url.strip_prefix("http://github.com/"))
        .or_else(|| url.strip_prefix("git@github.com:"))
        .or_else(|| url.strip_prefix("ssh://git@github.com/"))
        .or_else(|| url.strip_prefix("git://github.com/"))?;
    let rest = rest.trim_end_matches('/');
    let rest = rest.strip_suffix(".git").unwrap_or(rest);
    let mut parts = rest.split('/');
    let (owner, name) = (parts.next()?, parts.next()?);
    if parts.next().is_some() || owner.is_empty() || name.is_empty() {
        return None;
    }
    let ok = |s: &str| {
        s.chars()
            .all(|c| c.is_ascii_alphanumeric() || matches!(c, '-' | '_' | '.'))
    };
    (ok(owner) && ok(name)).then(|| format!("{owner}/{name}"))
}

/// The GitHub repository `origin` points at, if it's on GitHub.
pub fn origin_slug(repo: &Repo) -> Option<String> {
    slug_from_url(&repo.config("remote.origin.url")?)
}

/// Runs `gh` with a time limit; its stdout when it succeeds.
pub fn gh(args: &[&str], limit: Duration) -> Option<String> {
    let mut child = Command::new("gh")
        .args(args)
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::null())
        .spawn()
        .ok()?;
    let started = Instant::now();
    loop {
        match child.try_wait() {
            Ok(Some(status)) => {
                let out = child.wait_with_output().ok()?;
                return status
                    .success()
                    .then(|| String::from_utf8_lossy(&out.stdout).trim().to_string());
            }
            Ok(None) if started.elapsed() > limit => {
                let _ = child.kill();
                let _ = child.wait();
                return None;
            }
            Ok(None) => std::thread::sleep(Duration::from_millis(50)),
            Err(_) => return None,
        }
    }
}

/// A warning when the base branch on GitHub requires signed commits, which
/// EO Mini's unsigned commits wouldn't meet. `None` when it doesn't, or when
/// GitHub can't say (no `gh`, no access to branch protection).
pub fn signed_commits_note(repo: &Repo) -> Option<String> {
    let slug = origin_slug(repo)?;
    let base = repo.default_branch();
    let path = format!("repos/{slug}/branches/{base}/protection/required_signatures");
    let out = gh(&["api", &path, "--jq", ".enabled"], Duration::from_secs(10))?;
    (out == "true").then(|| {
        format!(
            "GitHub requires signed commits on {base}, so EO Mini's commits must be signed for its pull requests to merge."
        )
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn slugs() {
        assert_eq!(
            slug_from_url("https://github.com/acme/app.git").as_deref(),
            Some("acme/app")
        );
        assert_eq!(
            slug_from_url("git@github.com:acme/app.git").as_deref(),
            Some("acme/app")
        );
        assert_eq!(
            slug_from_url("ssh://git@github.com/acme/app").as_deref(),
            Some("acme/app")
        );
        assert_eq!(slug_from_url("https://gitlab.com/acme/app"), None);
        assert_eq!(slug_from_url("https://github.com/acme"), None);
        assert_eq!(slug_from_url("/srv/git/app.git"), None);
    }
}
