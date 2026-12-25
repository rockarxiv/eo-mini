//! `eom-tray`: the tray icon and its panel (phase 7). It reads EO Mini's
//! registry and stores every minute and whenever the panel opens, and
//! changes nothing. Pressing an item with a PR opens the PR in the browser.

#![cfg_attr(windows, windows_subsystem = "windows")]

use std::time::{Duration, Instant};

use eom::overview::{Overview, overview};
use eom_tray::icon::{self, Layout};
use eom_tray::panel::{self, MARGIN, Message, Theme};
use eom_tray::place::{self, Anchor, Rect};
use tao::dpi::{LogicalSize, PhysicalPosition};
use tao::event::{Event, StartCause, WindowEvent};
use tao::event_loop::{ControlFlow, EventLoopBuilder};
use tao::window::{Window, WindowBuilder};
use tray_icon::menu::{Menu, MenuEvent, MenuItem};
use tray_icon::{MouseButton, MouseButtonState, TrayIcon, TrayIconBuilder, TrayIconEvent};
use wry::{NewWindowResponse, WebView, WebViewBuilder};

/// How often the stores are read while the panel is closed.
const READ_EVERY: Duration = Duration::from_secs(60);
/// How often the panel's "Checked …" line is brought up to date.
const TICK: Duration = Duration::from_secs(15);
/// A click this soon after the panel closed itself (it lost focus to the
/// click) closes it rather than opening it again.
const CLICK_AFTER_HIDE: Duration = Duration::from_millis(400);

const USAGE: &str = "eom-tray: EO Mini's read-only tray. It shows the items in flight and the ones that need you. Click an item that has a pull request to open it in your browser; answer in your agent session.

Usage: eom-tray [--window]

  --window   Show the panel in an ordinary window instead of the tray, for a
             desktop with no tray (GNOME without the AppIndicator extension).
";

enum UserEvent {
    Tray(TrayIconEvent),
    Menu(MenuEvent),
    Page(Message),
    /// Every [`TICK`], from a thread of its own: the event loop's own timer
    /// (`ControlFlow::WaitUntil`) stops waking it on Linux's GTK loop.
    Tick,
}

struct State {
    theme: Theme,
    windowed: bool,
    overview: Overview,
    read_at: Option<Instant>,
    visible: bool,
    hidden_at: Option<Instant>,
    anchor: Anchor,
    /// The panel's height in logical pixels, as the page last reported it.
    height: u32,
    /// What the icon last showed, so it's drawn again only when it changes.
    shown: Option<(usize, usize, [u8; 4])>,
}

pub fn plog(msg: &str) {
    use std::io::Write;
    let ms = std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).unwrap().as_millis() % 10_000_000;
    if let Ok(p) = std::env::var("EOM_TRAY_LOG") {
        if let Ok(mut f) = std::fs::OpenOptions::new().append(true).create(true).open(p) {
            let _ = f.write_all(format!("{ms} tray  {msg}\n").as_bytes());
        }
    }
}

fn main() {
    let mut windowed = false;
    for arg in std::env::args().skip(1) {
        match arg.as_str() {
            "--window" => windowed = true,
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
    let made_x11 = prefer_x11();

    #[allow(unused_mut)]
    let mut event_loop = EventLoopBuilder::<UserEvent>::with_user_event().build();
    #[cfg(target_os = "macos")]
    if !windowed {
        // A menu bar app: no Dock icon and no menu of its own.
        use tao::platform::macos::{ActivationPolicy, EventLoopExtMacOS};
        event_loop.set_activation_policy(ActivationPolicy::Accessory);
    }
    let proxy = event_loop.create_proxy();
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
    let webview = {
        let p = proxy.clone();
        let builder = WebViewBuilder::new()
            .with_html(panel::page(theme, windowed))
            .with_transparent(!windowed)
            .with_new_window_req_handler(|_, _| NewWindowResponse::Deny)
            .with_ipc_handler(move |req| {
                if let Some(m) = Message::parse(req.body()) {
                    let _ = p.send_event(UserEvent::Page(m));
                }
            });
        build_webview(builder, &window)
    };

    #[cfg(windows)]
    win::spy(&window);
    let mut state = State {
        theme,
        windowed,
        overview: Overview::default(),
        read_at: None,
        visible: windowed,
        hidden_at: None,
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
        if *control_flow != ControlFlow::Exit {
            *control_flow = ControlFlow::Wait;
        }
        match &event {
            Event::WindowEvent { event: WindowEvent::Focused(f), .. } => plog(&format!("EVENT Focused({f}) visible={}", state.visible)),
            Event::UserEvent(UserEvent::Tray(TrayIconEvent::Click { button_state, .. })) => plog(&format!("EVENT click {button_state:?} visible={}", state.visible)),
            _ => {}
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
                } else if state.visible {
                    render(&state, &webview);
                }
            }
            Event::UserEvent(UserEvent::Tray(TrayIconEvent::Click {
                button: MouseButton::Left,
                button_state: MouseButtonState::Up,
                position,
                rect,
                ..
            })) => {
                if state.visible {
                    hide(&mut state, &window);
                } else if state
                    .hidden_at
                    .is_some_and(|t| t.elapsed() < CLICK_AFTER_HIDE)
                {
                    state.hidden_at = None;
                } else {
                    state.anchor = Anchor {
                        icon: Some(Rect {
                            x: rect.position.x.round() as i32,
                            y: rect.position.y.round() as i32,
                            width: rect.size.width,
                            height: rect.size.height,
                        }),
                        point: (position.x.round() as i32, position.y.round() as i32),
                    };
                    show(&mut state, &window, &webview, tray.as_ref());
                }
            }
            Event::UserEvent(UserEvent::Menu(e)) => {
                if e.id == quit_item.id() {
                    *control_flow = ControlFlow::Exit;
                } else if e.id == show_item.id() && !state.visible {
                    state.anchor = Anchor {
                        icon: None,
                        point: (0, 0),
                    };
                    show(&mut state, &window, &webview, tray.as_ref());
                }
            }
            Event::UserEvent(UserEvent::Page(Message::Open(item))) => {
                if let Some(url) = panel::pr_to_open(&state.overview, &item) {
                    plog("open item");
                    open_in_browser(url, made_x11);
                    plog("opened");
                    if !state.windowed {
                        hide(&mut state, &window);
                    }
                }
            }
            Event::UserEvent(UserEvent::Page(Message::Height(h))) => {
                state.height = h.min(panel::MAX_HEIGHT);
                resize(&state, &window);
                if state.visible && !state.windowed {
                    position(&state, &window);
                }
            }
            Event::WindowEvent { event, .. } => match event {
                WindowEvent::Focused(false) if !state.windowed && state.visible => {
                    hide(&mut state, &window);
                    state.hidden_at = Some(Instant::now());
                }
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

/// On a Wayland desktop, runs under XWayland where it can: Wayland lets no
/// window place itself, and the panel has to open under its icon. A
/// `GDK_BACKEND` the person set wins. Says whether it set one.
fn prefer_x11() -> bool {
    #[cfg(target_os = "linux")]
    if std::env::var_os("GDK_BACKEND").is_none()
        && std::env::var_os("WAYLAND_DISPLAY").is_some()
        && std::env::var_os("DISPLAY").is_some()
    {
        // SAFETY: nothing else runs yet; GTK reads it when the loop starts.
        unsafe { std::env::set_var("GDK_BACKEND", "x11") };
        return true;
    }
    false
}

/// Opens a PR's page in the person's default browser. `url` comes from
/// [`panel::pr_to_open`], so it's always a PR's https address, and it goes
/// to the opener as one argument, never through a shell. `made_x11` says
/// that `GDK_BACKEND` is the tray's own doing, which the browser shouldn't
/// inherit.
#[cfg(not(windows))]
fn open_in_browser(url: &str, made_x11: bool) {
    let opener = if cfg!(target_os = "macos") {
        "/usr/bin/open"
    } else {
        "xdg-open"
    };
    let mut cmd = std::process::Command::new(opener);
    cmd.arg(url).stdin(std::process::Stdio::null());
    if made_x11 {
        cmd.env_remove("GDK_BACKEND");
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
fn open_in_browser(url: &str, _made_x11: bool) {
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

fn build_webview(builder: WebViewBuilder, window: &Window) -> WebView {
    #[cfg(not(target_os = "linux"))]
    let webview = builder.build(window);
    #[cfg(target_os = "linux")]
    let webview = {
        use tao::platform::unix::WindowExtUnix;
        use wry::WebViewBuilderExtUnix;
        builder.build_gtk(window.default_vbox().expect("tao's GTK box"))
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
    {
        use eom::overview::{Card, ProjectView, pr_page};
        state.overview.projects = vec![ProjectView { id: "p".into(), name: "demo".into(), needs_you: vec![], running: vec![Card {
            key: "EOM-1".into(), title: "Demo".into(), step: None, label: "watching".into(), progress: None,
            pr: pr_page(Some(93), Some("https://github.com/rockarxiv/eo-mini/pull/93")) }] }];
    }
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

fn show(state: &mut State, window: &Window, webview: &WebView, tray: Option<&TrayIcon>) {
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
    plog("show: set_visible");
    window.set_visible(true);
    plog("show: set_focus");
    window.set_focus();
    plog("show: done");
    state.visible = true;
}

fn hide(state: &mut State, window: &Window) {
    plog("hide");
    window.set_visible(false);
    plog("hide: done");
    state.visible = false;
}

fn resize(state: &State, window: &Window) {
    let margin = if state.windowed { 0 } else { 2 * MARGIN };
    window.set_inner_size(LogicalSize::new(
        state.theme.width() + margin,
        state.height + margin,
    ));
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
    use windows_sys::Win32::Foundation::{HWND, LPARAM, LRESULT, WPARAM};
    use windows_sys::Win32::UI::Input::KeyboardAndMouse::GetFocus;
    use windows_sys::Win32::UI::Shell::{DefSubclassProc, SetWindowSubclass};
    use windows_sys::Win32::UI::WindowsAndMessaging::{GetClassNameW, GetForegroundWindow, GetAncestor, GA_ROOT};
    fn name(h: HWND) -> String {
        let mut b = [0u16; 64];
        let n = unsafe { GetClassNameW(h, b.as_mut_ptr(), 64) };
        format!("{}@{:x}", String::from_utf16_lossy(&b[..n.max(0) as usize]), h as usize)
    }
    unsafe extern "system" fn spy_proc(hwnd: HWND, msg: u32, w: WPARAM, l: LPARAM, _: usize, _: usize) -> LRESULT {
        let what = match msg { 6 => "WM_ACTIVATE", 7 => "WM_SETFOCUS", 8 => "WM_KILLFOCUS", 0x86 => "WM_NCACTIVATE", 0x18 => "WM_SHOWWINDOW", 0x1c => "WM_ACTIVATEAPP", _ => return unsafe { DefSubclassProc(hwnd, msg, w, l) } };
        let other = if msg == 6 { name(l as HWND) } else if msg == 7 || msg == 8 { name(w as HWND) } else { String::new() };
        unsafe {
            let fg = GetForegroundWindow();
            super::plog(&format!("  > {what} w={w:x} other={other} fg_is_panel={} fg={} focus={}", GetAncestor(fg, GA_ROOT) == hwnd, name(fg), name(GetFocus())));
            let r = DefSubclassProc(hwnd, msg, w, l);
            super::plog(&format!("  < {what}"));
            r
        }
    }
    pub fn spy(window: &tao::window::Window) {
        use tao::platform::windows::WindowExtWindows;
        unsafe { SetWindowSubclass(window.hwnd() as HWND, Some(spy_proc), 99, 0) };
    }
    use windows_sys::Win32::System::Registry::{HKEY_CURRENT_USER, RRF_RT_REG_DWORD, RegGetValueW};
    use windows_sys::Win32::UI::Shell::ShellExecuteW;
    use windows_sys::Win32::UI::WindowsAndMessaging::SW_SHOWNORMAL;

    fn wide(s: &str) -> Vec<u16> {
        s.encode_utf16().chain([0]).collect()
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
