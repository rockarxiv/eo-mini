//! The tray icon's pixels, drawn here so the binary carries no image files:
//! the list mark from the mocks, the number of open items where the
//! platform shows it in the icon, and a dot when something needs the person.
//!
//! Shapes are strokes on a 24-unit grid, the list mark's own (three lines,
//! `M4 7h16 M4 12h10 M4 17h6`, two units wide with round ends), and each
//! pixel is shaded by how much of it they cover.

/// The dot's colour: the mocks' accent.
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
    /// The list mark alone, in black, for macOS to draw as a template in the
    /// menu bar's own colour; the count and the dot go in the title.
    Template,
    /// Square, with the dot at its top right corner (Windows' tray).
    Square { foreground: [u8; 4] },
    /// The mark, the count and the dot in a row (Linux's top bar).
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

/// The list mark's strokes, moved down by `dy`.
fn mark(x: f32, dy: f32) -> Vec<Stroke> {
    [(4.0, 7.0, 20.0), (4.0, 12.0, 14.0), (4.0, 17.0, 10.0)]
        .iter()
        .map(|&(x0, y, x1)| line(&[(x + x0, y + dy), (x + x1, y + dy)], 2.0))
        .collect()
}

/// The count's strokes, starting at `x`, centred on the mark's middle
/// line; returns them and where they end.
fn count(n: usize, x: f32) -> (Vec<Stroke>, f32) {
    // Cap height 11 units, as the mocks' 13px figures beside a 14px mark.
    let scale = 1.1;
    let advance = (DIGIT_W + 1.8) * scale;
    let top = 12.0 - DIGIT_H * scale / 2.0;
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

/// A shape to paint: strokes, or a filled disc, in one colour.
enum Shape {
    Strokes(Vec<Stroke>),
    Disc { c: (f32, f32), r: f32 },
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
        }
    }
}

/// Paints `shapes` onto a `width_units` by 24-unit canvas, `px` pixels to
/// the 24 units of height, four by four samples a pixel.
fn paint(width_units: f32, px: u32, shapes: &[(Shape, [u8; 4])]) -> Image {
    let scale = px as f32 / 24.0;
    let width = (width_units * scale).ceil() as u32;
    let height = px;
    let mut rgba = vec![0u8; (width * height * 4) as usize];
    const N: u32 = 4;
    for y in 0..height {
        for x in 0..width {
            let i = ((y * width + x) * 4) as usize;
            for (shape, colour) in shapes {
                let mut hits = 0;
                for sy in 0..N {
                    for sx in 0..N {
                        let p = (
                            (x as f32 + (sx as f32 + 0.5) / N as f32) / scale,
                            (y as f32 + (sy as f32 + 0.5) / N as f32) / scale,
                        );
                        if shape.covers(p) {
                            hits += 1;
                        }
                    }
                }
                if hits == 0 {
                    continue;
                }
                // Later shapes go over earlier ones.
                let a = hits as f32 / (N * N) as f32 * colour[3] as f32 / 255.0;
                let under = rgba[i + 3] as f32 / 255.0;
                let out_a = a + under * (1.0 - a);
                for c in 0..3 {
                    let v = (colour[c] as f32 * a + rgba[i + c] as f32 * under * (1.0 - a))
                        / out_a.max(f32::EPSILON);
                    rgba[i + c] = v.round() as u8;
                }
                rgba[i + 3] = (out_a * 255.0).round() as u8;
            }
        }
    }
    Image {
        width,
        height,
        rgba,
    }
}

/// The icon for `active` open items, `needs_you` of them waiting on the
/// person.
pub fn draw(layout: Layout, active: usize, needs_you: bool) -> Image {
    match layout {
        Layout::Template => paint(
            24.0,
            36,
            &[(Shape::Strokes(mark(0.0, 0.0)), [0, 0, 0, 255])],
        ),
        Layout::Square { foreground } => {
            // The mark sits a little lower, clear of the dot in the corner.
            let mut shapes = vec![(Shape::Strokes(mark(0.0, 1.5)), foreground)];
            if needs_you {
                shapes.push((
                    Shape::Disc {
                        c: (21.0, 3.0),
                        r: 3.0,
                    },
                    ACCENT,
                ));
            }
            paint(24.0, 32, &shapes)
        }
        Layout::Row { foreground } => {
            let mut shapes = vec![(Shape::Strokes(mark(0.0, 0.0)), foreground)];
            let mut end = 21.0;
            if active > 0 {
                let (digits, at) = count(active, 26.0);
                shapes.push((Shape::Strokes(digits), foreground));
                end = at;
            }
            if needs_you {
                let c = (end + 4.0 + 6.0 / 2.0, 12.0);
                shapes.push((Shape::Disc { c, r: 3.0 }, ACCENT));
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

    const WHITE: [u8; 4] = [255, 255, 255, 255];

    fn has_accent(img: &Image) -> bool {
        (0..img.height).any(|y| (0..img.width).any(|x| img.pixel(x, y) == ACCENT))
    }

    fn inked_columns(img: &Image) -> Vec<u32> {
        (0..img.width)
            .filter(|&x| (0..img.height).any(|y| img.pixel(x, y)[3] > 128))
            .collect()
    }

    #[test]
    fn square_icon_has_the_dot_only_when_something_needs_you() {
        let fg = [0x1a, 0x1a, 0x1a, 0xff];
        let plain = draw(Layout::Square { foreground: fg }, 3, false);
        let dotted = draw(Layout::Square { foreground: fg }, 3, true);
        assert_eq!((plain.width, plain.height), (32, 32));
        assert_eq!(plain.rgba.len(), 32 * 32 * 4);
        assert!(!has_accent(&plain));
        assert!(has_accent(&dotted));
        // The dot sits at the top right; the mark's top line runs across
        // the middle of the left side.
        assert_eq!(dotted.pixel(28, 4), ACCENT);
        assert_eq!(plain.pixel(10, 11)[3], 255);
        assert_eq!(plain.pixel(10, 5)[3], 0);
        // The dot doesn't touch the mark.
        assert_eq!(dotted.pixel(27, 9)[3], 0);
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
        assert!(has_accent(&three_dot) && !has_accent(&three));
        assert!(three.height == 32 && three_dot.height == 32);
        // The figure is drawn: ink to the right of the mark.
        let mark_end = (21.0_f32 * 32.0 / 24.0).ceil() as u32 + 1;
        assert!(inked_columns(&three).iter().any(|&x| x > mark_end + 3));
        assert!(!inked_columns(&none).iter().any(|&x| x > mark_end + 1));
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
    fn titles_and_tooltips() {
        assert_eq!(mac_title(3, true), ("3".into(), Some("●".into())));
        assert_eq!(mac_title(0, false), (String::new(), None));
        assert_eq!(tooltip(0, 0), "EO Mini: nothing running");
        assert_eq!(tooltip(1, 0), "EO Mini: 1 item active");
        assert_eq!(tooltip(4, 1), "EO Mini: 4 items active, 1 needs you");
    }
}
