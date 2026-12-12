//! Test support, Windows only in use: `tests/common` copies this program as
//! `gh.exe` into a folder first on the tests' path, and it runs the fake `gh`
//! in `tests/fake_gh/gh` (a Python script) with the same arguments, stdin,
//! stdout and exit status. Windows runs only `.exe` files by a bare name, so
//! the script can't stand in for `gh` there by itself.

use std::path::Path;
use std::process::{Command, exit};

fn main() {
    let script = Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/fake_gh/gh");
    let args: Vec<String> = std::env::args().skip(1).collect();
    // `python` first: on Windows `python3` can be the Microsoft Store stub,
    // which starts but runs nothing.
    for python in ["python", "python3", "py"] {
        if let Ok(status) = Command::new(python).arg(&script).args(&args).status() {
            exit(status.code().unwrap_or(1));
        }
    }
    eprintln!("gh (fake): can't find Python to run {}", script.display());
    exit(127);
}
