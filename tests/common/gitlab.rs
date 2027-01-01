//! A fake GitLab for the forge tests: a bare repository as `origin`, and the
//! fake `glab` in `tests/fake_gh`, whose merge requests, notes and pipeline
//! statuses live in a JSON file in the project's git folder.

use std::path::{Path, PathBuf};

use serde_json::{Value, json};

use super::{Repo, git};
use eom::shipped::forge::{ForgeConfig, Kind};

pub const HOST: &str = "gitlab.example.com";
/// A project in a subgroup, so its id in the API needs encoding.
pub const PATH: &str = "acme/web/app";

/// Developer access in GitLab: enough to push.
pub const DEVELOPER: i64 = 30;
/// Reporter access: can comment, can't push.
pub const REPORTER: i64 = 20;

/// The `forge` setting for a project on the fake GitLab.
pub fn forge() -> ForgeConfig {
    ForgeConfig {
        kind: Some(Kind::Gitlab),
        host: Some(HOST.into()),
        repo: Some(PATH.into()),
    }
}

pub struct Gitlab {
    _tmp: tempfile::TempDir,
    /// The bare repository standing in for GitLab's copy.
    pub remote: PathBuf,
    state: PathBuf,
}

impl Gitlab {
    /// Makes `origin` a bare repository holding the project's `main`, and
    /// starts the fake GitLab with no merge requests.
    pub fn attach(repo: &Repo) -> Gitlab {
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
        let state = Path::new(&common).join("fake-gitlab.json");
        let gl = Gitlab {
            _tmp: tmp,
            remote,
            state,
        };
        gl.save(&json!({
            "host": HOST,
            "repo": PATH,
            "login": "me",
            "users": { "me": 100 },
            "members": {},
            "mrs": [],
            "next": 1,
            "remote": gl.remote,
        }));
        gl
    }

    /// The same GitLab as another clone sees it: its merge requests as they
    /// are now, in the clone at `dir`.
    pub fn seen_from(&self, dir: &Path) -> Gitlab {
        let common = git(
            dir,
            &["rev-parse", "--path-format=absolute", "--git-common-dir"],
        );
        let gl = Gitlab {
            _tmp: tempfile::tempdir().unwrap(),
            remote: self.remote.clone(),
            state: Path::new(&common).join("fake-gitlab.json"),
        };
        gl.save(&self.load());
        gl
    }

    pub fn load(&self) -> Value {
        serde_json::from_str(&std::fs::read_to_string(&self.state).unwrap()).unwrap()
    }

    pub fn save(&self, v: &Value) {
        let tmp = self.state.with_extension("json.test-tmp");
        std::fs::write(&tmp, serde_json::to_string_pretty(v).unwrap()).unwrap();
        std::fs::rename(&tmp, &self.state).unwrap();
    }

    /// Loads, changes and saves the state while holding the fake `glab`'s
    /// lock, so a call running at the same time can't undo the change.
    pub fn change<T>(&self, f: impl FnOnce(&mut Value) -> T) -> T {
        let lock = self.state.with_extension("json.lock");
        let deadline = std::time::Instant::now() + std::time::Duration::from_secs(30);
        while std::fs::create_dir(&lock).is_err() {
            assert!(
                std::time::Instant::now() < deadline,
                "the fake GitLab stayed locked"
            );
            std::thread::sleep(std::time::Duration::from_millis(10));
        }
        let mut st = self.load();
        let out = f(&mut st);
        self.save(&st);
        std::fs::remove_dir(&lock).unwrap();
        out
    }

    pub fn mr(&self, n: i64) -> Value {
        self.load()["mrs"]
            .as_array()
            .unwrap()
            .iter()
            .find(|m| m["iid"] == n)
            .cloned()
            .unwrap_or_else(|| panic!("no MR !{n}"))
    }

    pub fn mrs(&self) -> Vec<Value> {
        self.load()["mrs"].as_array().unwrap().clone()
    }

    /// Changes MR `n`'s fields, as someone on GitLab would.
    pub fn set_mr(&self, n: i64, f: impl FnOnce(&mut Value)) {
        self.change(|st| {
            let mr = st["mrs"]
                .as_array_mut()
                .unwrap()
                .iter_mut()
                .find(|m| m["iid"] == n)
                .unwrap();
            f(mr);
        })
    }

    /// Merges MR `n` on GitLab.
    pub fn merge(&self, n: i64) {
        self.set_mr(n, |m| m["state"] = json!("merged"));
    }

    /// Makes `user` a member with this access level (and a GitLab user).
    pub fn add_member(&self, user: &str, level: i64) -> i64 {
        self.change(|st| {
            let id = match st["users"][user].as_i64() {
                Some(id) => id,
                None => {
                    let id = 100 + st["users"].as_object().unwrap().len() as i64;
                    st["users"][user] = json!(id);
                    id
                }
            };
            st["members"][id.to_string()] = json!(level);
            id
        })
    }

    /// A GitLab user who isn't a member.
    pub fn add_user(&self, user: &str) -> i64 {
        self.change(|st| {
            let id = 100 + st["users"].as_object().unwrap().len() as i64;
            st["users"][user] = json!(id);
            id
        })
    }

    fn note(&self, n: i64, user: &str, body: &str, system: bool, position: Value) -> (i64, String) {
        self.change(|st| {
            let d = st["next_discussion"].as_i64().unwrap_or(1);
            st["next_discussion"] = json!(d + 1);
            let discussion = format!("d{d:039x}");
            let id = st["next_note"].as_i64().unwrap_or(2000);
            st["next_note"] = json!(id + 1);
            let mut note = json!({
                "id": id, "body": body, "author": { "username": user }, "system": system,
                "type": if position.is_object() { json!("DiffNote") } else { Value::Null },
            });
            if position.is_object() {
                note["position"] = position;
            }
            if !st["discussions"].is_array() {
                st["discussions"] = json!([]);
            }
            st["discussions"].as_array_mut().unwrap().push(json!({
                "id": discussion, "mr": n, "notes": [note],
            }));
            (id, discussion)
        })
    }

    /// A note in MR `n`'s conversation; its id.
    pub fn comment(&self, n: i64, user: &str, body: &str) -> i64 {
        self.note(n, user, body, false, Value::Null).0
    }

    /// A note on the diff of MR `n`: its id as EO Mini names it
    /// (`i<note>.<discussion>`).
    pub fn diff_note(&self, n: i64, user: &str, body: &str, path: &str, line: i64) -> String {
        let (id, d) = self.note(
            n,
            user,
            body,
            false,
            json!({ "new_path": path, "new_line": line, "old_path": path, "old_line": null }),
        );
        format!("i{id}.{d}")
    }

    /// A reply in the discussion of the note EO Mini names `to`
    /// (`i<note>.<discussion>`); its id, named the same way.
    pub fn reply(&self, to: &str, user: &str, body: &str) -> String {
        let (_, discussion) = to.split_once('.').unwrap();
        self.change(|st| {
            let id = st["next_note"].as_i64().unwrap_or(2000);
            st["next_note"] = json!(id + 1);
            let d = st["discussions"]
                .as_array_mut()
                .unwrap()
                .iter_mut()
                .find(|d| d["id"] == discussion)
                .unwrap();
            let mut note = d["notes"][0].clone();
            note["id"] = json!(id);
            note["body"] = json!(body);
            note["author"] = json!({ "username": user });
            d["notes"].as_array_mut().unwrap().push(note);
            format!("i{id}.{discussion}")
        })
    }

    /// One of GitLab's own notes, as when someone approves
    /// ("approved this merge request") or requests changes
    /// ("requested changes").
    pub fn system_note(&self, n: i64, user: &str, body: &str) {
        self.note(n, user, body, true, Value::Null);
    }

    /// The notes EO Mini wrote, in every discussion of MR `n`, with the
    /// discussion they're in.
    pub fn mine(&self, n: i64) -> Vec<(String, Value)> {
        let st = self.load();
        let mut out = Vec::new();
        for d in st["discussions"].as_array().cloned().unwrap_or_default() {
            if d["mr"] != n {
                continue;
            }
            for note in d["notes"].as_array().unwrap() {
                if note["author"]["username"] == "me" {
                    out.push((d["id"].as_str().unwrap().to_string(), note.clone()));
                }
            }
        }
        out
    }

    /// A pipeline job (or another CI's status) on commit `sha`; its id. A
    /// job's log is `log`.
    pub fn status(
        &self,
        sha: &str,
        name: &str,
        status: &str,
        allow_failure: bool,
        log: &str,
    ) -> i64 {
        self.change(|st| {
            let id = st["next_job"].as_i64().unwrap_or(7000);
            st["next_job"] = json!(id + 1);
            if !st["statuses"].is_object() {
                st["statuses"] = json!({});
            }
            let list = st["statuses"]
                .as_object_mut()
                .unwrap()
                .entry(sha.to_string())
                .or_insert(json!([]));
            list.as_array_mut().unwrap().push(json!({
                "id": id,
                "sha": sha,
                "name": name,
                "status": status,
                "allow_failure": allow_failure,
                "description": null,
                "target_url": format!("https://{HOST}/{PATH}/-/jobs/{id}"),
            }));
            if !st["traces"].is_object() {
                st["traces"] = json!({});
            }
            st["traces"][id.to_string()] = json!(log);
            id
        })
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
}
