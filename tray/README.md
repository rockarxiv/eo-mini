# eom-tray

EO Mini's read-only tray (phase 7). An icon in the menu bar, the system tray or the top bar, the robot head logo, shows how many items are open, with an orange dot when one needs you. Click it and a small panel lists them: **Needs you** (each item's key, title and what it waits on) and **Running** (key, title, the step it's on, such as `implement · try 2 of 3` or `watching PR #93`, and a bar with a segment per step of its pipeline's main line). The footer says when it last looked. The panel stays open until you click elsewhere, click the icon again or open an item. Click an item that has a pull request (a merge request on GitLab) to open it in your browser.

Only one runs at a time for each person signed in. Starting it again opens the panel of the one that runs, and `eom-tray --window` closes the tray and shows the panel in an ordinary window in its place (starting `eom-tray` again does the reverse). `eom-tray --close` closes the one that runs and says which it was. A tray that crashed or was stopped never blocks the next one.

It only reads. It reads the same registry and stores as `eom status`, every minute and whenever the panel opens, and changes nothing there (it keeps a few small `tray.*` files of its own in EO Mini's data folder, so that only one runs): you answer in your agent session, as before. The one thing to press is an item with a pull request. What opens is the `https` address EO Mini recorded when it opened that pull request, looked up in its store; the panel's page only says which item you pressed, so nothing in an item's text can open anything. An item with no pull request yet does nothing. It needs no daemon.

## Build and run

It's a crate of its own, so the `eom` binary carries none of its window libraries:

```sh
cargo build --release --locked -p eom-tray
target/release/eom-tray            # eom-tray.exe on Windows
```

The release archives carry it beside `eom`, and CI keeps its builds as artifacts (`eom-tray-<os>`). The release's Linux build is made on Ubuntu 24.04, so it needs glibc 2.39 or later; on an older system, build it there.

[`INSTALL.md`](../INSTALL.md#3c-install-the-tray-app) installs it next to `eom` and starts it when you log in: an XDG autostart entry (`~/.config/autostart/eom-tray.desktop`) on Linux, a launchd user agent (`com.eo-mini.tray`) on macOS, and a value named `EO Mini tray` under the `Run` key of your own registry on Windows. An agent that installs EO Mini does this too. From then on `eom self-update` has the running tray close, replaces it and starts it again (`src/tray.rs` in the main crate).

## Per platform

- **macOS**: the robot in the menu bar, drawn in the menu bar's own colour with its eyes and mouth cut out, with the count and the dot beside it. No Dock icon. Right click for Quit.
- **Windows**: the robot in the notification area, in the logo's purple on a light taskbar and a lighter purple on a dark one, with the dot in its corner (the robot's eyes turn white while the dot shows, so the dot stands out); the count is in its tooltip. The panel opens above the taskbar. Right click for Quit. It uses WebView2, which Windows 10 and 11 have.
- **Linux**: the icon goes to the desktop's StatusNotifierItem host over D-Bus, with the count and the dot drawn beside the robot. KDE Plasma, Xfce, Cinnamon, Budgie and most other desktops show it. **GNOME shows no tray icons on its own**: it needs the "AppIndicator and KStatusNotifierItem Support" extension, which Ubuntu, Fedora's Workstation spins and many others ship turned on, and which you can add from extensions.gnome.org elsewhere. Without it, run `eom-tray --window` to see the same panel in an ordinary window. A left click opens the panel under the top bar; a right click shows the menu (Show EO Mini, Quit). It needs GTK 3 and WebKitGTK 4.1 (`webkit2gtk-4.1` on Arch, `libwebkit2gtk-4.1-0` on Debian and Ubuntu); building needs their `-dev` packages. On Wayland it runs through XWayland, since Wayland lets no window place itself under an icon; set `GDK_BACKEND` yourself to change that. It turns off WebKit's DMABUF renderer, which on some graphics drivers draws nothing, so that the panel opened unseen; set `WEBKIT_DISABLE_DMABUF_RENDERER` yourself (`0` turns the renderer on) to change that. If KWin's focus stealing prevention is set to High or Extreme, the panel opens without the focus and can't tell when you click elsewhere: click the icon again to close it.

## Layout

- `src/panel.rs`: the panel's page with the three looks from the mocks (macOS light, Windows light, GNOME dark), the HTML drawn from an overview, and which PR a pressed item opens. Item text is escaped; the page allows no network and no scripts but its own.
- `src/icon.rs`: the icon's pixels, the robot head drawn in code (no image files), and the tooltip.
- `src/place.rs`: where the panel opens: under an icon at the top of the screen, above one at the bottom, in the top right corner when the tray doesn't say.
- `src/visibility.rs`: what opens and closes the panel. On Windows it closes when its window stops being the active one, not when it loses the keyboard focus: the web view inside it takes that for itself. On Linux it waits until the desktop has settled after an opening, since a window manager can pass the focus on and some desktops report one click as two.
- `src/single.rs`: only one tray runs: a lock in the data folder, how a second start tells the first, and how an update closes it (`--close`). It also waits for what the last one still holds: on Windows the web view's own processes outlive the tray by a moment and keep their folder, `eom-tray.exe.WebView2` beside the program, which the next tray's web view needs.
- `src/main.rs` (the `gui` feature): the window (`tao`), the web view (`wry`), the tray icon (`tray-icon`), and opening the browser (`xdg-open`, macOS's `open` or Windows' own call).
- The data comes from `eom::overview` in the main crate.

`cargo test -p eom-tray --no-default-features` tests the panel, the icon, the placement and what opens and closes the panel, and that only one runs, on any machine without the window libraries. `tests/windows_panel.rs` presses the real tray's icon on a Windows desktop and checks that the panel stays open; it moves the mouse, so it's ignored unless you ask for it (`cargo test -p eom-tray --test windows_panel -- --ignored`), as CI does. `tests/windows_restart.rs`, run the same way, starts the tray while that folder is still in use. `tests/linux_panel.rs` does the same on an X11 desktop of its own (Xvfb with xfwm4); its first lines have the command.
