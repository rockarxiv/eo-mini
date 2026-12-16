//! The verify sandbox (plan §4).
//!
//! EO Mini runs the setup and test commands on code an agent wrote, outside
//! the host's own sandbox. From phase 2 it runs them inside an OS sandbox:
//! `bwrap` on Linux, `sandbox-exec` on macOS. Inside, the commands can write
//! only to the verify checkout, the item's build folder, a temporary folder, a
//! home folder and build caches EO Mini owns (one set per project, in its data
//! folder), never to the person's own caches. Build jobs are capped
//! (`verify.jobs`), so a test build doesn't take the whole machine. The
//! person's home folder and EO Mini's data folder are hidden, except for what
//! the commands need to read: the repository's git folder, the toolchains on
//! `PATH`, and what `verify.read` lists. The environment is cut down to an
//! allowlist, and the network is off unless the step asks for it (setup when
//! it runs, tests when `verify.network` is set).
//!
//! Windows has no sandbox yet: there the commands run as they are, with
//! everything the person's account can reach, and `eom doctor` warns about it.

use std::collections::BTreeSet;
use std::fs;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};

use anyhow::{Context, Result, anyhow, bail};

/// Environment variables passed into the sandbox as they are.
pub const PASS_ENV: &[&str] = &[
    "PATH",
    "LANG",
    "LANGUAGE",
    "TZ",
    "TERM",
    "USER",
    "LOGNAME",
    "SHELL",
    "JAVA_HOME",
    "GOROOT",
    "RUSTUP_HOME",
    "RUSTUP_TOOLCHAIN",
    "PYENV_ROOT",
    "PYENV_VERSION",
    "NVM_DIR",
    "NVM_BIN",
    "VOLTA_HOME",
    "ASDF_DIR",
    "ASDF_DATA_DIR",
    "SDKMAN_DIR",
    "BUN_INSTALL",
    "SSL_CERT_FILE",
    "SSL_CERT_DIR",
    "NODE_EXTRA_CA_CERTS",
    "DEVELOPER_DIR",
    "SDKROOT",
];

/// Passed in only when the network is on.
pub const NETWORK_ENV: &[&str] = &[
    "HTTP_PROXY",
    "HTTPS_PROXY",
    "NO_PROXY",
    "ALL_PROXY",
    "http_proxy",
    "https_proxy",
    "no_proxy",
    "all_proxy",
];

/// Toolchain homes that default to a folder in the person's home: when the
/// variable isn't set and the folder exists, the sandbox sets it, since the
/// sandbox's own `HOME` is elsewhere.
const HOME_TOOLCHAINS: &[(&str, &str)] = &[
    ("RUSTUP_HOME", ".rustup"),
    ("PYENV_ROOT", ".pyenv"),
    ("VOLTA_HOME", ".volta"),
    ("ASDF_DATA_DIR", ".asdf"),
    ("BUN_INSTALL", ".bun"),
];

/// The build caches EO Mini can own for a project (`verify.caches`), and the
/// variables that point each tool at them, relative to the caches folder.
pub const CACHES: &[(&str, &[(&str, &str)])] = &[
    (
        "npm",
        &[
            ("npm_config_cache", "npm"),
            ("YARN_CACHE_FOLDER", "yarn"),
            ("npm_config_store_dir", "pnpm-store"),
            ("BUN_INSTALL_CACHE_DIR", "bun"),
        ],
    ),
    ("cargo", &[("CARGO_HOME", "cargo")]),
    (
        "go",
        &[
            ("GOMODCACHE", "go/mod"),
            ("GOCACHE", "go/build"),
            ("GOPATH", "go/path"),
        ],
    ),
    (
        "pip",
        &[
            ("PIP_CACHE_DIR", "pip"),
            ("UV_CACHE_DIR", "uv"),
            ("POETRY_CACHE_DIR", "poetry"),
        ],
    ),
    ("gradle", &[("GRADLE_USER_HOME", "gradle")]),
    // Maven takes its repository as a system property.
    ("maven", &[("MAVEN_OPTS", "maven")]),
];

/// Whether `name` is a cache EO Mini knows.
pub fn known_cache(name: &str) -> bool {
    CACHES.iter().any(|(n, _)| *n == name)
}

/// What one sandboxed command may see and do.
#[derive(Debug, Clone, Default)]
pub struct Spec {
    /// Where the command runs; it must be one of `writable`.
    pub workdir: PathBuf,
    /// Folders the command may write. They're created if missing.
    pub writable: Vec<PathBuf>,
    /// Folders shown read-only, even inside a hidden one.
    pub readable: Vec<PathBuf>,
    /// Folders the command can't read: the person's home, EO Mini's data.
    pub hidden: Vec<PathBuf>,
    pub network: bool,
    /// The whole environment the command gets.
    pub env: Vec<(String, String)>,
}

/// The folders EO Mini owns for a project's sandbox, inside its data folder.
#[derive(Debug, Clone)]
pub struct Dirs {
    pub caches: PathBuf,
    pub home: PathBuf,
    pub tmp: PathBuf,
}

impl Dirs {
    /// `data_dir` is the project's data folder; `key` names the temporary
    /// folder (an item key, or `init` for the dry run).
    pub fn new(data_dir: &Path, key: &str) -> Dirs {
        Dirs {
            caches: data_dir.join("caches"),
            home: data_dir.join("sandbox").join("home"),
            tmp: data_dir.join("sandbox").join("tmp").join(key),
        }
    }
}

/// The settings a sandboxed run takes from `project.yaml`.
#[derive(Debug, Clone, Default)]
pub struct Settings<'a> {
    pub caches: &'a [String],
    pub env: &'a [String],
    pub read: &'a [PathBuf],
    /// The item's build folder, writable (`verify.reuse_build`).
    pub build: Option<&'a Path>,
    /// The most build jobs at once; `None` for no limit (`verify.jobs`).
    pub jobs: Option<u32>,
}

/// The item's build folder, beside its verify checkout: `<KEY>.build` for
/// `verify/<KEY>`. Check runs on the item reuse it (`verify.reuse_build`),
/// so only its first one builds from cold. It's the item's own, never shared
/// with another item, so one item's code can't leave anything in it for
/// another item's checks; it's emptied whenever the checkout is made anew,
/// and it goes when the checkout does.
pub fn build_dir(checkout: &Path) -> PathBuf {
    let mut name = checkout
        .file_name()
        .map(|n| n.to_os_string())
        .unwrap_or_default();
    name.push(".build");
    checkout.with_file_name(name)
}

/// How many build jobs a check run gets when `verify.jobs` isn't set: half
/// the machine's CPUs, at least one, so a test build's compilers and linkers
/// leave room for everything else.
pub fn default_jobs() -> u32 {
    let cpus = std::thread::available_parallelism()
        .map(|n| n.get())
        .unwrap_or(2);
    (cpus / 2).max(1) as u32
}

/// `verify.jobs` as a check run uses it: `None` (unset) is
/// [`default_jobs`], 0 is no limit.
pub fn resolve_jobs(jobs: Option<u32>) -> Option<u32> {
    match jobs {
        None => Some(default_jobs()),
        Some(0) => None,
        Some(n) => Some(n),
    }
}

/// The variables that cap build jobs. A value the person passes in
/// themselves, through `verify.env`, wins.
pub const JOBS_ENV: &[&str] = &["EOM_JOBS", "CARGO_BUILD_JOBS", "CMAKE_BUILD_PARALLEL_LEVEL"];

/// The environment for the build folder and the job limit: `EOM_BUILD_DIR`
/// and `CARGO_TARGET_DIR` (its `cargo` folder), and each of [`JOBS_ENV`].
/// Returns the variables and the folders the commands must be able to write.
pub fn build_env(build: Option<&Path>, jobs: Option<u32>) -> (Vec<(String, String)>, Vec<PathBuf>) {
    let mut env = Vec::new();
    let mut writable = Vec::new();
    if let Some(b) = build {
        let cargo = b.join("cargo");
        env.push(("EOM_BUILD_DIR".to_string(), b.to_string_lossy().to_string()));
        env.push((
            "CARGO_TARGET_DIR".to_string(),
            cargo.to_string_lossy().to_string(),
        ));
        writable.push(b.to_path_buf());
        writable.push(cargo);
    }
    if let Some(n) = jobs {
        for var in JOBS_ENV {
            env.push((var.to_string(), n.to_string()));
        }
    }
    (env, writable)
}

/// Builds the spec for a setup or test command in `workdir` (a verify
/// checkout), from the current process's environment.
pub fn spec(
    workdir: &Path,
    common_dir: &Path,
    data_dir: &Path,
    dirs: &Dirs,
    settings: &Settings,
    network: bool,
    extra_env: &[(&str, String)],
) -> Spec {
    let home = dirs::home_dir();
    let mut env: Vec<(String, String)> = Vec::new();
    for (k, v) in std::env::vars() {
        let pass = PASS_ENV.contains(&k.as_str())
            || k.starts_with("LC_")
            || settings.env.iter().any(|e| e == &k)
            || (network && NETWORK_ENV.contains(&k.as_str()));
        if pass {
            env.push((k, v));
        }
    }
    if let Some(h) = &home {
        for (var, sub) in HOME_TOOLCHAINS {
            let dir = h.join(sub);
            if !env.iter().any(|(k, _)| k == var) && dir.is_dir() {
                env.push((var.to_string(), dir.to_string_lossy().to_string()));
            }
        }
    }
    if !env.iter().any(|(k, _)| k == "PATH") {
        env.push(("PATH".into(), "/usr/local/bin:/usr/bin:/bin".into()));
    }
    let mut set = |k: &str, v: String| {
        env.retain(|(name, _)| name != k);
        env.push((k.to_string(), v));
    };
    set("HOME", dirs.home.to_string_lossy().to_string());
    set("TMPDIR", dirs.tmp.to_string_lossy().to_string());
    let mut writable = vec![workdir.to_path_buf(), dirs.home.clone(), dirs.tmp.clone()];
    for name in settings.caches {
        let Some((_, vars)) = CACHES.iter().find(|(n, _)| n == name) else {
            continue;
        };
        for (var, sub) in *vars {
            let dir = dirs.caches.join(sub);
            let value = if *var == "MAVEN_OPTS" {
                format!("-Dmaven.repo.local={}", dir.display())
            } else {
                dir.to_string_lossy().to_string()
            };
            set(var, value);
            writable.push(dir);
        }
    }
    if !network {
        // Fail fast and plainly rather than wait on a network that isn't there.
        set("CARGO_NET_OFFLINE", "true".into());
        set("GOPROXY", "off".into());
        set("npm_config_offline", "true".into());
    }
    for (k, v) in extra_env {
        set(k, v.clone());
    }
    let (build_vars, build_dirs) = build_env(settings.build, settings.jobs);
    for (k, v) in build_vars {
        let passed_in = JOBS_ENV.contains(&k.as_str())
            && settings.env.iter().any(|e| e == &k)
            && env.iter().any(|(n, _)| n == &k);
        if !passed_in {
            env.retain(|(n, _)| n != &k);
            env.push((k, v));
        }
    }
    writable.extend(build_dirs);

    let mut hidden: Vec<PathBuf> = Vec::new();
    if let Some(h) = &home {
        hidden.push(h.clone());
    }
    hidden.push(data_dir.to_path_buf());
    // All of EO Mini's data, not just this project's: other projects' stores too.
    if let Ok(root) = crate::paths::data_dir() {
        hidden.push(root);
    }

    // What the commands read from inside the hidden folders: the git folder,
    // the toolchains on PATH and in the toolchain variables, and what the
    // project lists.
    let mut readable: Vec<PathBuf> = vec![common_dir.to_path_buf()];
    let under_hidden = |p: &Path| hidden.iter().any(|h| p.starts_with(h));
    for (k, v) in &env {
        if k == "HOME" || k == "TMPDIR" || writable.iter().any(|w| w == Path::new(v)) {
            continue;
        }
        let candidates: Vec<PathBuf> = if k == "PATH" {
            std::env::split_paths(v).collect()
        } else if v.starts_with('/') {
            vec![PathBuf::from(v)]
        } else {
            Vec::new()
        };
        for p in candidates {
            if p.is_absolute() && p.exists() && under_hidden(&p) {
                readable.push(p);
            }
        }
    }
    readable.extend(settings.read.iter().cloned());

    Spec {
        workdir: workdir.to_path_buf(),
        writable,
        readable,
        hidden,
        network,
        env,
    }
}

/// What `eom doctor` says on Windows, where setup and tests run unsandboxed.
pub const NONE_ON_WINDOWS: &str = "Windows has no verify sandbox yet, so the setup and tests run without one: on code an agent wrote, they can read and change anything your account can, and reach the network";

/// What to do about it.
pub const NONE_ON_WINDOWS_FIX: &str = "Look over what an item's tests run before you trust a verify, or run EO Mini and Claude Code inside WSL, where the Linux sandbox (bwrap) works.";

/// The program that makes the sandbox on this machine.
#[derive(Debug, Clone, PartialEq)]
pub enum Tool {
    Bwrap(PathBuf),
    SandboxExec(PathBuf),
}

/// Finds the sandbox program, or says why there's none.
pub fn tool() -> Result<Tool> {
    if cfg!(target_os = "macos") {
        let p = PathBuf::from("/usr/bin/sandbox-exec");
        if p.is_file() {
            return Ok(Tool::SandboxExec(p));
        }
        bail!("/usr/bin/sandbox-exec isn't on this Mac");
    }
    if cfg!(target_os = "linux") {
        let from_path = std::env::var_os("PATH").and_then(|path| {
            std::env::split_paths(&path)
                .map(|d| d.join("bwrap"))
                .find(|p| p.is_file())
        });
        if let Some(p) = from_path.or_else(|| {
            let p = PathBuf::from("/usr/bin/bwrap");
            p.is_file().then_some(p)
        }) {
            return Ok(Tool::Bwrap(p));
        }
        bail!(
            "bubblewrap (bwrap) isn't installed; install it with your package manager (apt install bubblewrap, dnf install bubblewrap)"
        );
    }
    bail!("EO Mini has no verify sandbox for this operating system")
}

/// The real path, so the sandbox's rules match what the kernel sees (on macOS,
/// `/tmp` and `/var` are links into `/private`).
fn real(p: &Path) -> PathBuf {
    crate::paths::canonical(p).unwrap_or_else(|_| p.to_path_buf())
}

fn dedup(paths: Vec<PathBuf>) -> Vec<PathBuf> {
    let mut seen = BTreeSet::new();
    paths
        .into_iter()
        .map(|p| real(&p))
        .filter(|p| seen.insert(p.clone()))
        .collect()
}

/// A command that runs `sh -c <script>` inside the sandbox. Its stdio is left
/// for the caller to set.
pub fn command(tool: &Tool, spec: &Spec, script: &str) -> Result<Command> {
    for w in &spec.writable {
        fs::create_dir_all(w).with_context(|| format!("can't create {}", w.display()))?;
    }
    let writable = dedup(spec.writable.clone());
    let readable: Vec<PathBuf> = dedup(spec.readable.clone())
        .into_iter()
        .filter(|p| p.exists())
        .collect();
    let hidden: Vec<PathBuf> = dedup(spec.hidden.clone())
        .into_iter()
        .filter(|p| p.is_dir())
        .collect();
    let workdir = real(&spec.workdir);
    let mut c = match tool {
        Tool::Bwrap(bwrap) => {
            let mut c = Command::new(bwrap);
            c.args(["--die-with-parent", "--new-session", "--unshare-all"]);
            if spec.network {
                c.arg("--share-net");
            }
            c.args(["--ro-bind", "/", "/", "--dev", "/dev", "--proc", "/proc"]);
            c.args(["--tmpfs", "/tmp"]);
            // Shallower folders first, so a hidden folder inside another
            // isn't covered again by its parent's empty one.
            let mut hidden = hidden.clone();
            hidden.sort_by_key(|p| p.components().count());
            for h in &hidden {
                c.arg("--tmpfs").arg(h);
            }
            let mut ro = readable.clone();
            ro.sort_by_key(|p| p.components().count());
            for r in &ro {
                c.arg("--ro-bind").arg(r).arg(r);
            }
            let mut rw = writable.clone();
            rw.sort_by_key(|p| p.components().count());
            for w in &rw {
                c.arg("--bind").arg(w).arg(w);
            }
            c.arg("--chdir").arg(&workdir);
            c.args(["--", "/bin/sh", "-c", script]);
            c
        }
        Tool::SandboxExec(exec) => {
            let mut c = Command::new(exec);
            c.arg("-p")
                .arg(macos_profile(spec, &writable, &readable, &hidden));
            c.args(["/bin/sh", "-c", script]);
            c.current_dir(&workdir);
            c
        }
    };
    c.env_clear();
    for (k, v) in &spec.env {
        c.env(k, v);
    }
    c.current_dir(&workdir);
    Ok(c)
}

fn sbpl(p: &Path) -> String {
    let s = p.to_string_lossy();
    format!("\"{}\"", s.replace('\\', "\\\\").replace('"', "\\\""))
}

/// The `sandbox-exec` profile. Later rules win over earlier ones.
fn macos_profile(
    spec: &Spec,
    writable: &[PathBuf],
    readable: &[PathBuf],
    hidden: &[PathBuf],
) -> String {
    let mut p = String::from("(version 1)\n(allow default)\n");
    if !spec.network {
        p.push_str("(deny network*)\n");
        p.push_str("(allow network* (local ip \"localhost:*\"))\n");
        p.push_str("(allow network* (remote ip \"localhost:*\"))\n");
        p.push_str("(allow network* (remote unix-socket))\n");
        // Name lookups go through this socket; without them, an offline
        // test fails the way it would with no network at all.
        p.push_str("(deny network* (remote unix-socket (path-literal \"/private/var/run/mDNSResponder\")))\n");
    }
    for h in hidden {
        p.push_str(&format!("(deny file-read-data (subpath {}))\n", sbpl(h)));
    }
    for r in readable.iter().chain(writable) {
        p.push_str(&format!("(allow file-read-data (subpath {}))\n", sbpl(r)));
    }
    p.push_str("(deny file-write*)\n");
    p.push_str("(allow file-write* (subpath \"/dev\"))\n");
    for w in writable {
        p.push_str(&format!("(allow file-write* (subpath {}))\n", sbpl(w)));
    }
    p
}

/// Runs `true` in the sandbox in `dir`, to tell whether it can start here.
pub fn probe(dir: &Path) -> Result<()> {
    let tool = tool()?;
    let data = dir.join("data");
    let dirs = Dirs::new(&data, "probe");
    let work = dir.join("work");
    fs::create_dir_all(&work)?;
    let spec = spec(&work, dir, &data, &dirs, &Settings::default(), false, &[]);
    let out = command(&tool, &spec, "echo ok > probe && cat probe")?
        .stdin(Stdio::null())
        .output()
        .context("can't run the sandbox")?;
    let said = String::from_utf8_lossy(&out.stdout);
    if !out.status.success() || said.trim() != "ok" {
        let err = String::from_utf8_lossy(&out.stderr).trim().to_string();
        return Err(anyhow!(
            "the verify sandbox can't start: {}{}",
            if err.is_empty() {
                "it exited without running anything".to_string()
            } else {
                err
            },
            if matches!(tool, Tool::Bwrap(_)) {
                ". On Ubuntu 24.04 and later, AppArmor may block it: see bubblewrap's notes on unprivileged user namespaces"
            } else {
                ""
            }
        ));
    }
    Ok(())
}

/// Whether failing output looks like it was the sandbox, not the code: the
/// network being off, or a write the sandbox refused.
pub fn blocked_by(output: &str, network: bool) -> Option<&'static str> {
    const NETWORK: &[&str] = &[
        "Could not resolve host",
        "Temporary failure in name resolution",
        "Name or service not known",
        "nodename nor servname provided",
        "getaddrinfo ENOTFOUND",
        "getaddrinfo EAI_AGAIN",
        "Network is unreachable",
        "network is unreachable",
        "CARGO_NET_OFFLINE",
        "attempting to make an HTTP request, but --offline was specified",
        "GOPROXY=off",
        "module lookup disabled by GOPROXY=off",
        "ENOTCACHED",
    ];
    if !network && (NETWORK.iter().any(|m| output.contains(m)) || curl_unreachable(output)) {
        return Some(
            "the command seems to need the network, which the verify sandbox turns off for tests. If the tests need it, set `verify.network: true` in eom/project.yaml",
        );
    }
    if output.contains("Read-only file system") {
        return Some(
            "the command tried to write outside the folders the verify sandbox allows (the checkout, its build and temporary folders and EO Mini's caches). If a build tool needs a cache, list it under `verify.caches` in eom/project.yaml",
        );
    }
    None
}

/// Whether curl couldn't reach a host off this machine. Where the host's
/// name still resolves inside the sandbox (through a resolver reached over
/// a local socket), newer curl reports only "Could not connect to server",
/// without the system's reason. A loopback host is left out: the network
/// being off doesn't stop that, so its refusal is the test's own failure.
fn curl_unreachable(output: &str) -> bool {
    output.lines().any(|line| {
        let Some((_, rest)) = line.split_once("Failed to connect to ") else {
            return false;
        };
        if !(rest.contains("Could not connect to server")
            || rest.contains("Couldn't connect to server"))
        {
            return false;
        }
        // "Failed to connect to github.com port 443 after 5 ms: …"
        let host = rest.split(' ').next().unwrap_or("");
        let host = host.trim_start_matches('[').trim_end_matches(']');
        !(host == "localhost"
            || host.ends_with(".localhost")
            || host.starts_with("127.")
            || host == "::1"
            || host == "0.0.0.0")
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn caches_set_their_variables() {
        let tmp = tempfile::tempdir().unwrap();
        let data = tmp.path().join("data");
        let dirs = Dirs::new(&data, "APP-1");
        let caches = vec!["cargo".to_string(), "maven".to_string()];
        let s = spec(
            &tmp.path().join("work"),
            tmp.path(),
            &data,
            &dirs,
            &Settings {
                caches: &caches,
                ..Settings::default()
            },
            false,
            &[("EOM_ITEM", "APP-1".into())],
        );
        let get = |k: &str| s.env.iter().find(|(n, _)| n == k).map(|(_, v)| v.clone());
        assert_eq!(
            get("CARGO_HOME").unwrap(),
            data.join("caches").join("cargo").to_string_lossy()
        );
        assert!(
            get("MAVEN_OPTS")
                .unwrap()
                .starts_with("-Dmaven.repo.local=")
        );
        assert_eq!(get("HOME").unwrap(), dirs.home.to_string_lossy());
        assert_eq!(get("CARGO_NET_OFFLINE").as_deref(), Some("true"));
        assert_eq!(get("EOM_ITEM").as_deref(), Some("APP-1"));
        assert!(s.writable.contains(&data.join("caches/cargo")));
        assert!(s.hidden.contains(&data));
    }

    #[test]
    fn the_build_folder_and_the_job_limit() {
        let tmp = tempfile::tempdir().unwrap();
        let data = tmp.path().join("data");
        let checkout = data.join("verify").join("APP-1");
        let build = build_dir(&checkout);
        assert_eq!(build, data.join("verify").join("APP-1.build"));
        assert_ne!(build, build_dir(&data.join("verify").join("APP-2")));

        assert_eq!(resolve_jobs(Some(0)), None);
        assert_eq!(resolve_jobs(Some(4)), Some(4));
        assert_eq!(resolve_jobs(None), Some(default_jobs()));
        assert!(default_jobs() >= 1);

        let dirs = Dirs::new(&data, "APP-1");
        let make = |env: &[String], jobs: Option<u32>| {
            spec(
                &checkout,
                tmp.path(),
                &data,
                &dirs,
                &Settings {
                    env,
                    build: Some(&build),
                    jobs,
                    ..Settings::default()
                },
                false,
                &[],
            )
        };
        let s = make(&[], Some(3));
        let get = |s: &Spec, k: &str| s.env.iter().find(|(n, _)| n == k).map(|(_, v)| v.clone());
        assert_eq!(get(&s, "EOM_BUILD_DIR").unwrap(), build.to_string_lossy());
        assert_eq!(
            get(&s, "CARGO_TARGET_DIR").unwrap(),
            build.join("cargo").to_string_lossy()
        );
        for var in JOBS_ENV {
            assert_eq!(get(&s, var).as_deref(), Some("3"), "{var}");
        }
        assert!(s.writable.contains(&build));
        assert!(s.writable.contains(&build.join("cargo")));
        // Each variable is set once.
        assert_eq!(s.env.iter().filter(|(k, _)| k == "EOM_JOBS").count(), 1);

        // No limit, no build folder: none of it is set.
        let none = spec(
            &checkout,
            tmp.path(),
            &data,
            &dirs,
            &Settings::default(),
            false,
            &[],
        );
        for var in JOBS_ENV
            .iter()
            .chain(&["EOM_BUILD_DIR", "CARGO_TARGET_DIR"])
        {
            assert!(get(&none, var).is_none(), "{var}");
        }

        // A limit the person passes in through `verify.env` wins.
        // SAFETY: no other test reads this variable.
        unsafe { std::env::set_var("CMAKE_BUILD_PARALLEL_LEVEL", "7") };
        let s = make(&["CMAKE_BUILD_PARALLEL_LEVEL".to_string()], Some(3));
        unsafe { std::env::remove_var("CMAKE_BUILD_PARALLEL_LEVEL") };
        assert_eq!(get(&s, "CMAKE_BUILD_PARALLEL_LEVEL").as_deref(), Some("7"));
        assert_eq!(get(&s, "CARGO_BUILD_JOBS").as_deref(), Some("3"));
    }

    #[test]
    fn secrets_stay_out() {
        // SAFETY: tests in this module don't read this variable concurrently.
        unsafe { std::env::set_var("EOM_TEST_SECRET_TOKEN", "x") };
        let tmp = tempfile::tempdir().unwrap();
        let dirs = Dirs::new(tmp.path(), "k");
        let s = spec(
            tmp.path(),
            tmp.path(),
            tmp.path(),
            &dirs,
            &Settings::default(),
            true,
            &[],
        );
        assert!(!s.env.iter().any(|(k, _)| k == "EOM_TEST_SECRET_TOKEN"));
        let env = vec!["EOM_TEST_SECRET_TOKEN".to_string()];
        let s = spec(
            tmp.path(),
            tmp.path(),
            tmp.path(),
            &dirs,
            &Settings {
                env: &env,
                ..Settings::default()
            },
            true,
            &[],
        );
        assert!(s.env.iter().any(|(k, _)| k == "EOM_TEST_SECRET_TOKEN"));
    }

    #[test]
    fn sandbox_blocks_are_recognised() {
        assert!(blocked_by("curl: (6) Could not resolve host: example.com", false).is_some());
        assert!(blocked_by("curl: (6) Could not resolve host: example.com", true).is_none());
        let unreachable = "curl: (7) Failed to connect to github.com port 443 after 5 ms: Could not connect to server";
        assert!(blocked_by(unreachable, false).is_some());
        assert!(blocked_by(unreachable, true).is_none());
        for local in ["localhost", "127.0.0.1", "::1", "[::1]", "api.localhost"] {
            let refused = format!(
                "curl: (7) Failed to connect to {local} port 8080 after 0 ms: Could not connect to server"
            );
            assert!(blocked_by(&refused, false).is_none(), "{refused}");
        }
        assert!(blocked_by("cannot touch '/etc/x': Read-only file system", true).is_some());
        assert!(blocked_by("assertion failed: 1 == 2", false).is_none());
    }
}
