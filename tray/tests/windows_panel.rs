//! The real tray on a real Windows desktop: the panel opens on a press of
//! the icon and stays open, also once an item in it opened the browser,
//! until the person goes elsewhere or presses the icon again; and only one
//! tray runs. It moves the mouse and opens the browser, so it runs only when
//! asked, as CI does:
//!
//! ```sh
//! cargo test -p eom-tray --test windows_panel -- --ignored
//! ```
#![cfg(all(windows, feature = "gui"))]

use std::mem::{size_of, zeroed};
use std::path::Path;
use std::process::{Child, Command};
use std::ptr::{null, null_mut};
use std::time::{Duration, Instant};

use eom::registry::{NewProject, Registry};
use eom::store::Store;
use windows_sys::Win32::Foundation::{HWND, POINT, RECT};
use windows_sys::Win32::UI::Input::KeyboardAndMouse::{
    INPUT, INPUT_MOUSE, MOUSEEVENTF_LEFTDOWN, MOUSEEVENTF_LEFTUP, SendInput,
};
use windows_sys::Win32::UI::Shell::{NOTIFYICONIDENTIFIER, Shell_NotifyIconGetRect};
use windows_sys::Win32::UI::WindowsAndMessaging::{
    AllowSetForegroundWindow, FindWindowExW, GA_ROOT, GetAncestor, GetSystemMetrics, GetWindowRect,
    GetWindowThreadProcessId, IsWindowVisible, PostMessageW, SM_CXSCREEN, SM_CYSCREEN,
    SetCursorPos, WM_LBUTTONDOWN, WM_LBUTTONUP, WindowFromPoint,
};

/// The message tray-icon has the taskbar send for its icon
/// (`WM_USER_TRAYICON` in tray-icon 0.28).
const TRAY_MESSAGE: u32 = 6002;

fn pause(ms: u64) {
    std::thread::sleep(Duration::from_millis(ms));
}

/// Waits until `ready` gives something, or fails saying what never came.
fn wait_for<T>(what: &str, secs: u64, mut ready: impl FnMut() -> Option<T>) -> T {
    let start = Instant::now();
    loop {
        if let Some(t) = ready() {
            return t;
        }
        assert!(start.elapsed() < Duration::from_secs(secs), "{what}");
        pause(20);
    }
}

/// `eom-tray`, stopped when the test ends.
struct Tray {
    child: Child,
    panel: HWND,
    icon: HWND,
    icon_id: u32,
}

impl Drop for Tray {
    fn drop(&mut self) {
        let _ = self.child.kill();
        let _ = self.child.wait();
    }
}

/// That process's top-level window of that class or title.
fn window_of(pid: u32, class: Option<&str>, title: Option<&str>) -> Option<HWND> {
    let wide = |s: &str| s.encode_utf16().chain([0]).collect::<Vec<u16>>();
    let (class, title) = (class.map(wide), title.map(wide));
    let ptr = |s: &Option<Vec<u16>>| s.as_ref().map_or(null(), |s| s.as_ptr());
    let mut last = null_mut();
    loop {
        // SAFETY: the strings end in a nul and outlive the calls.
        unsafe {
            last = FindWindowExW(null_mut(), last, ptr(&class), ptr(&title));
            if last.is_null() {
                return None;
            }
            let mut owner = 0;
            GetWindowThreadProcessId(last, &mut owner);
            if owner == pid {
                return Some(last);
            }
        }
    }
}

impl Tray {
    fn start(data: &Path) -> Tray {
        let child = Command::new(env!("CARGO_BIN_EXE_eom-tray"))
            .env("EOM_DATA_DIR", data)
            .spawn()
            .unwrap();
        let pid = child.id();
        // From here on it's stopped even if a wait fails.
        let mut tray = Tray {
            child,
            panel: null_mut(),
            icon: null_mut(),
            icon_id: 0,
        };
        tray.icon = wait_for("eom-tray never made its icon", 60, || {
            window_of(pid, Some("tray_icon_app"), None)
        });
        tray.panel = wait_for("eom-tray never made its panel", 10, || {
            window_of(pid, None, Some("EO Mini"))
        });
        let icon = tray.icon;
        tray.icon_id = wait_for("the taskbar never took the icon", 60, || {
            (0..10).find(|id| icon_rect(icon, *id).is_some())
        });
        // The page's first load.
        pause(2000);
        tray
    }

    fn open(&self) -> bool {
        // SAFETY: a call that only asks, on a handle that may even be stale.
        unsafe { IsWindowVisible(self.panel) != 0 }
    }

    fn rect(&self) -> RECT {
        // SAFETY: `r` holds a RECT.
        unsafe {
            let mut r: RECT = zeroed();
            GetWindowRect(self.panel, &mut r);
            r
        }
    }

    /// A press of the icon. Windows may keep a new icon in the overflow, so
    /// the press lands on the taskbar, which takes the foreground as it does
    /// for a press on the icon, and the icon's messages come from here.
    fn press_icon(&self) {
        let r = icon_rect(self.icon, self.icon_id).expect("the icon is in the taskbar");
        click(30, (r.top + r.bottom) / 2);
        // SAFETY: plain messages to the icon's window.
        unsafe {
            AllowSetForegroundWindow(self.child.id());
            for button in [WM_LBUTTONDOWN, WM_LBUTTONUP] {
                PostMessageW(
                    self.icon,
                    TRAY_MESSAGE,
                    self.icon_id as usize,
                    button as isize,
                );
            }
        }
    }

    /// Presses the icon and checks that the panel opens and stays open.
    fn opens_and_stays(&self, when: &str) {
        self.press_icon();
        wait_for(
            &format!("the panel didn't open, or closed at once, {when}"),
            5,
            || self.open().then_some(()),
        );
        self.stays_open(when);
    }

    fn stays_open(&self, when: &str) {
        let start = Instant::now();
        while start.elapsed() < Duration::from_millis(1500) {
            assert!(
                self.open(),
                "the panel closed by itself after {} ms, {when}",
                start.elapsed().as_millis()
            );
            pause(2);
        }
    }

    fn closes(&self, when: &str) {
        wait_for(&format!("the panel stayed open {when}"), 5, || {
            (!self.open()).then_some(())
        });
    }

    /// Presses the item in the panel, which closes the panel and opens the
    /// browser: down the list until the press lands on it.
    fn press_item(&self) {
        let r = self.rect();
        let (x, height) = ((r.left + r.right) / 2, r.bottom - r.top);
        for percent in (30..80).step_by(5) {
            click(x, r.top + height * percent / 100);
            pause(500);
            if !self.open() {
                // Long enough for the browser to come to the front.
                pause(4000);
                return;
            }
        }
        panic!("no press in the panel opened the item");
    }

    /// Clicks another window, which closes the panel. Returns once a press
    /// of the icon counts as a new one and not as part of that click.
    fn click_elsewhere(&self, when: &str) {
        // SAFETY: calls that only ask.
        let (x, y) = unsafe { (GetSystemMetrics(SM_CXSCREEN), GetSystemMetrics(SM_CYSCREEN)) };
        let (x, y) = (x / 5, y / 4);
        // SAFETY: calls that only ask.
        let there = unsafe { GetAncestor(WindowFromPoint(POINT { x, y }), GA_ROOT) };
        assert!(there != self.panel, "the panel covers {x},{y}");
        click(x, y);
        self.closes(&format!("after a click elsewhere {when}"));
        pause(600);
    }
}

fn icon_rect(window: HWND, id: u32) -> Option<RECT> {
    // SAFETY: both are plain structs, with the size where Windows wants it.
    unsafe {
        let mut which: NOTIFYICONIDENTIFIER = zeroed();
        which.cbSize = size_of::<NOTIFYICONIDENTIFIER>() as u32;
        which.hWnd = window;
        which.uID = id;
        let mut r: RECT = zeroed();
        (Shell_NotifyIconGetRect(&which, &mut r) == 0).then_some(r)
    }
}

/// A press of the mouse's left button at that place.
fn click(x: i32, y: i32) {
    // SAFETY: `i` is a mouse INPUT of the size given.
    unsafe {
        SetCursorPos(x, y);
        pause(50);
        for button in [MOUSEEVENTF_LEFTDOWN, MOUSEEVENTF_LEFTUP] {
            let mut i: INPUT = zeroed();
            i.r#type = INPUT_MOUSE;
            i.Anonymous.mi.dwFlags = button;
            assert_eq!(SendInput(1, &i, size_of::<INPUT>() as i32), 1);
            pause(40);
        }
    }
}

/// A project with one item, whose PR's page is at an address that leads
/// nowhere (`.invalid`), in the data folder the environment names.
fn item_with_a_pr(data: &Path) {
    let store_dir = data.join("store");
    std::fs::create_dir_all(&store_dir).unwrap();
    let project = NewProject {
        name: "demo".into(),
        description: String::new(),
        key_prefix: "EOM".into(),
        worktree_folder: None,
        home_folders: vec![],
    };
    Registry::open()
        .unwrap()
        .create_project("p_demo", &project, &store_dir)
        .unwrap();
    let store = Store::create(&store_dir.join("store.db")).unwrap();
    store
        .conn()
        .execute(
            "INSERT INTO items (key, title, pipeline, state, step, pr_number, pr_url, created_at, updated_at)
             VALUES ('EOM-1', 'An item', 'delivery', 'open', 'watch-pr', 1,
                     'https://eo-mini.invalid/demo/demo/pull/1', 0, 0)",
            [],
        )
        .unwrap();
    let read = eom::overview::overview(0).unwrap();
    let item = read.projects.first().and_then(|p| p.running.first());
    assert!(item.is_some_and(|c| c.pr.is_some()), "{read:?}");
}

#[test]
#[ignore = "opens the tray and the browser on this desktop and moves the mouse"]
fn the_panel_stays_open_until_the_person_leaves_it() {
    let dir = tempfile::tempdir().unwrap();
    // SAFETY: the only test in this file, and nothing else runs yet.
    unsafe { std::env::set_var("EOM_DATA_DIR", dir.path()) };
    item_with_a_pr(dir.path());
    let mut tray = Tray::start(dir.path());
    assert!(!tray.open(), "the panel starts closed");

    tray.opens_and_stays("the first time");
    tray.click_elsewhere("the first time");

    tray.opens_and_stays("before an item is pressed");
    tray.press_item();
    for round in 1..=3 {
        let when = format!("after an item was opened, round {round}");
        tray.opens_and_stays(&when);
        tray.click_elsewhere(&when);
    }

    tray.opens_and_stays("before the second press");
    tray.press_icon();
    tray.closes("after a second press of the icon");
    pause(1000);
    assert!(!tray.open(), "the second press opened the panel again");

    // Another start opens this one's panel and ends.
    let again = |args: &[&str]| {
        Command::new(env!("CARGO_BIN_EXE_eom-tray"))
            .args(args)
            .env("EOM_DATA_DIR", dir.path())
            .spawn()
            .unwrap()
    };
    let mut second = again(&[]);
    let ended = wait_for("the second tray kept running", 15, || {
        second.try_wait().unwrap()
    });
    assert!(ended.success(), "{ended}");
    wait_for("the second start didn't open the panel", 5, || {
        tray.open().then_some(())
    });
    tray.stays_open("on a second start");
    assert!(tray.child.try_wait().unwrap().is_none());

    // The window takes the tray's place.
    let mut window = again(&["--window"]);
    let ended = wait_for("the tray didn't close for the window", 15, || {
        tray.child.try_wait().unwrap()
    });
    // And a later start finds the window.
    let mut later = again(&["--window"]);
    let found = wait_for("the second window kept running", 15, || {
        later.try_wait().unwrap()
    });
    let still = window.try_wait().unwrap();
    let _ = window.kill();
    let _ = window.wait();
    assert!(ended.success(), "{ended}");
    assert!(found.success(), "{found}");
    assert!(still.is_none(), "the window ended too: {still:?}");
}
