//! The tray icon's pixels, drawn here so the binary carries no image files:
//! the robot head logo, the number of open items where the platform shows it
//! in the icon, and a dot when something needs the person.
//!
//! Shapes are on the logo's 24-unit grid, and each pixel is shaded by how
//! much of it they cover.

/// The dot's colour, the mocks' accent, which is also the robot's eyes and
/// antenna ball.
pub const ACCENT: [u8; 4] = [0xe8, 0x94, 0x0c, 0xff];

/// An RGBA image, rows top to bottom.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Image {
    pub width: u32,
    pub height: u32,
    pub rgba: Vec<u8>,
}

impl Image {
    pub fn pixel(&self, x: u32, y: u32) -> [u8; 4] {
        let i = ((y * self.width + x) * 4) as usize;
        [
            self.rgba[i],
            self.rgba[i + 1],
            self.rgba[i + 2],
            self.rgba[i + 3],
        ]
    }
}

/// What the icon holds, by platform.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Layout {
    /// The robot alone, in black with its eyes and mouth cut out, for macOS
    /// to draw as a template in the menu bar's own colour; the count and the
    /// dot go in the title.
    Template,
    /// Square, with the dot at its top right corner (Windows' tray).
    Square { foreground: [u8; 4] },
    /// The robot, the count and the dot in a row (Linux's top bar).
    Row { foreground: [u8; 4] },
}

/// A stroke: points joined by lines `width` units wide with round ends.
struct Stroke {
    points: Vec<(f32, f32)>,
    width: f32,
}

fn line(points: &[(f32, f32)], width: f32) -> Stroke {
    Stroke {
        points: points.to_vec(),
        width,
    }
}

/// An arc of the ellipse at `c` with radii `r`, from angle `a0` to `a1`
/// in degrees, y pointing down (so 270 is the top).
fn arc(c: (f32, f32), r: (f32, f32), a0: f32, a1: f32) -> Vec<(f32, f32)> {
    let steps = (((a1 - a0).abs() / 12.0).ceil() as usize).max(2);
    (0..=steps)
        .map(|i| {
            let a = (a0 + (a1 - a0) * i as f32 / steps as f32).to_radians();
            (c.0 + r.0 * a.cos(), c.1 + r.1 * a.sin())
        })
        .collect()
}

const DIGIT_W: f32 = 6.0;
const DIGIT_H: f32 = 10.0;

/// A digit's strokes in a 6 by 10 box, its top left at the origin.
fn digit(d: u8) -> Vec<Vec<(f32, f32)>> {
    match d {
        0 => vec![arc((3.0, 5.0), (2.6, 4.6), 0.0, 360.0)],
        1 => vec![vec![(1.3, 2.0), (3.4, 0.4), (3.4, 9.6)]],
        2 => {
            let mut p = arc((3.0, 2.9), (2.4, 2.5), 190.0, 390.0);
            p.extend([(0.6, 9.6), (5.5, 9.6)]);
            vec![p]
        }
        3 => vec![
            arc((3.0, 2.7), (2.3, 2.3), 200.0, 450.0),
            arc((3.0, 7.2), (2.5, 2.4), 270.0, 520.0),
        ],
        4 => vec![vec![(4.3, 9.6), (4.3, 0.4), (0.4, 6.9), (5.6, 6.9)]],
        5 => {
            let mut p = vec![(5.2, 0.4), (1.0, 0.4), (0.7, 4.6)];
            p.extend(arc((3.0, 6.8), (2.6, 2.8), 215.0, 520.0));
            vec![p]
        }
        6 => vec![
            vec![(4.9, 0.8), (3.2, 0.4), (1.5, 1.3), (0.6, 3.8), (0.5, 7.0)],
            arc((3.0, 7.1), (2.5, 2.5), 0.0, 360.0),
        ],
        7 => vec![vec![(0.4, 0.4), (5.6, 0.4), (2.2, 9.6)]],
        8 => vec![
            arc((3.0, 2.6), (2.1, 2.2), 0.0, 360.0),
            arc((3.0, 7.3), (2.5, 2.3), 0.0, 360.0),
        ],
        _ => vec![
            arc((3.0, 2.9), (2.5, 2.5), 0.0, 360.0),
            vec![(5.5, 3.0), (5.5, 6.2), (4.5, 8.7), (2.8, 9.6), (1.1, 9.2)],
        ],
    }
}

/// The count's strokes, starting at `x`, centred on the robot's head;
/// returns them and where they end.
fn count(n: usize, x: f32) -> (Vec<Stroke>, f32) {
    // Cap height 11 units, as the mocks' 13px figures beside a 14px mark.
    let scale = 1.1;
    let advance = (DIGIT_W + 1.8) * scale;
    let top = 13.5 - DIGIT_H * scale / 2.0;
    let mut strokes = Vec::new();
    let mut at = x;
    for d in n.to_string().bytes().map(|b| b - b'0') {
        for p in digit(d) {
            let pts: Vec<(f32, f32)> = p
                .iter()
                .map(|&(px, py)| (at + px * scale, top + py * scale))
                .collect();
            strokes.push(line(&pts, 2.0));
        }
        at += advance;
    }
    (strokes, at - 1.8 * scale)
}

/// Distance from `p` to the segment `a`-`b`.
fn distance(p: (f32, f32), a: (f32, f32), b: (f32, f32)) -> f32 {
    let (dx, dy) = (b.0 - a.0, b.1 - a.1);
    let len = dx * dx + dy * dy;
    let t = if len == 0.0 {
        0.0
    } else {
        (((p.0 - a.0) * dx + (p.1 - a.1) * dy) / len).clamp(0.0, 1.0)
    };
    let (qx, qy) = (a.0 + t * dx - p.0, a.1 + t * dy - p.1);
    (qx * qx + qy * qy).sqrt()
}

/// A shape to paint, on the 24-unit grid.
enum Shape {
    Strokes(Vec<Stroke>),
    Disc {
        c: (f32, f32),
        r: f32,
    },
    /// A rectangle from `(x0, y0)` to `(x1, y1)` with corners rounded by `r`.
    Rounded {
        x0: f32,
        y0: f32,
        x1: f32,
        y1: f32,
        r: f32,
    },
}

impl Shape {
    fn covers(&self, p: (f32, f32)) -> bool {
        match self {
            Shape::Strokes(strokes) => strokes.iter().any(|s| {
                let half = s.width / 2.0;
                if s.points.len() == 1 {
                    return distance(p, s.points[0], s.points[0]) <= half;
                }
                s.points.windows(2).any(|w| distance(p, w[0], w[1]) <= half)
            }),
            Shape::Disc { c, r } => distance(p, *c, *c) <= *r,
            Shape::Rounded { x0, y0, x1, y1, r } => {
                // The nearest point of the rectangle shrunk by `r`.
                let q = (
                    p.0.clamp(x0 + r, (x1 - r).max(x0 + r)),
                    p.1.clamp(y0 + r, (y1 - r).max(y0 + r)),
                );
                distance(p, q, q) <= *r
            }
        }
    }
}

/// What a shape does where it lies: paints a colour over what's below, or
/// cuts through to clear, so the eyes and mouth can be holes in the head.
#[derive(Clone, Copy)]
enum Ink {
    Paint([u8; 4]),
    Cut,
}

/// Paints `shapes`, in order, onto a `width_units` by 24-unit canvas, `px`
/// pixels to the 24 units of height. Each pixel is five by five samples;
/// each sample takes the last shape that covers it, and the pixel is their
/// average.
fn paint(width_units: f32, px: u32, shapes: &[(Shape, Ink)]) -> Image {
    let scale = px as f32 / 24.0;
    let width = (width_units * scale).ceil() as u32;
    let height = px;
    let mut rgba = vec![0u8; (width * height * 4) as usize];
    const N: u32 = 5;
    for y in 0..height {
        for x in 0..width {
            // Premultiplied sums over the samples.
            let mut sum = [0f32; 4];
            for sy in 0..N {
                for sx in 0..N {
                    let p = (
                        (x as f32 + (sx as f32 + 0.5) / N as f32) / scale,
                        (y as f32 + (sy as f32 + 0.5) / N as f32) / scale,
                    );
                    let mut ink = None;
                    for (shape, how) in shapes {
                        if shape.covers(p) {
                            ink = match how {
                                Ink::Paint(c) => Some(*c),
                                Ink::Cut => None,
                            };
                        }
                    }
                    if let Some(c) = ink {
                        let a = c[3] as f32 / 255.0;
                        for k in 0..3 {
                            sum[k] += c[k] as f32 * a;
                        }
                        sum[3] += a;
                    }
                }
            }
            if sum[3] == 0.0 {
                continue;
            }
            let i = ((y * width + x) * 4) as usize;
            for k in 0..3 {
                rgba[i + k] = (sum[k] / sum[3]).round() as u8;
            }
            rgba[i + 3] = (sum[3] / (N * N) as f32 * 255.0).round() as u8;
        }
    }
    Image {
        width,
        height,
        rgba,
    }
}

/// The robot head's colours.
struct Colours {
    head: [u8; 4],
    /// The antenna's ball.
    ball: Ink,
    eyes: Ink,
    mouth: Ink,
}

/// The robot head, the logo: an antenna with a ball on top, a rounded head,
/// two round eyes and a straight mouth, on the 24-unit grid (`M12 2V5`,
/// ball at 12,2.5 r1.5, head 3,6 to 21,21 r5, eyes at 9,13 and 15,13 r2,
/// mouth `M9.5 17.5H14.5`). At tray sizes a unit is under a pixel, so the
/// eyes, the mouth and the antenna are drawn a little bolder than the logo
/// to stay clear when the icon is shown at 16 pixels.
fn robot(colours: &Colours) -> Vec<(Shape, Ink)> {
    vec![
        (
            Shape::Strokes(vec![line(&[(12.0, 2.5), (12.0, 6.5)], 2.2)]),
            Ink::Paint(colours.head),
        ),
        (
            Shape::Rounded {
                x0: 3.0,
                y0: 6.0,
                x1: 21.0,
                y1: 21.0,
                r: 5.0,
            },
            Ink::Paint(colours.head),
        ),
        (
            Shape::Disc {
                c: (12.0, 2.5),
                r: 1.9,
            },
            colours.ball,
        ),
        (
            Shape::Disc {
                c: (8.8, 12.8),
                r: 2.3,
            },
            colours.eyes,
        ),
        (
            Shape::Disc {
                c: (15.2, 12.8),
                r: 2.3,
            },
            colours.eyes,
        ),
        (
            Shape::Strokes(vec![line(&[(9.3, 17.4), (14.7, 17.4)], 1.9)]),
            colours.mouth,
        ),
    ]
}

/// The logo's purple, for the head on a light bar.
pub const HEAD: [u8; 4] = [0x53, 0x4a, 0xb7, 0xff];
/// A lighter purple for the head on a dark bar, where the logo's own is too
/// dark to see (2.3 to 1 against Windows' dark taskbar; this is over 5 to 1).
pub const HEAD_ON_DARK: [u8; 4] = [0x8b, 0x84, 0xe8, 0xff];
const WHITE: [u8; 4] = [0xff, 0xff, 0xff, 0xff];

/// Whether `foreground`, the colour the bar's own text is drawn in, is
/// light, so the bar is dark.
fn on_dark(foreground: [u8; 4]) -> bool {
    let [r, g, b, _] = foreground;
    (r as u32 * 299 + g as u32 * 587 + b as u32 * 114) / 1000 > 128
}

/// The robot in the logo's colours for a bar whose text is `foreground`.
/// While the dot shows, the eyes are white, so the dot is the only orange
/// thing in the icon besides the antenna's ball and reads as news.
fn coloured(foreground: [u8; 4], needs_you: bool) -> Colours {
    Colours {
        head: if on_dark(foreground) {
            HEAD_ON_DARK
        } else {
            HEAD
        },
        ball: Ink::Paint(ACCENT),
        eyes: Ink::Paint(if needs_you { WHITE } else { ACCENT }),
        mouth: Ink::Paint(WHITE),
    }
}

/// The dot that says something needs the person, with a clear ring around
/// it so it stands apart from whatever it's beside.
fn dot(c: (f32, f32), r: f32) -> [(Shape, Ink); 2] {
    [
        (Shape::Disc { c, r: r + 1.3 }, Ink::Cut),
        (Shape::Disc { c, r }, Ink::Paint(ACCENT)),
    ]
}

/// The icon for `active` open items, `needs_you` of them waiting on the
/// person.
pub fn draw(layout: Layout, active: usize, needs_you: bool) -> Image {
    match layout {
        Layout::Template => {
            // One colour: macOS keeps only the shape and draws it in the
            // menu bar's own, so the eyes and mouth are holes.
            let black = [0, 0, 0, 255];
            let colours = Colours {
                head: black,
                ball: Ink::Paint(black),
                eyes: Ink::Cut,
                mouth: Ink::Cut,
            };
            paint(24.0, 36, &robot(&colours))
        }
        Layout::Square { foreground } => {
            let mut shapes = robot(&coloured(foreground, needs_you));
            if needs_you {
                // The top right corner, clear of the head's rounded corner
                // and of the antenna.
                shapes.extend(dot((21.0, 3.0), 3.0));
            }
            paint(24.0, 32, &shapes)
        }
        Layout::Row { foreground } => {
            let mut shapes = robot(&coloured(foreground, needs_you));
            let mut end = 21.0;
            if active > 0 {
                let (digits, at) = count(active, 26.0);
                shapes.push((Shape::Strokes(digits), Ink::Paint(foreground)));
                end = at;
            }
            if needs_you {
                let c = (end + 4.0 + 6.0 / 2.0, 13.5);
                shapes.extend(dot(c, 3.0));
                end = c.0 + 3.0;
            }
            paint(end + 2.0, 32, &shapes)
        }
    }
}

/// The macOS title beside the template icon: the count and, when something
/// needs the person, a dot, as in the mock ("3 ●").
pub fn mac_title(active: usize, needs_you: bool) -> (String, Option<String>) {
    let count = if active > 0 {
        active.to_string()
    } else {
        String::new()
    };
    let dot = needs_you.then(|| "●".to_string());
    (count, dot)
}

/// The tooltip: what the icon stands for in words.
pub fn tooltip(active: usize, needs_you: usize) -> String {
    let items = match active {
        0 => "nothing running".to_string(),
        1 => "1 item active".to_string(),
        n => format!("{n} items active"),
    };
    match needs_you {
        0 => format!("EO Mini: {items}"),
        1 => format!("EO Mini: {items}, 1 needs you"),
        n => format!("EO Mini: {items}, {n} need you"),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn has_accent(img: &Image) -> bool {
        (0..img.height).any(|y| (0..img.width).any(|x| img.pixel(x, y) == ACCENT))
    }

    fn inked_columns(img: &Image) -> Vec<u32> {
        (0..img.width)
            .filter(|&x| (0..img.height).any(|y| img.pixel(x, y)[3] > 128))
            .collect()
    }

    /// The ink at a point on the 24-unit grid of a `px`-pixel-tall icon.
    fn at(img: &Image, px: u32, unit: (f32, f32)) -> [u8; 4] {
        let scale = px as f32 / 24.0;
        img.pixel((unit.0 * scale) as u32, (unit.1 * scale) as u32)
    }

    const DARK: [u8; 4] = [0x1a, 0x1a, 0x1a, 0xff];
    const EYE: (f32, f32) = (8.8, 12.8);
    const CHEEK: (f32, f32) = (5.5, 16.0);
    const MOUTH: (f32, f32) = (12.0, 17.4);
    const BALL: (f32, f32) = (12.0, 2.5);

    #[test]
    fn square_icon_is_the_robot_in_the_logo_colours() {
        let img = draw(Layout::Square { foreground: DARK }, 3, false);
        assert_eq!((img.width, img.height), (32, 32));
        assert_eq!(img.rgba.len(), 32 * 32 * 4);
        assert_eq!(at(&img, 32, CHEEK), HEAD);
        assert_eq!(at(&img, 32, EYE), ACCENT);
        assert_eq!(at(&img, 32, MOUTH), WHITE);
        assert_eq!(at(&img, 32, BALL), ACCENT);
        // Clear around the head and beside the antenna.
        assert_eq!(at(&img, 32, (1.0, 12.0))[3], 0);
        assert_eq!(at(&img, 32, (7.0, 3.0))[3], 0);
        assert_eq!(at(&img, 32, (12.0, 23.0))[3], 0);
    }

    #[test]
    fn square_icon_has_the_dot_only_when_something_needs_you() {
        let plain = draw(Layout::Square { foreground: DARK }, 3, false);
        let dotted = draw(Layout::Square { foreground: DARK }, 3, true);
        // The dot sits at the top right.
        assert_eq!(plain.pixel(28, 4)[3], 0);
        assert_eq!(dotted.pixel(28, 4), ACCENT);
        // A clear ring keeps it off the head's corner.
        assert_eq!(dotted.pixel(27, 9)[3], 0);
        assert_eq!(at(&dotted, 32, (20.5, 7.0))[3], 0);
        // While it shows, the eyes are white, so the dot is the news.
        assert_eq!(at(&dotted, 32, EYE), WHITE);
        assert_eq!(at(&dotted, 32, BALL), ACCENT);
    }

    #[test]
    fn the_head_is_lighter_on_a_dark_bar() {
        let light_bar = draw(Layout::Square { foreground: DARK }, 1, false);
        let dark_bar = draw(Layout::Square { foreground: WHITE }, 1, false);
        assert_eq!(at(&light_bar, 32, CHEEK), HEAD);
        assert_eq!(at(&dark_bar, 32, CHEEK), HEAD_ON_DARK);
        let row = draw(Layout::Row { foreground: WHITE }, 1, false);
        assert_eq!(at(&row, 32, CHEEK), HEAD_ON_DARK);
    }

    #[test]
    fn the_row_grows_with_the_count_and_the_dot() {
        let fg = WHITE;
        let none = draw(Layout::Row { foreground: fg }, 0, false);
        let three = draw(Layout::Row { foreground: fg }, 3, false);
        let three_dot = draw(Layout::Row { foreground: fg }, 3, true);
        let twelve = draw(Layout::Row { foreground: fg }, 12, false);
        assert!(none.width < three.width);
        assert!(three.width < three_dot.width);
        assert!(three.width < twelve.width);
        assert!(three.height == 32 && three_dot.height == 32);
        // The robot leads the row.
        assert_eq!(at(&three, 32, CHEEK), HEAD_ON_DARK);
        // The figure is drawn: ink to the right of the robot.
        let robot_end = (21.0_f32 * 32.0 / 24.0).ceil() as u32 + 1;
        assert!(inked_columns(&three).iter().any(|&x| x > robot_end + 3));
        assert!(!inked_columns(&none).iter().any(|&x| x > robot_end + 1));
        // The dot comes last, and only when something needs you.
        let accent_beyond = |img: &Image, x0: u32| {
            (x0..img.width).any(|x| (0..img.height).any(|y| img.pixel(x, y) == ACCENT))
        };
        assert!(accent_beyond(&three_dot, three.width));
        assert!(!accent_beyond(&three, robot_end));
    }

    #[test]
    fn every_digit_draws_something_different() {
        let mut seen = std::collections::HashSet::new();
        for d in 0..10 {
            let img = draw(Layout::Row { foreground: WHITE }, d, false);
            assert!(
                seen.insert(img.rgba.clone()),
                "digit {d} looks like another"
            );
        }
    }

    #[test]
    fn template_is_black_on_clear() {
        let img = draw(Layout::Template, 5, true);
        assert_eq!(img.width, img.height);
        assert!(!has_accent(&img));
        for px in img.rgba.chunks(4) {
            assert!(px[3] == 0 || px[..3] == [0, 0, 0]);
        }
    }

    #[test]
    fn template_cuts_the_eyes_and_mouth_out_of_the_head() {
        let img = draw(Layout::Template, 0, false);
        assert_eq!(at(&img, 36, CHEEK)[3], 255);
        assert_eq!(at(&img, 36, BALL)[3], 255);
        assert_eq!(at(&img, 36, EYE)[3], 0);
        assert_eq!(at(&img, 36, (15.2, 12.8))[3], 0);
        assert_eq!(at(&img, 36, MOUTH)[3], 0);
        // The same with or without anything open: the title carries that.
        assert_eq!(img, draw(Layout::Template, 7, true));
    }

    #[test]
    fn titles_and_tooltips() {
        assert_eq!(mac_title(3, true), ("3".into(), Some("●".into())));
        assert_eq!(mac_title(0, false), (String::new(), None));
        assert_eq!(tooltip(0, 0), "EO Mini: nothing running");
        assert_eq!(tooltip(1, 0), "EO Mini: 1 item active");
        assert_eq!(tooltip(4, 1), "EO Mini: 4 items active, 1 needs you");
    }
}
