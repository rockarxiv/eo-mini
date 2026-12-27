//! Test support: `tests/release.rs` installs copies of this program as
//! `eom-tray`, which shows no window but answers and runs as the tray does.
//! A copy called `eom` answers what an update asks of a release's `eom`.
//! Each copy ends with a line that says its version, so that two differ.
//! `FAKE_TRAY_STATE` names the folder where the one that runs says so.

use std::path::Path;
use std::process::exit;
use std::time::{Duration, Instant};
use std::{env, fs, thread};

/// Longer than any test takes, so that none is left behind.
const LONG: Duration = Duration::from_secs(120);

fn main() {
    let exe = env::current_exe().unwrap();
    let own = fs::read(&exe).unwrap();
    let mark = b"\nfake-tray-version:";
    let at = own.windows(mark.len()).rposition(|w| w == mark).unwrap();
    let version = String::from_utf8_lossy(&own[at + mark.len()..]).into_owned();
    if exe.file_stem().unwrap() == "eom" {
        match env::args().nth(1).unwrap().as_str() {
            "--version" => println!("eom {version} (contract 1, schema 2)"),
            "install" => println!("{{}}"),
            _ => exit(1),
        }
        return;
    }
    if version == "broken" {
        eprintln!("error while loading shared libraries: libfake.so");
        exit(127);
    }
    let arg = env::args().nth(1).unwrap_or_default();
    if arg == "--version" {
        println!("eom-tray {version}");
        return;
    }
    let state = env::var("FAKE_TRAY_STATE").unwrap();
    let file = |name: &str| Path::new(&state).join(name);
    if arg == "--close" {
        let Ok(running) = fs::read_to_string(file("running")) else {
            println!("none");
            return;
        };
        if file("stuck").exists() {
            eprintln!("the one that runs didn't close");
            exit(1);
        }
        fs::write(file("close"), "").unwrap();
        until(|| !file("running").exists());
        fs::remove_file(file("close")).unwrap();
        println!("{}", running.split(' ').next().unwrap());
        return;
    }
    if version == "crashes" {
        exit(3);
    }
    let kind = if arg == "--window" { "window" } else { "tray" };
    fs::write(file("running"), format!("{kind} {version}")).unwrap();
    until(|| file("close").exists());
    fs::remove_file(file("running")).unwrap();
}

fn until(done: impl Fn() -> bool) {
    let begun = Instant::now();
    while !done() && begun.elapsed() < LONG {
        thread::sleep(Duration::from_millis(10));
    }
}
