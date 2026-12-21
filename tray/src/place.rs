//! Where the panel opens: under the icon when the icon is at the top of the
//! screen (macOS's menu bar, GNOME's top bar), above it when it's at the
//! bottom (Windows' taskbar), and in the top right corner when the tray
//! doesn't say where its icon is. All in physical pixels.

/// A rectangle in physical pixels.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Rect {
    pub x: i32,
    pub y: i32,
    pub width: u32,
    pub height: u32,
}

impl Rect {
    fn right(&self) -> i32 {
        self.x + self.width as i32
    }
    fn bottom(&self) -> i32 {
        self.y + self.height as i32
    }
}

/// What the tray said about the click.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct Anchor {
    /// The icon's rectangle, where the tray gives one.
    pub icon: Option<Rect>,
    /// Where the click was; (0, 0) when the tray doesn't say.
    pub point: (i32, i32),
}

/// The gap between the bar and the panel, and between the panel and the
/// screen's edges, in logical pixels.
const GAP: f64 = 6.0;
/// GNOME's top bar, for the corner the panel opens in when there's no
/// click to go by.
const TOP_BAR: f64 = 32.0;

/// The panel's top left corner, for a panel of `size` on `screen`.
pub fn place(anchor: Anchor, size: (u32, u32), screen: Rect, scale: f64) -> (i32, i32) {
    let gap = (GAP * scale).round() as i32;
    let (w, h) = (size.0 as i32, size.1 as i32);
    let clamp_x = |x: i32| {
        x.clamp(
            screen.x + gap,
            (screen.right() - w - gap).max(screen.x + gap),
        )
    };
    let clamp_y = |y: i32| y.clamp(screen.y, (screen.bottom() - h).max(screen.y));
    let icon = anchor.icon.filter(|r| r.width > 0 && r.height > 0);
    if icon.is_none() && anchor.point == (0, 0) {
        let top = screen.y + (TOP_BAR * scale).round() as i32 + gap;
        return (clamp_x(screen.right() - w - gap), clamp_y(top));
    }
    let (cx, top, bottom) = match icon {
        Some(r) => (r.x + r.width as i32 / 2, r.y, r.bottom()),
        None => (anchor.point.0, anchor.point.1, anchor.point.1),
    };
    let x = clamp_x(cx - w / 2);
    let at_top = (top + bottom) / 2 < screen.y + screen.height as i32 / 2;
    let y = if at_top {
        // The tray gave only the click: the bar is between it and the
        // screen's top, so the panel opens under the bar.
        let below = if icon.is_some() {
            bottom
        } else {
            bottom.max(screen.y + (TOP_BAR * scale).round() as i32)
        };
        below + gap
    } else {
        top - h - gap
    };
    (x, clamp_y(y))
}

#[cfg(test)]
mod tests {
    use super::*;

    const SCREEN: Rect = Rect {
        x: 0,
        y: 0,
        width: 1920,
        height: 1080,
    };

    #[test]
    fn under_a_menu_bar_icon_centred_on_it() {
        let icon = Rect {
            x: 1500,
            y: 0,
            width: 40,
            height: 24,
        };
        let a = Anchor {
            icon: Some(icon),
            point: (1510, 10),
        };
        assert_eq!(place(a, (364, 400), SCREEN, 1.0), (1520 - 182, 30));
    }

    #[test]
    fn above_a_taskbar_icon_and_kept_on_screen() {
        let icon = Rect {
            x: 1880,
            y: 1040,
            width: 32,
            height: 40,
        };
        let a = Anchor {
            icon: Some(icon),
            point: (1890, 1050),
        };
        // Pushed in from the right edge.
        assert_eq!(
            place(a, (384, 500), SCREEN, 1.0),
            (1920 - 384 - 6, 1040 - 500 - 6)
        );
    }

    #[test]
    fn only_a_click_point_at_the_top_opens_under_the_bar() {
        let a = Anchor {
            icon: None,
            point: (1700, 12),
        };
        assert_eq!(place(a, (384, 300), SCREEN, 1.0), (1700 - 192, 32 + 6));
    }

    #[test]
    fn no_click_opens_in_the_top_right_corner() {
        let a = Anchor {
            icon: None,
            point: (0, 0),
        };
        assert_eq!(
            place(a, (384, 300), SCREEN, 2.0),
            (1920 - 384 - 12, 64 + 12)
        );
    }

    #[test]
    fn a_second_screen_to_the_left() {
        let screen = Rect {
            x: -1280,
            y: 0,
            width: 1280,
            height: 800,
        };
        let a = Anchor {
            icon: Some(Rect {
                x: -1290,
                y: 0,
                width: 20,
                height: 22,
            }),
            point: (-1285, 5),
        };
        assert_eq!(place(a, (364, 300), screen, 1.0), (-1280 + 6, 28));
    }
}
