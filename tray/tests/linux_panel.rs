//! The real tray on a real Linux desktop: the panel opens on a press of the
//! icon and stays open, also when the desktop passes the focus on or reports
//! the press twice as it opens, until the person goes elsewhere or presses
//! the icon again; it's as high as what it lists; and only one tray runs.
//! It needs an X display with nothing else on it, a session bus, xfwm4,
//! xdotool, xmessage and dbus-send, so it runs only when asked, as CI does:
//!
//! ```sh
//! xvfb-run -s "-screen 0 1280x800x24" dbus-run-session -- \
//!   cargo test -p eom-tray --test linux_panel -- --ignored
//! ```
#![cfg(all(target_os = "linux", feature = "gui"))]

use std::path::Path;
use std::process::{Child, Command, Stdio};
use std::time::{Duration, Instant};

/// Where the presses say the icon is: in a bar at the screen's bottom.
const ICON: (i32, i32) = (900, 780);
/// The panel's margin, which holds its shadow, on both sides.
const MARGINS: i32 = 24;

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
        pause(10);
    }
}

/// What a tool printed, or nothing when it failed.
fn output(program: &str, args: &[&str]) -> Option<String> {
    let out = Command::new(program)
        .args(args)
        .output()
        .unwrap_or_else(|e| panic!("this test needs {program}: {e}"));
    let text = String::from_utf8_lossy(&out.stdout).trim().to_string();
    (out.status.success() && !text.is_empty()).then_some(text)
}

fn xdotool(args: &[&str]) -> Option<String> {
    output("xdotool", args)
}

/// A program that's stopped when the test ends.
struct Running(Child);

impl Running {
    fn start(command: &mut Command) -> Running {
        Running(
            command
                .spawn()
                .unwrap_or_else(|e| panic!("{command:?}: {e}")),
        )
    }

    fn ended(&mut self) -> Option<i32> {
        self.0
            .try_wait()
            .unwrap()
            .map(|status| status.code().unwrap_or(-1))
    }
}

impl Drop for Running {
    fn drop(&mut self) {
        let _ = self.0.kill();
        let _ = self.0.wait();
    }
}

/// The open window of that title.
fn open_window(title: &str) -> Option<String> {
    let title = format!("^{title}$");
    let all = xdotool(&["search", "--onlyvisible", "--name", &title])?;
    all.lines().next().map(str::to_string)
}

fn panel() -> Option<String> {
    open_window("EO Mini")
}

/// The panel's place and size: x, y, width, height.
fn geometry() -> Option<[i32; 4]> {
    let all = xdotool(&["getwindowgeometry", "--shell", &panel()?])?;
    let get = |name: &str| {
        all.lines()
            .find_map(|l| l.strip_prefix(name)?.strip_prefix('='))
            .and_then(|v| v.parse().ok())
    };
    Some([get("X")?, get("Y")?, get("WIDTH")?, get("HEIGHT")?])
}

fn click(x: i32, y: i32) {
    let (x, y) = (x.to_string(), y.to_string());
    xdotool(&["mousemove", &x, &y, "click", "1"]);
}

fn eom_tray(data: &Path) -> Command {
    let mut c = Command::new(env!("CARGO_BIN_EXE_eom-tray"));
    c.env("EOM_DATA_DIR", data)
        .env("LIBGL_ALWAYS_SOFTWARE", "1")
        .stdout(Stdio::null());
    c
}

struct Desktop {
    tray: Running,
    /// Another window of the person's, at the screen's top left.
    other: String,
    _other: Running,
    _manager: Running,
}

impl Desktop {
    fn start(data: &Path) -> Desktop {
        let manager = Running::start(&mut Command::new("xfwm4"));
        pause(500);
        let other = Running::start(Command::new("xmessage").args([
            "-geometry",
            "300x200+50+50",
            "-title",
            "Elsewhere",
            "Another window",
        ]));
        let desktop = Desktop {
            tray: Running::start(&mut eom_tray(data)),
            other: wait_for("the other window never came", 20, || {
                open_window("Elsewhere")
            }),
            _other: other,
            _manager: manager,
        };
        wait_for("the tray never made its icon", 60, || {
            desktop.icon("org.freedesktop.DBus.Peer.Ping", &[])
        });
        // The page's first load.
        pause(2000);
        desktop
    }

    /// Calls the tray's icon as the desktop's bar does.
    fn icon(&self, method: &str, args: &[&str]) -> Option<String> {
        let to = format!("--dest=org.kde.StatusNotifierItem-{}-1", self.tray.0.id());
        let mut all = vec![
            "--session",
            "--print-reply",
            &to,
            "/StatusNotifierItem",
            method,
        ];
        all.extend(args);
        output("dbus-send", &all)
    }

    fn press_icon(&self) {
        let (x, y) = (format!("int32:{}", ICON.0), format!("int32:{}", ICON.1));
        self.icon("org.kde.StatusNotifierItem.Activate", &[&x, &y])
            .expect("the icon takes a press");
    }

    /// Clicks another window, which closes the panel once the desktop had
    /// its time to settle.
    fn click_elsewhere(&self, when: &str) {
        pause(500);
        click(150, 150);
        wait_for(
            &format!("the panel stayed open after a click elsewhere {when}"),
            5,
            || panel().is_none().then_some(()),
        );
        // A press now is a new one, not part of that click.
        pause(600);
    }
}

fn opens(when: &str) -> String {
    wait_for(&format!("the panel didn't open {when}"), 5, panel)
}

fn stays_open(when: &str) {
    let start = Instant::now();
    while start.elapsed() < Duration::from_millis(1500) {
        assert!(
            panel().is_some(),
            "the panel closed by itself within {} ms {when}",
            start.elapsed().as_millis()
        );
    }
}

/// A store with `items` running items, in the data folder the environment
/// names.
fn items(data: &Path, items: usize) {
    use eom::registry::{NewProject, Registry};
    use eom::store::Store;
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
    for i in 1..=items {
        store
            .conn()
            .execute(
                "INSERT INTO items (key, title, pipeline, state, step, created_at, updated_at)
                 VALUES (?1, 'An item', 'delivery', 'open', 'watch-pr', 0, 0)",
                [format!("EOM-{i}")],
            )
            .unwrap();
    }
}

#[test]
#[ignore = "opens the tray on this desktop and moves the mouse"]
fn the_panel_stays_open_until_the_person_leaves_it_and_only_one_tray_runs() {
    let dir = tempfile::tempdir().unwrap();
    // SAFETY: the only test in this file, and nothing else runs yet.
    unsafe { std::env::set_var("EOM_DATA_DIR", dir.path()) };
    let mut desktop = Desktop::start(dir.path());
    assert!(panel().is_none(), "the panel starts closed");

    for round in 1..=2 {
        let when = format!("on a press, round {round}");
        desktop.press_icon();
        opens(&when);
        stays_open(&when);
        desktop.click_elsewhere(&when);
    }

    // With nothing to list it's low, and right above the icon's bar.
    desktop.press_icon();
    opens("with no items");
    pause(500);
    let [_, y, _, low] = geometry().unwrap();
    assert!((100..250).contains(&low), "with no items it's {low} high");
    let bottom = y + low - MARGINS / 2;
    assert!(
        (ICON.1 - 40..=ICON.1).contains(&bottom),
        "it ends at {bottom}, the icon is at {}",
        ICON.1
    );
    desktop.click_elsewhere("with no items");

    // The desktop hands the focus to another window right as it opens.
    for round in 1..=3 {
        let when = format!("when the focus was passed on, round {round}");
        desktop.press_icon();
        let window = opens(&when);
        wait_for("the panel never got the focus", 5, || {
            (xdotool(&["getactivewindow"])? == window).then_some(())
        });
        xdotool(&["windowactivate", &desktop.other]);
        stays_open(&when);
        assert_eq!(xdotool(&["getactivewindow"]), Some(window), "{when}");
        desktop.click_elsewhere(&when);
    }

    // The desktop reports one press as two.
    desktop.press_icon();
    desktop.press_icon();
    opens("on a doubled press");
    stays_open("on a doubled press");
    desktop.press_icon();
    wait_for("the panel stayed open after a second press", 5, || {
        panel().is_none().then_some(())
    });
    pause(600);

    // Another start opens this one's panel and ends.
    let mut second = Running::start(&mut eom_tray(dir.path()));
    let code = wait_for("the second tray kept running", 15, || second.ended());
    assert_eq!(code, 0);
    opens("on a second start");
    stays_open("on a second start");
    assert_eq!(desktop.tray.ended(), None, "the first one runs on");
    desktop.click_elsewhere("on a second start");

    // More to list makes it higher, also once it was shown lower.
    items(dir.path(), 5);
    pause(5500);
    desktop.press_icon();
    opens("with items");
    wait_for("it never grew for its items", 5, || {
        (geometry()?[3] > low + 100).then_some(())
    });
    desktop.click_elsewhere("with items");

    // The window takes the tray's place, and a tray the window's.
    let mut window = Running::start(eom_tray(dir.path()).arg("--window"));
    let code = wait_for("the tray didn't close for the window", 15, || {
        desktop.tray.ended()
    });
    assert_eq!(code, 0);
    opens("as a window");
    desktop.tray = Running::start(&mut eom_tray(dir.path()));
    let code = wait_for("the window didn't close for the tray", 15, || {
        window.ended()
    });
    assert_eq!(code, 0);
    assert_eq!(desktop.tray.ended(), None);

    // One that was killed doesn't block the next.
    desktop.tray.0.kill().unwrap();
    desktop.tray.0.wait().unwrap();
    desktop.tray = Running::start(&mut eom_tray(dir.path()));
    pause(1500);
    assert_eq!(desktop.tray.ended(), None);
}
