//! Whether the panel is on screen, and what opens and closes it. It opens
//! on a press of the icon and stays open until the person presses the icon
//! again, opens an item, or goes to another window.

use std::time::{Duration, Instant};

/// A press this soon after the panel closed itself (the press took it off
/// the panel) closes it rather than opening it again.
const PRESS_AFTER_CLOSE: Duration = Duration::from_millis(400);

/// How the system says that the person left the panel for another window.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Leaving {
    /// The panel's window lost the keyboard focus (macOS, Linux).
    Focus,
    /// The panel's window stopped being the active one (Windows). Losing the
    /// keyboard focus says nothing there: the web view is a window of its
    /// own inside the panel's, so the focus leaves the panel's window for
    /// the page each time the panel opens. Whether that shows up as a loss
    /// depends on the order Windows sends its messages in, which changes
    /// once the person has pressed something in the panel.
    Activation,
}

impl Leaving {
    /// This platform's own.
    pub fn native() -> Leaving {
        if cfg!(windows) {
            Leaving::Activation
        } else {
            Leaving::Focus
        }
    }
}

/// What a press of the icon does.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Press {
    Open,
    Close,
    /// The press already closed the panel, by leaving it.
    Nothing,
}

#[derive(Debug)]
pub struct Visibility {
    leaving: Leaving,
    /// An ordinary window (`--window`) stays open whatever the person does
    /// elsewhere.
    windowed: bool,
    visible: bool,
    /// When the panel closed because the person left it.
    left_at: Option<Instant>,
}

impl Visibility {
    /// The panel at the start: closed, or open for good in a window.
    pub fn new(leaving: Leaving, windowed: bool) -> Visibility {
        Visibility {
            leaving,
            windowed,
            visible: windowed,
            left_at: None,
        }
    }

    pub fn visible(&self) -> bool {
        self.visible
    }

    /// The panel was put on screen.
    pub fn opened(&mut self) {
        self.visible = true;
    }

    /// The panel was taken off screen.
    pub fn closed(&mut self) {
        self.visible = false;
    }

    /// The person pressed the icon.
    pub fn pressed(&mut self, now: Instant) -> Press {
        if self.visible {
            return Press::Close;
        }
        match self.left_at.take() {
            Some(t) if now.duration_since(t) < PRESS_AFTER_CLOSE => Press::Nothing,
            _ => Press::Open,
        }
    }

    /// The system says the panel lost the focus, or stopped being active.
    /// Whether to close it: only on this platform's own sign that the person
    /// left it, and only when it's open.
    pub fn lost(&mut self, what: Leaving, now: Instant) -> bool {
        let left = self.visible && !self.windowed && what == self.leaving;
        if left {
            self.left_at = Some(now);
        }
        left
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// The panel, driven as `main.rs` drives it.
    struct Panel {
        v: Visibility,
        now: Instant,
    }

    impl Panel {
        fn new(leaving: Leaving) -> Panel {
            Panel {
                v: Visibility::new(leaving, false),
                now: Instant::now(),
            }
        }

        fn wait(&mut self, ms: u64) {
            self.now += Duration::from_millis(ms);
        }

        fn press_icon(&mut self) {
            match self.v.pressed(self.now) {
                Press::Open => self.v.opened(),
                Press::Close => self.v.closed(),
                Press::Nothing => {}
            }
        }

        fn lost(&mut self, what: Leaving) {
            if self.v.lost(what, self.now) {
                self.v.closed();
            }
        }

        fn open(&self) -> bool {
            self.v.visible()
        }
    }

    /// The signals a Windows desktop sent for these steps (tao 0.38, wry
    /// 0.58): from the second opening on, the focus moving into the page
    /// arrives as a loss of the panel's own.
    #[test]
    fn on_windows_the_panel_stays_open_after_an_item_was_opened() {
        let mut p = Panel::new(Leaving::Activation);
        p.press_icon();
        assert!(p.open());

        // The person presses an item: the panel closes and the browser comes
        // to the front.
        p.wait(1500);
        p.v.closed();
        p.lost(Leaving::Activation);
        p.lost(Leaving::Focus);
        assert!(!p.open());

        for _ in 0..3 {
            p.wait(5000);
            p.press_icon();
            p.wait(20);
            p.lost(Leaving::Focus);
            assert!(p.open(), "the page taking the focus closed the panel");
            p.wait(2000);
            p.lost(Leaving::Activation);
            assert!(!p.open(), "a click elsewhere closes it");
        }
    }

    #[test]
    fn opening_an_item_leaves_the_next_press_to_open_the_panel() {
        for leaving in [Leaving::Activation, Leaving::Focus] {
            let mut p = Panel::new(leaving);
            p.press_icon();
            p.v.closed();
            // Hiding it is what made the panel inactive, not the person.
            p.lost(leaving);
            p.wait(100);
            p.press_icon();
            assert!(p.open(), "{leaving:?}");
        }
    }

    #[test]
    fn elsewhere_losing_the_focus_closes_the_panel() {
        let mut p = Panel::new(Leaving::Focus);
        p.press_icon();
        p.wait(1000);
        p.lost(Leaving::Focus);
        assert!(!p.open());
    }

    #[test]
    fn a_press_of_the_icon_closes_an_open_panel() {
        for leaving in [Leaving::Activation, Leaving::Focus] {
            // Where the press leaves the panel first: the button goes down
            // on the taskbar, then comes up.
            let mut p = Panel::new(leaving);
            p.press_icon();
            p.wait(1000);
            p.lost(leaving);
            p.wait(80);
            p.press_icon();
            assert!(!p.open(), "{leaving:?}");
            p.wait(1000);
            p.press_icon();
            assert!(p.open(), "{leaving:?}");
            // Where it doesn't.
            p.wait(1000);
            p.press_icon();
            assert!(!p.open(), "{leaving:?}");
        }
    }

    #[test]
    fn a_press_long_after_leaving_opens_it_again() {
        let mut p = Panel::new(Leaving::native());
        p.press_icon();
        p.lost(Leaving::native());
        p.wait(PRESS_AFTER_CLOSE.as_millis() as u64);
        p.press_icon();
        assert!(p.open());
    }

    #[test]
    fn an_ordinary_window_stays_open() {
        let mut v = Visibility::new(Leaving::native(), true);
        assert!(v.visible());
        assert!(!v.lost(Leaving::Focus, Instant::now()));
        assert!(!v.lost(Leaving::Activation, Instant::now()));
        assert!(v.visible());
    }
}
