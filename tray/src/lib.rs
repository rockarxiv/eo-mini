//! EO Mini's tray (phase 7): an icon in the menu bar, the system tray or
//! the top bar that shows how many items are open and whether one needs the
//! person, and a panel listing them. It only reads: it reads the same
//! registry and stores as `eom status`, through `eom::overview`, and changes
//! nothing. Pressing an item that has a PR opens the PR in the browser; the
//! person answers in their agent session.
//!
//! This library is the part every machine can test: the panel's HTML, the
//! icon's pixels, where the panel opens, what closes it, and that only one
//! tray runs. `src/main.rs`, built with the `gui` feature, puts them on
//! screen.

pub mod icon;
pub mod panel;
pub mod place;
pub mod single;
pub mod visibility;
