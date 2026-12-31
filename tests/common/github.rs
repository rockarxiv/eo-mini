//! A fake GitHub for the publishing tests: a bare repository as `origin`, and
//! the fake `gh` in `tests/fake_gh`, whose pull requests live in a JSON file
//! in the project's git folder.

use std::path::{Path, PathBuf};

use serde_json::{Value, json};

use super::{Repo, git};

pub const SLUG: &str = "acme/app";

pub struct Github {
    _tmp: tempfile::TempDir,
    /// The bare repository standing in for GitHub's copy.
    pub remote: PathBuf,
    state: PathBuf,
}

impl Github {
    /// Makes `origin` a bare repository holding the project's `main`, and
    /// starts the fake GitHub with no pull requests.
    pub fn attach(repo: &Repo) -> Github {
        let tmp = tempfile::tempdir().unwrap();
        let remote = tmp.path().join("app.git");
        git(
            tmp.path(),
            &["init", "-q", "--bare", "-b", "main", "app.git"],
        );
        git(
            &repo.dir,
            &["remote", "add", "origin", remote.to_str().unwrap()],
        );
        git(&repo.dir, &["push", "-q", "origin", "main"]);
        let common = git(
            &repo.dir,
            &["rev-parse", "--path-format=absolute", "--git-common-dir"],
        );
        let state = Path::new(&common).join("fake-github.json");
        let gh = Github {
            _tmp: tmp,
            remote,
            state,
        };
        gh.save(&json!({
            "repo": SLUG,
            "login": "me",
            "prs": [],
            "next": 1,
            "remote": gh.remote,
            "drafts": true,
        }));
        gh
    }

    /// The same GitHub as another clone sees it: its pull requests as they
    /// are now, in the clone at `dir`.
    pub fn seen_from(&self, dir: &Path) -> Github {
        let common = git(
            dir,
            &["rev-parse", "--path-format=absolute", "--git-common-dir"],
        );
        let gh = Github {
            _tmp: tempfile::tempdir().unwrap(),
            remote: self.remote.clone(),
            state: Path::new(&common).join("fake-github.json"),
        };
        gh.save(&self.load());
        gh
    }

    /// Lets this repository's `gh` calls read `other`, another repository on
    /// the same GitHub, as the signed-in account can.
    pub fn can_read(&self, other: &Github) {
        let slug = other.load()["repo"].as_str().unwrap().to_string();
        self.set("elsewhere", json!({ slug: other.state }));
    }

    pub fn load(&self) -> Value {
        serde_json::from_str(&std::fs::read_to_string(&self.state).unwrap()).unwrap()
    }

    pub fn save(&self, v: &Value) {
        let tmp = self.state.with_extension("json.test-tmp");
        std::fs::write(&tmp, serde_json::to_string_pretty(v).unwrap()).unwrap();
        std::fs::rename(&tmp, &self.state).unwrap();
    }

    /// Loads, changes and saves the state while holding the fake `gh`'s
    /// lock, so a `gh` call running at the same time can't undo the change.
    pub fn change<T>(&self, f: impl FnOnce(&mut Value) -> T) -> T {
        let lock = self.state.with_extension("json.lock");
        let deadline = std::time::Instant::now() + std::time::Duration::from_secs(30);
        while std::fs::create_dir(&lock).is_err() {
            assert!(
                std::time::Instant::now() < deadline,
                "the fake GitHub stayed locked"
            );
            std::thread::sleep(std::time::Duration::from_millis(10));
        }
        let mut st = self.load();
        let out = f(&mut st);
        self.save(&st);
        std::fs::remove_dir(&lock).unwrap();
        out
    }

    pub fn pr(&self, n: i64) -> Value {
        self.load()["prs"]
            .as_array()
            .unwrap()
            .iter()
            .find(|p| p["number"] == n)
            .cloned()
            .unwrap_or_else(|| panic!("no PR #{n}"))
    }

    pub fn prs(&self) -> Vec<Value> {
        self.load()["prs"].as_array().unwrap().clone()
    }

    /// Changes PR `n`'s fields, as someone on GitHub would.
    pub fn set_pr(&self, n: i64, f: impl FnOnce(&mut Value)) {
        self.change(|st| {
            let pr = st["prs"]
                .as_array_mut()
                .unwrap()
                .iter_mut()
                .find(|p| p["number"] == n)
                .unwrap();
            f(pr);
        })
    }

    pub fn set(&self, key: &str, v: Value) {
        self.change(|st| {
            st[key] = v;
        })
    }

    /// Adds a comment to PR `n`: `kind` is "comment" (the conversation),
    /// "review" (with `extra.state`) or "inline" (with `extra.path`/`line`).
    pub fn comment(&self, n: i64, kind: &str, user: &str, body: &str, extra: Value) -> i64 {
        self.change(|st| {
            let id = st["next_comment"].as_i64().unwrap_or(1000);
            st["next_comment"] = json!(id + 1);
            let mut c = json!({ "id": id, "kind": kind, "pr": n, "user": user, "body": body });
            if let Value::Object(m) = extra {
                for (k, v) in m {
                    c[k] = v;
                }
            }
            if !st["comments"].is_array() {
                st["comments"] = json!([]);
            }
            st["comments"].as_array_mut().unwrap().push(c);
            id
        })
    }

    /// Lets `user` push to the repository.
    pub fn add_collaborator(&self, user: &str) {
        self.change(|st| {
            if !st["collaborators"].is_array() {
                st["collaborators"] = json!([]);
            }
            st["collaborators"]
                .as_array_mut()
                .unwrap()
                .push(json!(user));
        })
    }

    /// Records a finished check run on commit `sha`.
    pub fn check(&self, sha: &str, name: &str, conclusion: &str) {
        self.change(|st| {
            if !st["checks"].is_object() {
                st["checks"] = json!({});
            }
            let runs = st["checks"]
                .as_object_mut()
                .unwrap()
                .entry(sha.to_string())
                .or_insert(json!([]));
            let id = runs.as_array().unwrap().len() as i64 + 1 + (sha.len() as i64 * 1000);
            runs.as_array_mut().unwrap().push(json!({
                "id": id,
                "name": name,
                "status": "completed",
                "conclusion": conclusion,
                "html_url": format!("https://github.com/{SLUG}/runs/{id}"),
                "output": { "title": format!("{name} {conclusion}"), "summary": format!("{name} said: {conclusion}"), "text": "" },
            }));
        })
    }

    /// Records a failed GitHub Actions job on commit `sha`: a check run with
    /// no text of its own, whose log is `log`, or gone when it's `None`.
    /// Answers the job's id.
    pub fn failed_job(&self, sha: &str, name: &str, log: Option<&str>) -> i64 {
        self.change(|st| {
            let id = st["next_job"].as_i64().unwrap_or(7000);
            st["next_job"] = json!(id + 1);
            if !st["checks"].is_object() {
                st["checks"] = json!({});
            }
            st["checks"]
                .as_object_mut()
                .unwrap()
                .entry(sha.to_string())
                .or_insert(json!([]))
                .as_array_mut()
                .unwrap()
                .push(json!({
                    "id": id,
                    "name": name,
                    "status": "completed",
                    "conclusion": "failure",
                    "html_url": format!("https://github.com/{SLUG}/actions/runs/500/job/{id}"),
                    "output": { "title": null, "summary": null, "text": null },
                }));
            if !st["job_logs"].is_object() {
                st["job_logs"] = json!({});
            }
            st["job_logs"][id.to_string()] = json!(log);
            id
        })
    }

    /// How often a job's log was downloaded.
    pub fn logs_read(&self) -> usize {
        self.load()["calls"]
            .as_array()
            .into_iter()
            .flatten()
            .filter(|c| c.to_string().contains("actions/jobs/"))
            .count()
    }

    /// Posts a commit status on `sha`, the older way CI reports a result:
    /// `state` is `pending`, `success`, `failure` or `error`. A later one
    /// for the same `context` replaces it.
    pub fn status(&self, sha: &str, context: &str, state: &str) {
        self.change(|st| {
            let id = st["next_status"].as_i64().unwrap_or(1);
            st["next_status"] = json!(id + 1);
            if !st["statuses"].is_object() {
                st["statuses"] = json!({});
            }
            st["statuses"]
                .as_object_mut()
                .unwrap()
                .entry(sha.to_string())
                .or_insert(json!([]))
                .as_array_mut()
                .unwrap()
                .push(json!({
                    "id": id,
                    "context": context,
                    "state": state,
                    "description": format!("{context} said: {state}"),
                    "target_url": format!("https://ci.example.com/{id}"),
                }));
        })
    }

    /// Merges PR `n` on GitHub.
    pub fn merge(&self, n: i64) {
        self.set_pr(n, |p| {
            p["merged"] = json!(true);
            p["state"] = json!("closed");
        });
    }

    /// The remote's commit for `branch`, if it has the branch.
    pub fn tip(&self, branch: &str) -> Option<String> {
        let out = std::process::Command::new("git")
            .args([
                "--git-dir",
                self.remote.to_str().unwrap(),
                "rev-parse",
                "--verify",
                "--quiet",
            ])
            .arg(format!("refs/heads/{branch}"))
            .output()
            .unwrap();
        out.status
            .success()
            .then(|| String::from_utf8_lossy(&out.stdout).trim().to_string())
    }

    /// Commits `files` on `branch` from a separate clone and pushes, as a
    /// collaborator would.
    pub fn push_commit(&self, branch: &str, files: &[(&str, &str)], message: &str) -> String {
        let tmp = tempfile::tempdir().unwrap();
        let clone = tmp.path().join("clone");
        git(
            tmp.path(),
            &["clone", "-q", self.remote.to_str().unwrap(), "clone"],
        );
        git(&clone, &["checkout", "-q", branch]);
        for (path, body) in files {
            let p = clone.join(path);
            std::fs::create_dir_all(p.parent().unwrap()).unwrap();
            std::fs::write(p, body).unwrap();
        }
        git(&clone, &["add", "."]);
        git(&clone, &["commit", "-q", "-m", message]);
        git(&clone, &["push", "-q", "origin", branch]);
        git(&clone, &["rev-parse", "HEAD"])
    }
}
