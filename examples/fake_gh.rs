//! Test support, Windows only in use: `tests/common` copies this program as
//! `gh.exe` and `glab.exe` into a folder first on the tests' path, and it
//! runs the fake of the same name in `tests/fake_gh` (a Python script) with
//! the same arguments, stdin, stdout and exit status. Windows runs only
//! `.exe` files by a bare name, so the scripts can't stand in for `gh` and
//! `glab` there by themselves.

use std::path::Path;
use std::process::{Command, exit};

fn main() {
    // Which fake to run: the name this copy was given (`gh` or `glab`).
    let name = std::env::current_exe()
        .ok()
        .and_then(|p| p.file_stem().map(|s| s.to_string_lossy().into_owned()))
        .filter(|s| s == "glab")
        .unwrap_or_else(|| "gh".to_string());
    let script = Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("tests/fake_gh")
        .join(&name);
    let args: Vec<String> = std::env::args().skip(1).collect();
    // `python` first: on Windows `python3` can be the Microsoft Store stub,
    // which starts but runs nothing.
    for python in ["python", "python3", "py"] {
        if let Ok(status) = Command::new(python).arg(&script).args(&args).status() {
            exit(status.code().unwrap_or(1));
        }
    }
    eprintln!(
        "{name} (fake): can't find Python to run {}",
        script.display()
    );
    exit(127);
}
