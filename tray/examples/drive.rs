#[cfg(not(windows))]
fn main() {}
#[cfg(windows)]
fn main() {
    use std::io::Write;
    use std::time::{Duration, Instant};
    use windows_sys::Win32::Foundation::*;
    use windows_sys::Win32::UI::Input::KeyboardAndMouse::*;
    use windows_sys::Win32::UI::Shell::*;
    use windows_sys::Win32::UI::WindowsAndMessaging::*;
    fn wide(s: &str) -> Vec<u16> { s.encode_utf16().chain([0]).collect() }
    fn log(msg: &str) {
        let ms = std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).unwrap().as_millis() % 10_000_000;
        let p = std::env::var("EOM_TRAY_LOG").unwrap();
        let mut f = std::fs::OpenOptions::new().append(true).create(true).open(p).unwrap();
        let _ = f.write_all(format!("{ms} drive {msg}\n").as_bytes());
    }
    fn find(class: Option<&str>, title: Option<&str>) -> HWND {
        let c = class.map(wide); let t = title.map(wide);
        unsafe { FindWindowW(c.as_ref().map_or(std::ptr::null(), |v| v.as_ptr()), t.as_ref().map_or(std::ptr::null(), |v| v.as_ptr())) }
    }
    fn click(x: i32, y: i32) {
        unsafe {
            log(&format!("mouse click at {x},{y} set={}", SetCursorPos(x, y)));
            std::thread::sleep(Duration::from_millis(80));
            for f in [MOUSEEVENTF_LEFTDOWN, MOUSEEVENTF_LEFTUP] {
                let mut i: INPUT = std::mem::zeroed();
                i.r#type = INPUT_MOUSE;
                i.Anonymous.mi.dwFlags = f;
                let n = SendInput(1, &i, std::mem::size_of::<INPUT>() as i32);
                if n != 1 { log("SendInput refused"); }
                std::thread::sleep(Duration::from_millis(60));
            }
        }
    }
    fn watch(panel: HWND, ms: u64, what: &str) {
        let t = Instant::now();
        let mut last = None;
        while t.elapsed() < Duration::from_millis(ms) {
            let v = unsafe { IsWindowVisible(panel) != 0 };
            if last != Some(v) { log(&format!("[{what}] panel visible={v} at +{}ms", t.elapsed().as_millis())); last = Some(v); }
            std::thread::sleep(Duration::from_millis(5));
        }
        let fg = unsafe { GetForegroundWindow() };
        let mut b = [0u16; 64];
        let n = unsafe { GetClassNameW(fg, b.as_mut_ptr(), 64) };
        log(&format!("[{what}] END visible={last:?} fg={}", String::from_utf16_lossy(&b[..n as usize])));
    }
    fn shot(name: &str) {
        let d = std::env::var("EOM_SHOTS").unwrap();
        let ps = format!("Add-Type -AssemblyName System.Windows.Forms,System.Drawing; $b=[System.Windows.Forms.Screen]::PrimaryScreen.Bounds; $i=New-Object System.Drawing.Bitmap $b.Width,$b.Height; [System.Drawing.Graphics]::FromImage($i).CopyFromScreen(0,0,0,0,$i.Size); $i.Save('{d}\\{name}.png')");
        let _ = std::process::Command::new("powershell").args(["-NoProfile", "-Command", &ps]).status();
    }
    let sleep = |ms| std::thread::sleep(Duration::from_millis(ms));
    let exe = std::env::args().nth(1).unwrap();
    let mut tray = std::process::Command::new(exe).spawn().unwrap();
    sleep(6000);
    let icon_w = find(Some("tray_icon_app"), None);
    let panel = find(None, Some("EO Mini"));
    log(&format!("icon window {:x} panel {:x} taskbar {:x}", icon_w as usize, panel as usize, find(Some("Shell_TrayWnd"), None) as usize));
    shot("start");
    let icon = || {
        let mut found = None;
        for id in 0..5u32 {
            let mut n: NOTIFYICONIDENTIFIER = unsafe { std::mem::zeroed() };
            n.cbSize = std::mem::size_of::<NOTIFYICONIDENTIFIER>() as u32;
            n.hWnd = icon_w; n.uID = id;
            let mut r: RECT = unsafe { std::mem::zeroed() };
            if unsafe { Shell_NotifyIconGetRect(&n, &mut r) } == 0 { found = Some((id, r)); }
        }
        found
    };
    let i = icon();
    log(&format!("icon rect {:?}", i.map(|(id, r)| (id, r.left, r.top, r.right, r.bottom))));
    let real = std::env::args().nth(2).as_deref() == Some("real");
    let press = |what: &str| {
        log(&format!("== press icon: {what}"));
        let Some((id, r)) = icon() else { log("no icon"); return; };
        if real { click((r.left + r.right) / 2, (r.top + r.bottom) / 2); }
        else {
            // the taskbar takes the foreground on a real press
            click(500, (r.top + r.bottom) / 2);
            sleep(30);
            unsafe {
                let mut pid = 0; GetWindowThreadProcessId(icon_w, &mut pid);
                log(&format!("allow {}", AllowSetForegroundWindow(pid)));
                PostMessageW(icon_w, 6002, id as usize, WM_LBUTTONDOWN as isize);
                PostMessageW(icon_w, 6002, id as usize, WM_LBUTTONUP as isize);
            }
        }
    };
    for n in 1..=2 {
        press(&format!("before {n}")); watch(panel, 1500, "opened");
        if n == 1 { shot("open1"); }
        log("== click elsewhere"); click(200, 200); watch(panel, 1000, "elsewhere");
    }
    press("to press an item"); watch(panel, 1500, "opened");
    let mut r: RECT = unsafe { std::mem::zeroed() };
    unsafe { GetWindowRect(panel, &mut r) };
    log(&format!("panel rect {},{},{},{}", r.left, r.top, r.right, r.bottom));
    let mut f = 0.35;
    while f < 0.8 && unsafe { IsWindowVisible(panel) != 0 } {
        click((r.left + r.right) / 2, r.top + ((r.bottom - r.top) as f64 * f) as i32);
        sleep(500); f += 0.07;
    }
    watch(panel, 5000, "after item"); shot("browser");
    for n in 1..=4 {
        press(&format!("after {n}")); watch(panel, 2000, "opened");
        if n == 1 { shot("after1"); }
        if n == 2 { log("== press icon again (should close)"); press("again"); watch(panel, 1000, "again"); }
        if n > 2 { log("== click elsewhere"); click(200, 200); watch(panel, 1000, "elsewhere"); }
    }
    let _ = tray.kill();
}
