//! Procedural rendering of box drawing, block element, braille and powerline
//! characters, like kitty, ghostty and wezterm do.
//!
//! Font glyphs for these rarely line up exactly with the cell grid, which
//! leaves gaps or overlaps between neighbouring cells. Drawing them from the
//! cell size guarantees that borders, bars and canvases join seamlessly.

/// Arm weights of the box drawing line characters, indexed from U+2500.
/// Each entry is `[left, right, up, down]` with 0 = none, 1 = light,
/// 2 = heavy, 3 = double. `None` marks characters drawn by other functions
/// (dashed lines, rounded corners, diagonals).
#[rustfmt::skip]
const LINES: [Option<[u8; 4]>; 0x80] = {
    const N: Option<[u8; 4]> = None;
    const fn a(l: u8, r: u8, u: u8, d: u8) -> Option<[u8; 4]> { Some([l, r, u, d]) }
    [
        // 2500 ─ ━ │ ┃ ┄ ┅ ┆ ┇ ┈ ┉ ┊ ┋ ┌ ┍ ┎ ┏
        a(1,1,0,0), a(2,2,0,0), a(0,0,1,1), a(0,0,2,2), N, N, N, N, N, N, N, N,
        a(0,1,0,1), a(0,2,0,1), a(0,1,0,2), a(0,2,0,2),
        // 2510 ┐ ┑ ┒ ┓ └ ┕ ┖ ┗ ┘ ┙ ┚ ┛ ├ ┝ ┞ ┟
        a(1,0,0,1), a(2,0,0,1), a(1,0,0,2), a(2,0,0,2),
        a(0,1,1,0), a(0,2,1,0), a(0,1,2,0), a(0,2,2,0),
        a(1,0,1,0), a(2,0,1,0), a(1,0,2,0), a(2,0,2,0),
        a(0,1,1,1), a(0,2,1,1), a(0,1,2,1), a(0,1,1,2),
        // 2520 ┠ ┡ ┢ ┣ ┤ ┥ ┦ ┧ ┨ ┩ ┪ ┫ ┬ ┭ ┮ ┯
        a(0,1,2,2), a(0,2,2,1), a(0,2,1,2), a(0,2,2,2),
        a(1,0,1,1), a(2,0,1,1), a(1,0,2,1), a(1,0,1,2),
        a(1,0,2,2), a(2,0,2,1), a(2,0,1,2), a(2,0,2,2),
        a(1,1,0,1), a(2,1,0,1), a(1,2,0,1), a(2,2,0,1),
        // 2530 ┰ ┱ ┲ ┳ ┴ ┵ ┶ ┷ ┸ ┹ ┺ ┻ ┼ ┽ ┾ ┿
        a(1,1,0,2), a(2,1,0,2), a(1,2,0,2), a(2,2,0,2),
        a(1,1,1,0), a(2,1,1,0), a(1,2,1,0), a(2,2,1,0),
        a(1,1,2,0), a(2,1,2,0), a(1,2,2,0), a(2,2,2,0),
        a(1,1,1,1), a(2,1,1,1), a(1,2,1,1), a(2,2,1,1),
        // 2540 ╀ ╁ ╂ ╃ ╄ ╅ ╆ ╇ ╈ ╉ ╊ ╋ ╌ ╍ ╎ ╏
        a(1,1,2,1), a(1,1,1,2), a(1,1,2,2), a(2,1,2,1),
        a(1,2,2,1), a(2,1,1,2), a(1,2,1,2), a(2,2,2,1),
        a(2,2,1,2), a(2,1,2,2), a(1,2,2,2), a(2,2,2,2),
        N, N, N, N,
        // 2550 ═ ║ ╒ ╓ ╔ ╕ ╖ ╗ ╘ ╙ ╚ ╛ ╜ ╝ ╞ ╟
        a(3,3,0,0), a(0,0,3,3), a(0,3,0,1), a(0,1,0,3),
        a(0,3,0,3), a(3,0,0,1), a(1,0,0,3), a(3,0,0,3),
        a(0,3,1,0), a(0,1,3,0), a(0,3,3,0), a(3,0,1,0),
        a(1,0,3,0), a(3,0,3,0), a(0,3,1,1), a(0,1,3,3),
        // 2560 ╠ ╡ ╢ ╣ ╤ ╥ ╦ ╧ ╨ ╩ ╪ ╫ ╬ ╭ ╮ ╯
        a(0,3,3,3), a(3,0,1,1), a(1,0,3,3), a(3,0,3,3),
        a(3,3,0,1), a(1,1,0,3), a(3,3,0,3), a(3,3,1,0),
        a(1,1,3,0), a(3,3,3,0), a(3,3,1,1), a(1,1,3,3),
        a(3,3,3,3), N, N, N,
        // 2570 ╰ ╱ ╲ ╳ ╴ ╵ ╶ ╷ ╸ ╹ ╺ ╻ ╼ ╽ ╾ ╿
        N, N, N, N,
        a(1,0,0,0), a(0,0,1,0), a(0,1,0,0), a(0,0,0,1),
        a(2,0,0,0), a(0,0,2,0), a(0,2,0,0), a(0,0,0,2),
        a(1,2,0,0), a(0,0,1,2), a(2,1,0,0), a(0,0,2,1),
    ]
};

/// Coverage canvas of one glyph.
struct Canvas {
    data: Vec<u8>,
    w: u32,
    h: u32,
}

impl Canvas {
    fn new(w: u32, h: u32) -> Self {
        Self { data: vec![0; (w * h) as usize], w, h }
    }

    /// Fills the pixel rectangle `[x0, x1) x [y0, y1)`, clipped to the canvas.
    fn rect(&mut self, x0: i32, y0: i32, x1: i32, y1: i32, alpha: u8) {
        let (x0, x1) = (x0.clamp(0, self.w as i32) as u32, x1.clamp(0, self.w as i32) as u32);
        let (y0, y1) = (y0.clamp(0, self.h as i32) as u32, y1.clamp(0, self.h as i32) as u32);
        for y in y0..y1 {
            let row = (y * self.w) as usize;
            self.data[row + x0 as usize..row + x1 as usize].fill(alpha);
        }
    }

    /// Sets every pixel to the max of its value and `coverage(center)`.
    fn shade(&mut self, coverage: impl Fn(f32, f32) -> f32) {
        for y in 0..self.h {
            for x in 0..self.w {
                let c = coverage(x as f32 + 0.5, y as f32 + 0.5).clamp(0.0, 1.0);
                let px = &mut self.data[(y * self.w + x) as usize];
                *px = (*px).max((c * 255.0).round() as u8);
            }
        }
    }

    /// Like [`shade`](Self::shade) with 4x4 supersampling of an inside test.
    fn fill(&mut self, inside: impl Fn(f32, f32) -> bool) {
        self.shade(|x, y| {
            let mut hits = 0;
            for sy in 0..4 {
                for sx in 0..4 {
                    let px = x - 0.5 + (sx as f32 + 0.5) / 4.0;
                    let py = y - 0.5 + (sy as f32 + 0.5) / 4.0;
                    hits += u32::from(inside(px, py));
                }
            }
            hits as f32 / 16.0
        });
    }
}

/// Renders `ch` procedurally into a `w * h` coverage mask, or returns
/// `None` if the character should come from the font.
pub(crate) fn render(ch: char, w: u32, h: u32, stroke: u32) -> Option<Vec<u8>> {
    let c = ch as u32;
    let mut canvas = Canvas::new(w, h);
    match c {
        0x256D..=0x2570 => rounded_corner(&mut canvas, c, stroke),
        0x2504..=0x250B | 0x254C..=0x254F => dashed(&mut canvas, c, stroke),
        0x2571..=0x2573 => diagonal(&mut canvas, c, stroke),
        0x2500..=0x257F => lines(&mut canvas, LINES[(c - 0x2500) as usize]?, stroke),
        0x2580..=0x259F => block(&mut canvas, c),
        0x2800..=0x28FF => braille(&mut canvas, c),
        0xE0B0..=0xE0B3 => powerline(&mut canvas, c, stroke),
        0xE0B4..=0xE0B7 => rounded_powerline(&mut canvas, c, stroke),
        _ => return None,
    }
    Some(canvas.data)
}

/// Start of a line of thickness `t` centered in a span of `len` pixels.
fn band(len: u32, t: u32) -> i32 {
    (len / 2) as i32 - (t / 2) as i32
}

/// Thickness of a light (1) or heavy (2) line.
fn thickness(weight: u8, stroke: u32) -> u32 {
    if weight == 2 { stroke * 2 } else { stroke }
}

/// Lines crossing an axis, as seen along it.
#[derive(Clone, Copy)]
enum Crossing {
    None,
    /// One line covering `[start, end)`.
    Single(i32, i32),
    /// Two lines of thickness `t` starting at `start` and `start + 2t`.
    Double { start: i32, t: i32, through: bool },
}

impl Crossing {
    /// The lines drawn by the perpendicular arms `neg` / `pos`, centered in `len`.
    fn new(neg: u8, pos: u8, len: u32, stroke: u32) -> Self {
        if neg == 3 || pos == 3 {
            let start = band(len, 3 * stroke);
            Self::Double { start, t: stroke as i32, through: neg > 0 && pos > 0 }
        } else if neg.max(pos) > 0 {
            let t = thickness(neg.max(pos), stroke);
            Self::Single(band(len, t), band(len, t) + t as i32)
        } else {
            Self::None
        }
    }
}

fn lines(canvas: &mut Canvas, [left, right, up, down]: [u8; 4], stroke: u32) {
    // horizontal arms cross the vertical lines and the other way around
    arms(canvas, true, [left, right], [up, down], stroke);
    arms(canvas, false, [up, down], [left, right], stroke);
}

/// Draws the two arms of one axis (`[left, right]` or `[up, down]`), joined
/// to the lines of the perpendicular arms like kitty does: double lines form
/// nested corners, and a single line attaches to the nearest line of a
/// double one.
fn arms(canvas: &mut Canvas, horizontal: bool, [neg, pos]: [u8; 2], perp_arms: [u8; 2], stroke: u32) {
    let (len, across_len) = if horizontal { (canvas.w, canvas.h) } else { (canvas.h, canvas.w) };
    let len_i = len as i32;
    let mid = len_i / 2;
    let perp = Crossing::new(perp_arms[0], perp_arms[1], len, stroke);
    // centre crossing of single arms without perpendicular lines
    let widest = thickness(neg.max(pos), stroke);
    let center = (band(len, widest), band(len, widest) + widest as i32);

    let mut draw = |along: (i32, i32), across: (i32, i32)| {
        if horizontal {
            canvas.rect(along.0, across.0, along.1, across.1, 255);
        } else {
            canvas.rect(across.0, along.0, across.1, along.1, 255);
        }
    };

    for (weight, is_pos) in [(neg, false), (pos, true)] {
        if weight == 0 {
            continue;
        }
        let opposite = if is_pos { neg } else { pos } > 0;
        if weight != 3 {
            let t = thickness(weight, stroke);
            let across = (band(across_len, t), band(across_len, t) + t as i32);
            let along = match (perp, is_pos) {
                (Crossing::None, false) => (0, center.1),
                (Crossing::None, true) => (center.0, len_i),
                (Crossing::Single(_, end), false) => (0, end),
                (Crossing::Single(start, _), true) => (start, len_i),
                // attach to the near line of a double line passing through,
                // reach the far one at a corner
                (Crossing::Double { start, t, through }, false) => (0, start + if through { t } else { 3 * t }),
                (Crossing::Double { start, t, through }, true) => (start + if through { 2 * t } else { 0 }, len_i),
            };
            draw(along, across);
            continue;
        }

        let t = stroke as i32;
        let first = band(across_len, 3 * stroke);
        // the line on the negative (left / up) side, then the other one
        for (across_start, side_pos) in [(first, false), (first + 2 * t, true)] {
            let same_side = if side_pos { perp_arms[1] } else { perp_arms[0] } > 0;
            let other_side = if side_pos { perp_arms[0] } else { perp_arms[1] } > 0;
            let along = if !is_pos {
                let end = match perp {
                    _ if !same_side && opposite => mid,
                    Crossing::Single(_, end) if same_side || other_side => end,
                    Crossing::Double { start, t, .. } if same_side => start + t,
                    Crossing::Double { start, t, .. } if other_side => start + 3 * t,
                    _ => mid,
                };
                (0, end)
            } else {
                let start = match perp {
                    _ if !same_side && opposite => mid,
                    Crossing::Single(start, _) if same_side || other_side => start,
                    Crossing::Double { start, t, .. } if same_side => start + 2 * t,
                    Crossing::Double { start, .. } if other_side => start,
                    _ => mid,
                };
                (start, len_i)
            };
            draw(along, (across_start, across_start + t));
        }
    }
}

/// ┄ ┅ ┆ ┇ ┈ ┉ ┊ ┋ ╌ ╍ ╎ ╏: evenly spaced dashes.
fn dashed(canvas: &mut Canvas, c: u32, stroke: u32) {
    let (horizontal, heavy, dashes) = match c {
        0x2504..=0x250B => {
            let i = c - 0x2504;
            (i % 4 < 2, i % 2 == 1, if i < 4 { 3 } else { 4 })
        }
        _ => {
            let i = c - 0x254C;
            (i < 2, i % 2 == 1, 2)
        }
    };
    let t = thickness(if heavy { 2 } else { 1 }, stroke);
    let (len, across_len) = if horizontal { (canvas.w, canvas.h) } else { (canvas.h, canvas.w) };
    let across = (band(across_len, t), band(across_len, t) + t as i32);
    let segment = len as i32 / dashes;
    let gap = (segment / 4).max(1);
    for i in 0..dashes {
        let start = len as i32 * i / dashes + gap / 2;
        let end = len as i32 * (i + 1) / dashes - (gap - gap / 2);
        if horizontal {
            canvas.rect(start, across.0, end, across.1, 255);
        } else {
            canvas.rect(across.0, start, across.1, end, 255);
        }
    }
}

/// ╱ ╲ ╳: antialiased lines between the cell corners.
fn diagonal(canvas: &mut Canvas, c: u32, stroke: u32) {
    let (w, h) = (canvas.w as f32, canvas.h as f32);
    let t = stroke as f32;
    let rising = c != 0x2572;
    let falling = c != 0x2571;
    canvas.shade(|x, y| {
        let mut d = f32::MAX;
        if rising {
            d = d.min(segment_distance((x, y), (0.0, h), (w, 0.0)));
        }
        if falling {
            d = d.min(segment_distance((x, y), (0.0, 0.0), (w, h)));
        }
        t / 2.0 + 0.5 - d
    });
}

/// ╭ ╮ ╯ ╰: a quarter circle joining the two arms, continued by straight lines.
fn rounded_corner(canvas: &mut Canvas, c: u32, stroke: u32) {
    // direction of the horizontal and vertical arm
    let (sx, sy) = match c {
        0x256D => (1.0, 1.0),   // ╭ right, down
        0x256E => (-1.0, 1.0),  // ╮ left, down
        0x256F => (-1.0, -1.0), // ╯ left, up
        _ => (1.0, -1.0),       // ╰ right, up
    };
    let t = stroke as f32;
    let (w, h) = (canvas.w as f32, canvas.h as f32);
    // centers of the vertical / horizontal line bands
    let xm = band(canvas.w, stroke) as f32 + t / 2.0;
    let ym = band(canvas.h, stroke) as f32 + t / 2.0;
    let rx = if sx > 0.0 { w - xm } else { xm };
    let ry = if sy > 0.0 { h - ym } else { ym };
    let r = rx.min(ry).max(t);
    let (ccx, ccy) = (xm + sx * r, ym + sy * r);

    canvas.shade(|x, y| {
        // quadrant of the circle facing the cell center
        if (x - ccx) * sx > 0.0 || (y - ccy) * sy > 0.0 {
            return 0.0;
        }
        let d = ((x - ccx).powi(2) + (y - ccy).powi(2)).sqrt();
        t / 2.0 + 0.5 - (d - r).abs()
    });
    let (hy0, vx0) = (band(canvas.h, stroke), band(canvas.w, stroke));
    // the straight lines start one pixel inside the arc, so the antialiased
    // arc ends are fully covered where they meet the neighbouring cells
    let s = stroke as i32;
    if sx > 0.0 {
        canvas.rect((ccx - 1.0).floor() as i32, hy0, canvas.w as i32, hy0 + s, 255);
    } else {
        canvas.rect(0, hy0, (ccx + 1.0).ceil() as i32, hy0 + s, 255);
    }
    if sy > 0.0 {
        canvas.rect(vx0, (ccy - 1.0).floor() as i32, vx0 + s, canvas.h as i32, 255);
    } else {
        canvas.rect(vx0, 0, vx0 + s, (ccy + 1.0).ceil() as i32, 255);
    }
}

/// Block elements U+2580 to U+259F.
fn block(canvas: &mut Canvas, c: u32) {
    let (w, h) = (canvas.w as i32, canvas.h as i32);
    let eighth_h = |k: i32| (h * k + 4) / 8;
    let eighth_w = |k: i32| (w * k + 4) / 8;
    let (mx, my) = (w / 2, h / 2);
    // quadrants: upper left, upper right, lower left, lower right
    let quadrants = |canvas: &mut Canvas, ul: bool, ur: bool, ll: bool, lr: bool| {
        if ul { canvas.rect(0, 0, mx, my, 255); }
        if ur { canvas.rect(mx, 0, w, my, 255); }
        if ll { canvas.rect(0, my, mx, h, 255); }
        if lr { canvas.rect(mx, my, w, h, 255); }
    };
    match c {
        0x2580 => quadrants(canvas, true, true, false, false),
        0x2581..=0x2587 => canvas.rect(0, h - eighth_h((c - 0x2580) as i32), w, h, 255),
        0x2588 => canvas.rect(0, 0, w, h, 255),
        0x2589..=0x258F => canvas.rect(0, 0, eighth_w(8 - (c - 0x2588) as i32), h, 255),
        0x2590 => quadrants(canvas, false, true, false, true),
        0x2591 => canvas.rect(0, 0, w, h, 64),
        0x2592 => canvas.rect(0, 0, w, h, 128),
        0x2593 => canvas.rect(0, 0, w, h, 191),
        0x2594 => canvas.rect(0, 0, w, eighth_h(1), 255),
        0x2595 => canvas.rect(w - eighth_w(1), 0, w, h, 255),
        0x2596 => quadrants(canvas, false, false, true, false),
        0x2597 => quadrants(canvas, false, false, false, true),
        0x2598 => quadrants(canvas, true, false, false, false),
        0x2599 => quadrants(canvas, true, false, true, true),
        0x259A => quadrants(canvas, true, false, false, true),
        0x259B => quadrants(canvas, true, true, true, false),
        0x259C => quadrants(canvas, true, true, false, true),
        0x259D => quadrants(canvas, false, true, false, false),
        0x259E => quadrants(canvas, false, true, true, false),
        _ => quadrants(canvas, false, true, true, true),
    }
}

/// Braille patterns U+2800 to U+28FF: a 2x4 grid of dots.
fn braille(canvas: &mut Canvas, c: u32) {
    // bit -> (column, row) of the dot
    const DOTS: [(i32, i32); 8] = [(0, 0), (0, 1), (0, 2), (1, 0), (1, 1), (1, 2), (0, 3), (1, 3)];
    let (w, h) = (canvas.w as i32, canvas.h as i32);
    let size = ((w / 2).min(h / 4) * 3 / 5).max(1);
    for (bit, (col, row)) in DOTS.iter().enumerate() {
        if c & (1 << bit) == 0 {
            continue;
        }
        // center of the dot's sub cell
        let cx = (2 * col + 1) * w / 4;
        let cy = (2 * row + 1) * h / 8;
        let (x0, y0) = (cx - size / 2, cy - size / 2);
        canvas.rect(x0, y0, x0 + size, y0 + size, 255);
    }
}

/// Rounded powerline separators U+E0B4 to U+E0B7: half ellipses as tall as
/// the cell, flat against one side, so a fill continues into the next cell.
/// Fonts draw them taller than the cell, which clipped their tops.
fn rounded_powerline(canvas: &mut Canvas, c: u32, stroke: u32) {
    let (w, h) = (canvas.w as f32, canvas.h as f32);
    // E0B4/E0B5 bulge to the right from the left edge, E0B6/E0B7 to the left
    let cx = if c <= 0xE0B5 { 0.0 } else { w };
    let (rx, ry) = (w, h / 2.0);
    // the ellipse's normalized radius at a point: 1 on its edge
    let radius = move |x: f32, y: f32| (((x - cx) / rx).powi(2) + ((y - ry) / ry).powi(2)).sqrt();
    match c {
        0xE0B4 | 0xE0B6 => canvas.fill(|x, y| radius(x, y) <= 1.0),
        // the outlines: a line of the stroke's width along the edge
        _ => {
            let t = stroke as f32;
            let scale = rx.min(ry);
            canvas.shade(|x, y| t / 2.0 + 0.5 - (radius(x, y) - 1.0).abs() * scale);
        }
    }
}

/// Powerline separators U+E0B0 to U+E0B3.
fn powerline(canvas: &mut Canvas, c: u32, stroke: u32) {
    let (w, h) = (canvas.w as f32, canvas.h as f32);
    // distance from the tip line: 0 at the vertical center, 1 at top / bottom
    let slope = move |y: f32| (2.0 * y / h - 1.0).abs();
    match c {
        // ▶ solid
        0xE0B0 => canvas.fill(|x, y| x / w <= 1.0 - slope(y)),
        // ◀ solid
        0xE0B2 => canvas.fill(|x, y| x / w >= slope(y)),
        // > and < outlines
        _ => {
            let flip = c == 0xE0B3;
            let t = stroke as f32;
            // the two edges from the corners to the tip
            let (tip, top, bottom) = if flip {
                ((0.0, h / 2.0), (w, 0.0), (w, h))
            } else {
                ((w, h / 2.0), (0.0, 0.0), (0.0, h))
            };
            canvas.shade(|x, y| {
                let d = segment_distance((x, y), top, tip).min(segment_distance((x, y), bottom, tip));
                t / 2.0 + 0.5 - d
            });
        }
    }
}

fn segment_distance(p: (f32, f32), a: (f32, f32), b: (f32, f32)) -> f32 {
    let (abx, aby) = (b.0 - a.0, b.1 - a.1);
    let (apx, apy) = (p.0 - a.0, p.1 - a.1);
    let t = ((apx * abx + apy * aby) / (abx * abx + aby * aby)).clamp(0.0, 1.0);
    let (dx, dy) = (apx - t * abx, apy - t * aby);
    (dx * dx + dy * dy).sqrt()
}

#[cfg(test)]
mod tests {
    use super::*;

    fn at(mask: &[u8], w: u32, x: u32, y: u32) -> u8 {
        mask[(y * w + x) as usize]
    }

    #[test]
    fn horizontal_line_spans_the_cell() {
        let (w, h) = (10, 20);
        let mask = render('─', w, h, 1).unwrap();
        for x in 0..w {
            assert_eq!(at(&mask, w, x, h / 2), 255);
        }
        assert_eq!(mask.iter().filter(|&&a| a == 255).count(), w as usize);
    }

    #[test]
    fn corners_join_their_neighbours() {
        let (w, h) = (10, 20);
        let corner = render('┌', w, h, 1).unwrap();
        // reaches the right and bottom edges on the line bands
        assert_eq!(at(&corner, w, w - 1, h / 2), 255);
        assert_eq!(at(&corner, w, w / 2, h - 1), 255);
        assert_eq!(at(&corner, w, 0, h / 2), 0);
        assert_eq!(at(&corner, w, w / 2, 0), 0);
        let rounded = render('╭', w, h, 1).unwrap();
        assert_eq!(at(&rounded, w, w - 1, h / 2), 255);
        assert_eq!(at(&rounded, w, w / 2, h - 1), 255);
    }

    #[test]
    fn blocks_fill_exact_fractions() {
        let (w, h) = (8, 16);
        let half = render('▄', w, h, 1).unwrap();
        assert_eq!(half.iter().filter(|&&a| a == 255).count(), (w * h / 2) as usize);
        let full = render('█', w, h, 1).unwrap();
        assert!(full.iter().all(|&a| a == 255));
        assert!(render('a', w, h, 1).is_none());
    }

    #[test]
    fn rounded_ends_fill_the_cell_height() {
        let (w, h) = (8, 16);
        // ◗ from the left edge: the whole left column, the tip at the right middle
        let right = render('\u{e0b4}', w, h, 1).unwrap();
        assert!((1..h - 1).all(|y| at(&right, w, 0, y) > 127), "flat side covers the height");
        assert!(at(&right, w, w - 1, h / 2) > 127);
        assert_eq!(at(&right, w, w - 1, 0), 0);
        assert_eq!(at(&right, w, w - 1, h - 1), 0);
        // ◖ mirrored
        let left = render('\u{e0b6}', w, h, 1).unwrap();
        assert!((1..h - 1).all(|y| at(&left, w, w - 1, y) > 127));
        assert_eq!(at(&left, w, 0, 0), 0);
        // the outline is thin: far less ink than the solid one
        let outline = render('\u{e0b5}', w, h, 1).unwrap();
        let ink = |m: &[u8]| m.iter().map(|&a| u32::from(a)).sum::<u32>();
        assert!(ink(&outline) * 2 < ink(&right));
    }

    /// Renders `ch` as ASCII art, `#` for covered pixels.
    fn art(ch: char, w: u32, h: u32) -> Vec<String> {
        let mask = render(ch, w, h, 1).unwrap();
        mask.chunks(w as usize)
            .map(|row| row.iter().map(|&a| if a > 127 { '#' } else { '.' }).collect())
            .collect()
    }

    #[test]
    fn double_lines_nest_and_join() {
        // 9x9 cell: double lines at 3..4 and 5..6
        assert_eq!(
            art('╔', 9, 9),
            [
                ".........",
                ".........",
                ".........",
                "...######",
                "...#.....",
                "...#.####",
                "...#.#...",
                "...#.#...",
                "...#.#...",
            ]
        );
        assert_eq!(
            art('╬', 9, 9),
            [
                "...#.#...",
                "...#.#...",
                "...#.#...",
                "####.####",
                ".........",
                "####.####",
                "...#.#...",
                "...#.#...",
                "...#.#...",
            ]
        );
        // single vertical hanging from the lower line of a double horizontal
        assert_eq!(
            art('╤', 9, 9),
            [
                ".........",
                ".........",
                ".........",
                "#########",
                ".........",
                "#########",
                "....#....",
                "....#....",
                "....#....",
            ]
        );
        // continuous with ═ on both sides
        assert!(art('═', 9, 9)[3].chars().all(|c| c == '#'));
    }

    #[test]
    fn dashes_and_diagonals() {
        // even spacing, also across neighbouring cells
        assert_eq!(art('┄', 12, 9)[4], "###.###.###.");
        let cross = art('╳', 9, 9);
        assert_eq!(&cross[0][0..1], "#");
        assert_eq!(&cross[4][4..5], "#");
        assert_eq!(&cross[8][8..9], "#");
    }
}
