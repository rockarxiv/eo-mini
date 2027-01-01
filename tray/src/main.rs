//! `eom-tray`: the tray icon and its panel (phase 7). It reads EO Mini's
//! registry and stores every minute and whenever the panel opens, and
//! changes nothing. Pressing an item with a PR opens the PR in the browser.

#![cfg_attr(windows, windows_subsystem = "windows")]

use std::time::{Duration, Instant};

use eom::overview::{Overview, overview};
use eom_tray::icon::{self, Layout};
use eom_tray::panel::{self, MARGIN, Message, Theme};
use eom_tray::place::{self, Anchor, Rect};
use eom_tray::single::{self, Ask, Kind, Only, Start};
use eom_tray::visibility::{Leaving, Lost, Press, SETTLE, Visibility};
use tao::dpi::{LogicalSize, PhysicalPosition};
use tao::event::{Event, StartCause, WindowEvent};
use tao::event_loop::{ControlFlow, EventLoopBuilder, EventLoopProxy};
use tao::window::{Window, WindowBuilder};
use tray_icon::menu::{Menu, MenuEvent, MenuItem};
use tray_icon::{MouseButton, MouseButtonState, TrayIcon, TrayIconBuilder, TrayIconEvent};
use wry::{NewWindowResponse, WebView, WebViewBuilder};

/// How often the stores are read while the panel is closed.
const READ_EVERY: Duration = Duration::from_secs(60);
/// How often the panel's "Checked …" line is brought up to date.
const TICK: Duration = Duration::from_secs(15);

const USAGE: &str = "eom-tray: EO Mini's read-only tray. It shows the items in flight and the ones that need you. Click an item that has a pull request to open it in your browser; answer in your agent session.

Usage: eom-tray [--window | --close]

  --window   Show the panel in an ordinary window instead of the tray, for a
             desktop with no tray (GNOME without the AppIndicator extension).
  --close    Close the one that runs, and say which it was: tray, window or
             none. `eom self-update` does this before it replaces eom-tray.

Only one runs at a time. Starting it again opens the panel of the one that runs. Starting the other kind, the window or the tray, closes the one that runs and takes its place.
";

enum UserEvent {
    Tray(TrayIconEvent),
    Menu(MenuEvent),
    Page(Message),
    /// Windows: the panel's window stopped being the active one.
    #[cfg(windows)]
    Inactive,
    /// Every [`TICK`], from a thread of its own: the event loop's own timer
    /// (`ControlFlow::WaitUntil`) stops waking it on Linux's GTK loop.
    Tick,
    /// The desktop had [`SETTLE`] to settle after the panel opened.
    Settled,
    /// Another start of the tray asked this one.
    Asked(Ask),
}

struct State {
    theme: Theme,
    windowed: bool,
    overview: Overview,
    read_at: Option<Instant>,
    visibility: Visibility,
    anchor: Anchor,
    /// The panel's height in logical pixels, as the page last reported it.
    height: u32,
    /// What the icon last showed, so it's drawn again only when it changes.
    shown: Option<(usize, usize, [u8; 4])>,
}

/// PROBE ONLY.
fn probe(what: &str) {
    use std::io::Write;
    let Some(p) = std::env::var_os("EOM_TRAY_PROBE") else {
        return;
    };
    if let Ok(mut f) = std::fs::OpenOptions::new()
        .append(true)
        .create(true)
        .open(p)
    {
        let ms = eom::ids::now_ms() % 1_000_000;
        let _ = f.write_all(format!("{ms:>6} pid {} {what}\n", std::process::id()).as_bytes());
    }
}

fn main() {
    std::panic::set_hook(Box::new(|i| probe(&format!("PANIC {i}"))));
    let mut windowed = false;
    for arg in std::env::args().skip(1) {
        match arg.as_str() {
            "--window" => windowed = true,
            "--close" => std::process::exit(close()),
            "--version" | "-V" => {
                println!("eom-tray {}", eom::VERSION);
                return;
            }
            "--help" | "-h" => {
                print!("{USAGE}");
                return;
            }
            other => {
                eprintln!("eom-tray doesn't know `{other}`.\n\n{USAGE}");
                std::process::exit(2);
            }
        }
    }
    let only = match claim(if windowed { Kind::Window } else { Kind::Tray }) {
        Ok(only) => only,
        Err(code) => std::process::exit(code),
    };
    probe("claimed");
    let own_env = set_environment();

    #[allow(unused_mut)]
    let mut event_loop = EventLoopBuilder::<UserEvent>::with_user_event().build();
    #[cfg(target_os = "macos")]
    if !windowed {
        // A menu bar app: no Dock icon and no menu of its own.
        use tao::platform::macos::{ActivationPolicy, EventLoopExtMacOS};
        event_loop.set_activation_policy(ActivationPolicy::Accessory);
    }
    let proxy = event_loop.create_proxy();
    if let Some(only) = &only {
        let p = proxy.clone();
        let ask = move |ask| {
            probe(&format!("asked {ask:?}"));
            let _ = p.send_event(UserEvent::Asked(ask));
        };
        // Ending outright loses nothing: the tray only reads.
        let listening = only.listen(single::or_end(ask, single::GRACE, || {
            probe("grace over, exits");
            std::process::exit(0)
        }));
        if let Err(e) = listening {
            eprintln!("Starting eom-tray again won't open this one's panel ({e}).");
        }
    }
    {
        let p = proxy.clone();
        TrayIconEvent::set_event_handler(Some(move |e| {
            let _ = p.send_event(UserEvent::Tray(e));
        }));
        let p = proxy.clone();
        MenuEvent::set_event_handler(Some(std::sync::Arc::new(move |e: MenuEvent| {
            let _ = p.send_event(UserEvent::Menu(e));
        })));
        let p = proxy.clone();
        std::thread::spawn(move || {
            loop {
                std::thread::sleep(TICK);
                if p.send_event(UserEvent::Tick).is_err() {
                    break;
                }
            }
        });
    }

    let theme = Theme::native();
    let window = build_window(&event_loop, theme, windowed);
    probe("web view begins");
    let webview = build_webview(&window, || {
        let p = proxy.clone();
        WebViewBuilder::new()
            .with_html(panel::page(theme, windowed))
            .with_transparent(!windowed)
            .with_new_window_req_handler(|_, _| NewWindowResponse::Deny)
            .with_ipc_handler(move |req| {
                if let Some(m) = Message::parse(req.body()) {
                    let _ = p.send_event(UserEvent::Page(m));
                }
            })
    });
    probe("web view made");

    #[cfg(windows)]
    {
        let p = proxy.clone();
        win::on_inactive(&window, move || {
            let _ = p.send_event(UserEvent::Inactive);
        });
    }

    let mut state = State {
        theme,
        windowed,
        overview: Overview::default(),
        read_at: None,
        visibility: Visibility::new(Leaving::native(), windowed),
        anchor: Anchor {
            icon: None,
            point: (0, 0),
        },
        height: 300,
        shown: None,
    };
    let show_item = MenuItem::new("Show EO Mini", true, None);
    let quit_item = MenuItem::new("Quit EO Mini tray", true, None);
    let mut tray: Option<TrayIcon> = None;

    event_loop.run(move |event, _, control_flow| {
        // Nobody else runs until this one ends.
        let _ = &only;
        if *control_flow != ControlFlow::Exit {
            *control_flow = ControlFlow::Wait;
        }
        match event {
            Event::NewEvents(StartCause::Init) => {
                if !state.windowed {
                    // macOS wants the tray made once the loop runs.
                    let menu = Menu::new();
                    if cfg!(target_os = "linux") {
                        // The tray host keeps right clicks to itself and
                        // shows this menu; a left click opens the panel.
                        let _ = menu.append(&show_item);
                    }
                    let _ = menu.append(&quit_item);
                    match TrayIconBuilder::new()
                        .with_menu(Box::new(menu))
                        .with_menu_on_left_click(false)
                        .with_tooltip("EO Mini")
                        .with_icon(to_icon(icon::draw(layout(), 0, false)))
                        .build()
                    {
                        Ok(t) => tray = Some(t),
                        Err(e) => {
                            eprintln!(
                                "eom-tray can't put its icon in the tray ({e}). Run `eom-tray --window` to see the panel in a window."
                            );
                            *control_flow = ControlFlow::Exit;
                            return;
                        }
                    }
                }
                refresh(&mut state, &webview, tray.as_ref());
            }
            Event::UserEvent(UserEvent::Tick) => {
                if state.read_at.is_none_or(|t| t.elapsed() >= READ_EVERY) {
                    refresh(&mut state, &webview, tray.as_ref());
                } else if state.visibility.visible() {
                    render(&state, &webview);
                }
            }
            Event::UserEvent(UserEvent::Tray(TrayIconEvent::Click {
                button: MouseButton::Left,
                button_state: MouseButtonState::Up,
                position,
                rect,
                ..
            })) => match state.visibility.pressed(Instant::now()) {
                Press::Close => hide(&mut state, &window),
                Press::Nothing => {}
                Press::Open => {
                    state.anchor = Anchor {
                        icon: Some(Rect {
                            x: rect.position.x.round() as i32,
                            y: rect.position.y.round() as i32,
                            width: rect.size.width,
                            height: rect.size.height,
                        }),
                        point: (position.x.round() as i32, position.y.round() as i32),
                    };
                    show(&mut state, &window, &webview, tray.as_ref(), &proxy);
                }
            },
            #[cfg(windows)]
            Event::UserEvent(UserEvent::Inactive) => {
                lost(&mut state, &window, Lost::Activation);
            }
            Event::UserEvent(UserEvent::Menu(e)) => {
                if e.id == quit_item.id() {
                    *control_flow = ControlFlow::Exit;
                } else if e.id == show_item.id() && !state.visibility.visible() {
                    state.anchor = Anchor {
                        icon: None,
                        point: (0, 0),
                    };
                    show(&mut state, &window, &webview, tray.as_ref(), &proxy);
                }
            }
            Event::UserEvent(UserEvent::Asked(Ask::Close)) => {
                probe("loop closes");
                *control_flow = ControlFlow::Exit;
            }
            Event::UserEvent(UserEvent::Asked(Ask::Show)) => {
                if state.visibility.visible() {
                    if state.windowed {
                        window.set_minimized(false);
                    }
                    window.set_focus();
                } else {
                    if let Some(icon) = tray.as_ref().and_then(icon_place) {
                        state.anchor = icon;
                    }
                    show(&mut state, &window, &webview, tray.as_ref(), &proxy);
                }
            }
            Event::UserEvent(UserEvent::Settled) => {
                if state
                    .visibility
                    .settled(window.is_focused(), Instant::now())
                {
                    window.set_focus();
                }
            }
            Event::UserEvent(UserEvent::Page(Message::Open(item))) => {
                if let Some(url) = panel::pr_to_open(&state.overview, &item) {
                    open_in_browser(url, &own_env);
                    if !state.windowed {
                        hide(&mut state, &window);
                    }
                }
            }
            Event::UserEvent(UserEvent::Page(Message::Height(h))) => {
                state.height = h.min(panel::MAX_HEIGHT);
                resize(&state, &window);
                if state.visibility.visible() && !state.windowed {
                    position(&state, &window);
                }
            }
            Event::WindowEvent { event, .. } => match event {
                WindowEvent::Focused(false) => lost(&mut state, &window, Lost::Focus),
                WindowEvent::CloseRequested => {
                    if state.windowed {
                        *control_flow = ControlFlow::Exit;
                    } else {
                        hide(&mut state, &window);
                    }
                }
                _ => {}
            },
            _ => {}
        }
    });
}

/// Claims the right to run as the only one, or tells the one that runs and
/// gives the code to exit with. `None` where that can't be told: a tray that
/// runs twice is better than none.
fn claim(kind: Kind) -> Result<Option<Only>, i32> {
    let start = eom::paths::data_dir()
        .and_then(|dir| eom::paths::ensure_private_dir(&dir).map(|()| dir))
        .map_err(std::io::Error::other)
        .and_then(|dir| single::start(&dir, kind));
    match start {
        Ok(Start::Only(only)) => Ok(Some(only)),
        Ok(Start::Already { told: true }) => {
            println!("eom-tray is already running. Its panel is open now.");
            Err(0)
        }
        Ok(Start::Already { told: false }) => {
            println!("eom-tray is already running.");
            Err(0)
        }
        Err(e) if e.kind() == std::io::ErrorKind::TimedOut => {
            eprintln!(
                "Another eom-tray is running and didn't close. Quit it from its menu, then start this one again."
            );
            Err(1)
        }
        Err(e) => {
            eprintln!("eom-tray can't tell whether another one is running ({e:#}).");
            Ok(None)
        }
    }
}

/// Closes the one that runs, for `--close`, and gives the code to exit with.
fn close() -> i32 {
    let closed = eom::paths::data_dir()
        .map_err(std::io::Error::other)
        .and_then(|dir| single::close(&dir));
    match closed {
        Ok(kind) => {
            println!("{}", kind.map_or("none", Kind::name));
            0
        }
        Err(e) => {
            eprintln!("{e}");
            1
        }
    }
}

/// Where the tray's icon is, on the systems that say (not Linux).
fn icon_place(tray: &TrayIcon) -> Option<Anchor> {
    let r = tray.rect()?;
    let icon = Rect {
        x: r.position.x.round() as i32,
        y: r.position.y.round() as i32,
        width: r.size.width,
        height: r.size.height,
    };
    Some(Anchor {
        icon: Some(icon),
        point: (
            icon.x + icon.width as i32 / 2,
            icon.y + icon.height as i32 / 2,
        ),
    })
}

/// Sets what GTK and WebKit read from the environment as they start, and
/// gives the names of the variables it set. One the person set wins.
///
/// - `GDK_BACKEND`: on a Wayland desktop, runs under XWayland where it can.
///   Wayland lets no window place itself, and the panel has to open under its
///   icon.
/// - `WEBKIT_DISABLE_DMABUF_RENDERER`: on some graphics drivers WebKit can't
///   get the buffers it shares with the window ("Failed to create GBM
///   buffer"). It then draws nothing, and the panel, whose window is
///   transparent, opens unseen and takes the focus. Without them it copies
///   what it drew, which is quick enough for a panel this small.
fn set_environment() -> Vec<&'static str> {
    #[allow(unused_mut)]
    let mut own = Vec::new();
    #[cfg(target_os = "linux")]
    {
        let is_set = |name: &str| std::env::var_os(name).is_some();
        let mut set = |name: &'static str, value: &str| {
            if !is_set(name) {
                // SAFETY: nothing else runs yet; GTK and WebKit read them
                // when the loop and the web view start.
                unsafe { std::env::set_var(name, value) };
                own.push(name);
            }
        };
        if is_set("WAYLAND_DISPLAY") && is_set("DISPLAY") {
            set("GDK_BACKEND", "x11");
        }
        set("WEBKIT_DISABLE_DMABUF_RENDERER", "1");
    }
    own
}

/// Opens a PR's page in the person's default browser. `url` comes from
/// [`panel::pr_to_open`], so it's always a PR's https address, and it goes
/// to the opener as one argument, never through a shell. `own_env`
/// names the variables that are the tray's own doing (see
/// [`set_environment`]), which the browser shouldn't inherit.
#[cfg(not(windows))]
fn open_in_browser(url: &str, own_env: &[&str]) {
    let opener = if cfg!(target_os = "macos") {
        "/usr/bin/open"
    } else {
        "xdg-open"
    };
    let mut cmd = std::process::Command::new(opener);
    cmd.arg(url).stdin(std::process::Stdio::null());
    for name in own_env {
        cmd.env_remove(name);
    }
    match cmd.spawn() {
        // xdg-open can last as long as the browser it starts.
        Ok(mut child) => {
            std::thread::spawn(move || child.wait());
        }
        Err(e) => eprintln!("eom-tray can't open {url} ({opener}: {e})."),
    }
}

#[cfg(windows)]
fn open_in_browser(url: &str, _own_env: &[&str]) {
    win::open(url);
}

fn build_window(
    event_loop: &tao::event_loop::EventLoop<UserEvent>,
    theme: Theme,
    windowed: bool,
) -> Window {
    let margin = if windowed { 0 } else { 2 * MARGIN };
    #[allow(unused_mut)]
    let mut builder = WindowBuilder::new()
        .with_title("EO Mini")
        .with_inner_size(LogicalSize::new(theme.width() + margin, 300 + margin))
        .with_resizable(false)
        .with_visible(windowed)
        .with_decorations(windowed)
        .with_transparent(!windowed)
        .with_always_on_top(!windowed);
    #[cfg(windows)]
    if !windowed {
        use tao::platform::windows::WindowBuilderExtWindows;
        builder = builder
            .with_skip_taskbar(true)
            .with_undecorated_shadow(false);
    }
    #[cfg(target_os = "linux")]
    if !windowed {
        use tao::platform::unix::WindowBuilderExtUnix;
        builder = builder.with_skip_taskbar(true);
    }
    builder
        .build(event_loop)
        .expect("eom-tray can't open its window")
}

/// Makes the web view in `window`, each try from a new `builder`.
fn build_webview(window: &Window, builder: impl Fn() -> WebViewBuilder<'static>) -> WebView {
    // The web view's own processes outlive the tray that started them for a
    // moment, and until they're gone a new one can't have their folder. A
    // tray that an update or the other kind starts again comes in just then.
    #[cfg(windows)]
    let webview = single::once_free(single::FREED, win::folder_in_use, || {
        builder().build(window).inspect_err(|e| {
            probe(&format!("no web view: {e}"));
            // The next try makes its own.
            win::remove_children(window);
        })
    });
    #[cfg(target_os = "macos")]
    let webview = builder().build(window);
    #[cfg(target_os = "linux")]
    let webview = {
        use tao::platform::unix::WindowExtUnix;
        use wry::WebViewBuilderExtUnix;
        builder().build_gtk(window.default_vbox().expect("tao's GTK box"))
    };
    webview.expect("eom-tray can't start its web view")
}

/// Reads the stores, then brings the icon and, if it's open, the panel up
/// to date.
fn refresh(state: &mut State, webview: &WebView, tray: Option<&TrayIcon>) {
    let now = eom::ids::now_ms();
    state.overview = overview(now).unwrap_or_else(|e| Overview {
        problems: vec![format!("Can't read EO Mini's registry: {e:#}.")],
        checked_at_ms: now,
        ..Overview::default()
    });
    state.read_at = Some(Instant::now());
    if let Some(tray) = tray {
        update_tray(state, tray);
    }
    render(state, webview);
}

fn render(state: &State, webview: &WebView) {
    let script = panel::render_script(&state.overview, state.theme, eom::ids::now_ms());
    let _ = webview.evaluate_script(&script);
}

fn update_tray(state: &mut State, tray: &TrayIcon) {
    let active = state.overview.active();
    let needs = state.overview.needing_you();
    let colour = foreground();
    if state.shown == Some((active, needs, colour)) {
        return;
    }
    state.shown = Some((active, needs, colour));
    let _ = tray.set_tooltip(Some(icon::tooltip(active, needs)));
    #[cfg(target_os = "macos")]
    {
        let _ = tray.set_icon_templated(Some(to_icon(icon::draw(
            Layout::Template,
            active,
            needs > 0,
        ))));
        mac::set_title(tray, active, needs > 0);
    }
    #[cfg(not(target_os = "macos"))]
    {
        let _ = tray.set_icon(Some(to_icon(icon::draw(layout(), active, needs > 0))));
    }
}

fn layout() -> Layout {
    if cfg!(target_os = "macos") {
        Layout::Template
    } else if cfg!(windows) {
        Layout::Square {
            foreground: foreground(),
        }
    } else {
        Layout::Row {
            foreground: foreground(),
        }
    }
}

/// The bar's text colour, for the count beside the icon and to pick the
/// robot's purple: dark on Windows' light taskbar, white on its dark one and
/// on GNOME's top bar. macOS draws its template in the menu bar's own colour.
fn foreground() -> [u8; 4] {
    #[cfg(windows)]
    if win::light_taskbar() {
        return [0x1a, 0x1a, 0x1a, 0xff];
    }
    [0xff, 0xff, 0xff, 0xff]
}

fn to_icon(img: icon::Image) -> tray_icon::Icon {
    tray_icon::Icon::from_rgba(img.rgba, img.width, img.height).expect("a well-formed icon")
}

fn show(
    state: &mut State,
    window: &Window,
    webview: &WebView,
    tray: Option<&TrayIcon>,
    proxy: &EventLoopProxy<UserEvent>,
) {
    if state
        .read_at
        .is_none_or(|t| t.elapsed() > Duration::from_secs(5))
    {
        refresh(state, webview, tray);
    } else {
        render(state, webview);
    }
    resize(state, window);
    position(state, window);
    #[cfg(target_os = "linux")]
    if !state.windowed {
        asked_for_now(window);
    }
    window.set_visible(true);
    window.set_focus();
    state.visibility.opened(Instant::now());
    if Leaving::native().settles() {
        let p = proxy.clone();
        std::thread::spawn(move || {
            // Just after, so that it's up whatever the clocks round to.
            std::thread::sleep(SETTLE + Duration::from_millis(10));
            let _ = p.send_event(UserEvent::Settled);
        });
    }
}

/// Tells an X11 window manager that the person asked for the panel just now.
/// The press went to the desktop's bar and not to a window of ours, so
/// without this it may take the panel for one that pushes itself forward and
/// keep the focus from it.
#[cfg(target_os = "linux")]
fn asked_for_now(window: &Window) {
    use gtk::prelude::{Cast, WidgetExt};
    use tao::platform::unix::WindowExtUnix;
    let window = window.gtk_window();
    window.realize();
    if let Some(w) = window.window()
        && let Ok(w) = w.downcast::<gdkx11::X11Window>()
    {
        w.set_user_time(gdkx11::x11_get_server_time(&w));
    }
}

/// The panel lost the focus or stopped being active: closes it if that
/// means the person went elsewhere.
fn lost(state: &mut State, window: &Window, what: Lost) {
    if state.visibility.lost(what, Instant::now()) {
        hide(state, window);
    }
}

fn hide(state: &mut State, window: &Window) {
    window.set_visible(false);
    state.visibility.closed();
}

fn resize(state: &State, window: &Window) {
    let margin = if state.windowed { 0 } else { 2 * MARGIN };
    let (width, height) = (state.theme.width() + margin, state.height + margin);
    #[cfg(target_os = "linux")]
    {
        // GTK never makes a window that can't be resized smaller than its
        // default size, which is the one it was made with.
        use gtk::prelude::GtkWindowExt;
        use tao::platform::unix::WindowExtUnix;
        window
            .gtk_window()
            .set_default_size(width as i32, height as i32);
    }
    window.set_inner_size(LogicalSize::new(width, height));
}

/// Puts the panel by its icon, on the screen the click was on.
fn position(state: &State, window: &Window) {
    let point = state.anchor.point;
    let monitor = window
        .available_monitors()
        .find(|m| {
            let (p, s) = (m.position(), m.size());
            point.0 >= p.x
                && point.0 < p.x + s.width as i32
                && point.1 >= p.y
                && point.1 < p.y + s.height as i32
        })
        .or_else(|| window.primary_monitor())
        .or_else(|| window.current_monitor());
    let Some(monitor) = monitor else {
        return;
    };
    let scale = monitor.scale_factor();
    let screen = Rect {
        x: monitor.position().x,
        y: monitor.position().y,
        width: monitor.size().width,
        height: monitor.size().height,
    };
    let margin = (MARGIN as f64 * scale).round() as i32;
    let size = (
        (state.theme.width() as f64 * scale).round() as u32,
        (state.height as f64 * scale).round() as u32,
    );
    let (x, y) = place::place(state.anchor, size, screen, scale);
    // The window is the panel and the margin that holds its shadow.
    window.set_outer_position(PhysicalPosition::new(x - margin, y - margin));
}

#[cfg(windows)]
mod win {
    use tao::platform::windows::WindowExtWindows;
    use windows_sys::Win32::Foundation::{ERROR_BUSY, HWND, LPARAM, LRESULT, WPARAM};
    use windows_sys::Win32::System::Registry::{HKEY_CURRENT_USER, RRF_RT_REG_DWORD, RegGetValueW};
    use windows_sys::Win32::UI::Shell::{
        DefSubclassProc, RemoveWindowSubclass, SetWindowSubclass, ShellExecuteW,
    };
    use windows_sys::Win32::UI::WindowsAndMessaging::{
        DestroyWindow, GW_CHILD, GetWindow, SW_SHOWNORMAL, WA_INACTIVE, WM_ACTIVATE, WM_NCDESTROY,
    };

    fn wide(s: &str) -> Vec<u16> {
        s.encode_utf16().chain([0]).collect()
    }

    /// Which of the window's subclasses is ours; wry has its own.
    const SUBCLASS: usize = 1;

    type Told = Box<dyn Fn()>;

    /// Calls `told` each time `window` stops being the active window. tao
    /// only reports the keyboard focus, which the web view inside the window
    /// takes for itself (see [`eom_tray::visibility::Leaving`]). Call it on
    /// the window's own thread.
    pub fn on_inactive(window: &tao::window::Window, told: impl Fn() + 'static) {
        let told: *mut Told = Box::into_raw(Box::new(Box::new(told)));
        // SAFETY: the window is alive and this is its thread. `told` lives
        // until `subclass` takes it back with the window's last message.
        let set = unsafe {
            SetWindowSubclass(
                window.hwnd() as HWND,
                Some(subclass),
                SUBCLASS,
                told as usize,
            )
        };
        assert!(set != 0, "eom-tray can't watch its window");
    }

    unsafe extern "system" fn subclass(
        hwnd: HWND,
        msg: u32,
        wparam: WPARAM,
        lparam: LPARAM,
        _id: usize,
        told: usize,
    ) -> LRESULT {
        let told = told as *mut Told;
        // SAFETY: Windows calls this on the window's thread, with the `told`
        // that `on_inactive` gave, which only WM_NCDESTROY, the window's
        // last message, takes back.
        unsafe {
            match msg {
                // The low word says how; the high word, whether it's minimised.
                WM_ACTIVATE if (wparam & 0xffff) as u32 == WA_INACTIVE => (*told)(),
                WM_NCDESTROY => {
                    RemoveWindowSubclass(hwnd, Some(subclass), SUBCLASS);
                    drop(Box::from_raw(told));
                }
                _ => {}
            }
            DefSubclassProc(hwnd, msg, wparam, lparam)
        }
    }

    /// Whether the web view couldn't start because another one's processes
    /// still have its folder (`eom-tray.exe.WebView2`, beside the program).
    pub fn folder_in_use(e: &wry::Error) -> bool {
        // HRESULT_FROM_WIN32, which windows-sys doesn't have.
        const BUSY: u32 = 0x8007_0000 | ERROR_BUSY;
        matches!(
            e,
            wry::Error::WebView2Error(webview2_com::Error::WindowsError(e))
                if e.code().0 as u32 == BUSY
        )
    }

    /// Removes what's in `window`: wry leaves the empty window it made for a
    /// web view that then didn't start. Call it on the window's own thread.
    pub fn remove_children(window: &tao::window::Window) {
        // SAFETY: the window is alive and this is its thread, and its
        // children's.
        unsafe {
            loop {
                let child = GetWindow(window.hwnd() as HWND, GW_CHILD);
                if child.is_null() || DestroyWindow(child) == 0 {
                    break;
                }
            }
        }
    }

    /// Opens an https address with the default browser.
    pub fn open(url: &str) {
        let (verb, url) = (wide("open"), wide(url));
        // SAFETY: the strings end in a nul and outlive the call.
        unsafe {
            ShellExecuteW(
                std::ptr::null_mut(),
                verb.as_ptr(),
                url.as_ptr(),
                std::ptr::null(),
                std::ptr::null(),
                SW_SHOWNORMAL,
            );
        }
    }

    /// Whether Windows draws the taskbar light (Settings, Personalisation,
    /// Colours, "Choose your default Windows mode").
    pub fn light_taskbar() -> bool {
        let key = wide("Software\\Microsoft\\Windows\\CurrentVersion\\Themes\\Personalize");
        let name = wide("SystemUsesLightTheme");
        let mut data: u32 = 0;
        let mut size = std::mem::size_of::<u32>() as u32;
        // SAFETY: the strings end in a nul and `data` holds a DWORD.
        let r = unsafe {
            RegGetValueW(
                HKEY_CURRENT_USER,
                key.as_ptr(),
                name.as_ptr(),
                RRF_RT_REG_DWORD,
                std::ptr::null_mut(),
                (&mut data as *mut u32).cast(),
                &mut size,
            )
        };
        r == 0 && data == 1
    }
}

#[cfg(target_os = "macos")]
mod mac {
    use objc2::runtime::AnyObject;
    use objc2_app_kit::{NSColor, NSFont, NSFontAttributeName, NSForegroundColorAttributeName};
    use objc2_foundation::{NSAttributedString, NSDictionary, NSMutableAttributedString, NSString};
    use tray_icon::TrayIcon;

    /// The title beside the menu bar icon, as in the mock: the count in the
    /// menu bar's own text colour, then the accent dot.
    pub fn set_title(tray: &TrayIcon, active: usize, needs_you: bool) {
        let (count, dot) = eom_tray::icon::mac_title(active, needs_you);
        if count.is_empty() && dot.is_none() {
            tray.set_attributed_title(None);
            tray.set_title(None::<&str>);
            return;
        }
        let font = NSFont::menuBarFontOfSize(0.0);
        let part = |text: &str, colour: &NSColor| {
            let font: &AnyObject = &font;
            let colour: &AnyObject = colour;
            // SAFETY: the keys are AppKit's, with a font and a colour.
            unsafe {
                let attrs = NSDictionary::from_slices(
                    &[NSFontAttributeName, NSForegroundColorAttributeName],
                    &[font, colour],
                );
                NSAttributedString::new_with_attributes(&NSString::from_str(text), &attrs)
            }
        };
        let title = NSMutableAttributedString::from_nsstring(&NSString::from_str(""));
        if !count.is_empty() {
            title.appendAttributedString(&part(&count, &NSColor::labelColor()));
        }
        if let Some(dot) = dot {
            let [r, g, b, _] = eom_tray::icon::ACCENT;
            let accent = NSColor::colorWithSRGBRed_green_blue_alpha(
                r as f64 / 255.0,
                g as f64 / 255.0,
                b as f64 / 255.0,
                1.0,
            );
            let text = if count.is_empty() {
                dot
            } else {
                format!(" {dot}")
            };
            title.appendAttributedString(&part(&text, &accent));
        }
        tray.set_attributed_title(Some(&title));
    }
}
