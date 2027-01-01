//! The real tray on a real Windows desktop, started while the web view of
//! the tray before it still ends, as an update does. It puts an icon in the
//! taskbar, so it runs only when asked, as CI does:
//!
//! ```sh
//! cargo test -p eom-tray --test windows_restart -- --ignored
//! ```
#![cfg(all(windows, feature = "gui"))]

use std::fs::OpenOptions;
use std::os::windows::fs::OpenOptionsExt;
use std::process::{Child, Command};
use std::ptr::{null, null_mut};
use std::time::{Duration, Instant};

use windows_sys::Win32::UI::WindowsAndMessaging::{FindWindowExW, GetWindowThreadProcessId};

/// How long the folder stays in use. The day's first web view can take ten
/// seconds on a CI machine before it finds that out.
const HELD: Duration = Duration::from_secs(20);

/// Stopped when the test ends.
struct Tray(Child);

impl Drop for Tray {
    fn drop(&mut self) {
        let _ = self.0.kill();
        let _ = self.0.wait();
    }
}

impl Tray {
    /// Whether it made its icon, which it does once it has its web view.
    fn has_icon(&self) -> bool {
        let class: Vec<u16> = "tray_icon_app\0".encode_utf16().collect();
        let mut last = null_mut();
        loop {
            // SAFETY: the class ends in a nul and outlives the calls.
            unsafe {
                last = FindWindowExW(null_mut(), last, class.as_ptr(), null());
                if last.is_null() {
                    return false;
                }
                let mut owner = 0;
                GetWindowThreadProcessId(last, &mut owner);
                if owner == self.0.id() {
                    return true;
                }
            }
        }
    }
}

#[test]
#[ignore = "puts the tray's icon in this desktop's taskbar"]
fn a_tray_waits_for_the_web_view_of_the_last_one_to_end() {
    let dir = tempfile::tempdir().unwrap();
    let web = dir.path().join("web");
    std::fs::create_dir_all(web.join("EBWebView")).unwrap();
    // What a web view's browser process holds for as long as it runs.
    let held = OpenOptions::new()
        .write(true)
        .create_new(true)
        .share_mode(0)
        .open(web.join("EBWebView").join("lockfile"))
        .unwrap();

    let mut tray = Tray(
        Command::new(env!("CARGO_BIN_EXE_eom-tray"))
            .env("EOM_DATA_DIR", dir.path().join("data"))
            .env("WEBVIEW2_USER_DATA_FOLDER", &web)
            .spawn()
            .unwrap(),
    );
    let begun = Instant::now();
    while begun.elapsed() < HELD {
        let ended = tray.0.try_wait().unwrap();
        assert!(ended.is_none(), "the tray gave up: {ended:?}");
        assert!(!tray.has_icon(), "nothing kept the web view from starting");
        std::thread::sleep(Duration::from_millis(50));
    }
    drop(held);
    let freed = Instant::now();
    while !tray.has_icon() {
        let ended = tray.0.try_wait().unwrap();
        assert!(ended.is_none(), "the tray gave up: {ended:?}");
        assert!(
            freed.elapsed() < Duration::from_secs(60),
            "the tray never started"
        );
        std::thread::sleep(Duration::from_millis(50));
    }
}
