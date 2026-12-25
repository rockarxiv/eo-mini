//! Whether the panel is on screen, and what opens and closes it. It opens
//! on a press of the icon and stays open until the person presses the icon
//! again, opens an item, or goes to another window.

use std::time::{Duration, Instant};

/// A press this soon after the panel closed itself (the press took it off
/// the panel) closes it rather than opening it again.
const PRESS_AFTER_CLOSE: Duration = Duration::from_millis(400);

/// How long a Linux desktop may take to settle once the panel opened. The
/// window manager, not the tray, decides who gets the focus, and it can pass
/// it on and back again; some desktops report one click on the icon as two.
/// Nothing in this time means that the person left the panel.
pub const SETTLE: Duration = Duration::from_millis(400);

/// How the system says that the person left the panel for another window.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Leaving {
    /// The panel's window lost the keyboard focus (macOS).
    Focus,
    /// The panel's window lost the keyboard focus once the desktop had
    /// settled (Linux, see [`SETTLE`]).
    SettledFocus,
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
        } else if cfg!(target_os = "linux") {
            Leaving::SettledFocus
        } else {
            Leaving::Focus
        }
    }

    /// Whether the desktop needs [`SETTLE`] after the panel opened.
    pub fn settles(self) -> bool {
        self == Leaving::SettledFocus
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
    /// When the panel opened, or last asked for the focus again.
    opened_at: Option<Instant>,
    /// The panel lost the focus while the desktop was settling.
    lost_early: bool,
    /// The panel asked for the focus again since it opened.
    asked_again: bool,
}

/// The system's two ways to say that a window lost its place.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Lost {
    Focus,
    Activation,
}

impl Visibility {
    /// The panel at the start: closed, or open for good in a window.
    pub fn new(leaving: Leaving, windowed: bool) -> Visibility {
        Visibility {
            leaving,
            windowed,
            visible: windowed,
            left_at: None,
            opened_at: None,
            lost_early: false,
            asked_again: false,
        }
    }

    pub fn visible(&self) -> bool {
        self.visible
    }

    /// The panel was put on screen.
    pub fn opened(&mut self, now: Instant) {
        self.visible = true;
        self.opened_at = Some(now);
        self.lost_early = false;
        self.asked_again = false;
    }

    /// The panel was taken off screen.
    pub fn closed(&mut self) {
        self.visible = false;
    }

    /// The person pressed the icon.
    pub fn pressed(&mut self, now: Instant) -> Press {
        if self.visible {
            return if self.settling(now) {
                Press::Nothing
            } else {
                Press::Close
            };
        }
        match self.left_at.take() {
            Some(t) if now.duration_since(t) < PRESS_AFTER_CLOSE => Press::Nothing,
            _ => Press::Open,
        }
    }

    /// The system says the panel lost the focus, or stopped being active.
    /// Whether to close it: only on this platform's own sign that the person
    /// left it, and only when it's open.
    pub fn lost(&mut self, what: Lost, now: Instant) -> bool {
        let sign = match self.leaving {
            Leaving::Focus | Leaving::SettledFocus => Lost::Focus,
            Leaving::Activation => Lost::Activation,
        };
        if !self.visible || self.windowed || what != sign {
            return false;
        }
        if self.settling(now) {
            self.lost_early = true;
            return false;
        }
        self.left_at = Some(now);
        true
    }

    /// [`SETTLE`] went by since an opening. Whether the panel should ask for
    /// the focus again: it's still open, lost the focus on the way and
    /// doesn't have it. Without the focus it couldn't tell when the person
    /// leaves it. It asks once per opening, so it never fights over it.
    pub fn settled(&mut self, focused: bool, now: Instant) -> bool {
        if !self.visible || self.settling(now) {
            return false;
        }
        if !self.lost_early || self.asked_again || focused {
            return false;
        }
        self.asked_again = true;
        // The desktop may take as long again to give it.
        self.opened_at = Some(now);
        true
    }

    fn settling(&self, now: Instant) -> bool {
        self.leaving.settles()
            && self
                .opened_at
                .is_some_and(|t| now.duration_since(t) < SETTLE)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const ALL: [Leaving; 3] = [Leaving::Activation, Leaving::Focus, Leaving::SettledFocus];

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
                Press::Open => self.v.opened(self.now),
                Press::Close => self.v.closed(),
                Press::Nothing => {}
            }
        }

        fn lost(&mut self, what: Lost) {
            if self.v.lost(what, self.now) {
                self.v.closed();
            }
        }

        /// The person goes to another window, which ends both.
        fn leave(&mut self) {
            self.lost(Lost::Focus);
            self.lost(Lost::Activation);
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
        p.lost(Lost::Activation);
        p.lost(Lost::Focus);
        assert!(!p.open());

        for _ in 0..3 {
            p.wait(5000);
            p.press_icon();
            p.wait(20);
            p.lost(Lost::Focus);
            assert!(p.open(), "the page taking the focus closed the panel");
            p.wait(2000);
            p.lost(Lost::Activation);
            assert!(!p.open(), "a click elsewhere closes it");
        }
    }

    #[test]
    fn opening_an_item_leaves_the_next_press_to_open_the_panel() {
        for leaving in ALL {
            let mut p = Panel::new(leaving);
            p.press_icon();
            p.v.closed();
            // Hiding it is what made the panel inactive, not the person.
            p.leave();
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
        p.lost(Lost::Focus);
        assert!(!p.open());
    }

    #[test]
    fn a_press_of_the_icon_closes_an_open_panel() {
        for leaving in ALL {
            // Where the press leaves the panel first: the button goes down
            // on the taskbar, then comes up.
            let mut p = Panel::new(leaving);
            p.press_icon();
            p.wait(1000);
            p.leave();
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
        p.wait(1000);
        p.leave();
        p.wait(PRESS_AFTER_CLOSE.as_millis() as u64);
        p.press_icon();
        assert!(p.open());
    }

    #[test]
    fn an_ordinary_window_stays_open() {
        let mut v = Visibility::new(Leaving::native(), true);
        assert!(v.visible());
        assert!(!v.lost(Lost::Focus, Instant::now()));
        assert!(!v.lost(Lost::Activation, Instant::now()));
        assert!(v.visible());
    }

    #[test]
    fn on_linux_a_focus_passed_on_at_opening_keeps_the_panel_open() {
        let mut p = Panel::new(Leaving::SettledFocus);
        for _ in 0..3 {
            p.press_icon();
            p.wait(16);
            p.lost(Lost::Focus);
            assert!(p.open(), "the desktop settling closed the panel");
            // It asks for the focus once, and has time to get it.
            p.wait(SETTLE.as_millis() as u64);
            assert!(p.v.settled(false, p.now));
            p.wait(16);
            p.lost(Lost::Focus);
            assert!(p.open());
            p.wait(SETTLE.as_millis() as u64);
            assert!(!p.v.settled(false, p.now), "it asks only once");
            p.lost(Lost::Focus);
            assert!(!p.open(), "a click elsewhere closes it");
            p.wait(1000);
        }
    }

    #[test]
    fn on_linux_it_asks_for_the_focus_only_when_it_went_missing() {
        let settle = SETTLE.as_millis() as u64;
        let mut p = Panel::new(Leaving::SettledFocus);
        // Never lost.
        p.press_icon();
        p.wait(settle);
        assert!(!p.v.settled(true, p.now));
        // Never given, as a desktop may choose: nothing was lost.
        assert!(!p.v.settled(false, p.now));
        p.press_icon();
        assert!(!p.open());
        // Lost and given back.
        p.wait(1000);
        p.press_icon();
        p.lost(Lost::Focus);
        p.wait(settle);
        assert!(!p.v.settled(true, p.now));
        // Closed by then.
        p.press_icon();
        p.wait(1000);
        p.press_icon();
        p.lost(Lost::Focus);
        p.v.closed();
        p.wait(settle);
        assert!(!p.v.settled(false, p.now));
        // An earlier opening's time is up while a later one settles.
        p.press_icon();
        p.lost(Lost::Focus);
        p.wait(settle / 2);
        assert!(!p.v.settled(false, p.now));
        p.wait(settle / 2);
        assert!(p.v.settled(false, p.now));
    }

    #[test]
    fn on_linux_one_click_reported_as_two_opens_the_panel() {
        let mut p = Panel::new(Leaving::SettledFocus);
        p.press_icon();
        p.wait(5);
        p.press_icon();
        assert!(p.open());
        p.wait(SETTLE.as_millis() as u64);
        p.press_icon();
        assert!(!p.open());
    }

    #[test]
    fn elsewhere_nothing_waits_for_the_desktop_to_settle() {
        for leaving in [Leaving::Activation, Leaving::Focus] {
            let mut p = Panel::new(leaving);
            p.press_icon();
            p.wait(5);
            p.leave();
            assert!(!p.open(), "{leaving:?}");
            p.wait(1000);
            p.press_icon();
            p.wait(5);
            p.press_icon();
            assert!(!p.open(), "{leaving:?}");
            assert!(!p.v.settled(false, p.now));
        }
    }
}
