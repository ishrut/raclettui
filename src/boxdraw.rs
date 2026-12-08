//! Procedural rendering of box drawing, block element, braille and powerline
//! characters, like kitty, ghostty and wezterm do.
//!
//! Font glyphs for these rarely line up exactly with the cell grid, which
//! leaves gaps or overlaps between neighbouring cells. Drawing them from the
//! cell size guarantees that borders, bars and canvases join seamlessly.

/// Arm weights of the light / heavy box drawing characters, indexed from
/// U+2500. Each entry is `[left, right, up, down]` with 0 = none, 1 = light,
/// 2 = heavy. `None` marks characters left to the font (dashed lines,
/// double lines, diagonals).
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
        // 2550 double lines, left to the font
        N, N, N, N, N, N, N, N, N, N, N, N, N, N, N, N,
        // 2560 double lines, 256D-2570 rounded corners (handled separately)
        N, N, N, N, N, N, N, N, N, N, N, N, N, N, N, N,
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
        0x2500..=0x257F => lines(&mut canvas, LINES[(c - 0x2500) as usize]?, stroke),
        0x2580..=0x259F => block(&mut canvas, c),
        0x2800..=0x28FF => braille(&mut canvas, c),
        0xE0B0..=0xE0B3 => powerline(&mut canvas, c, stroke),
        _ => return None,
    }
    Some(canvas.data)
}

/// Start of a line of thickness `t` centered in a span of `len` pixels.
fn band(len: u32, t: u32) -> i32 {
    (len / 2) as i32 - (t / 2) as i32
}

fn lines(canvas: &mut Canvas, arms: [u8; 4], stroke: u32) {
    let thickness = |weight: u8| match weight {
        0 => 0,
        1 => stroke,
        _ => stroke * 2,
    };
    let [left, right, up, down] = arms.map(thickness);
    let (w, h) = (canvas.w as i32, canvas.h as i32);
    // every arm reaches across the central square of the thickest line, so
    // arms of different weights join without gaps
    let widest = left.max(right).max(up).max(down);
    let (cx0, cy0) = (band(canvas.w, widest), band(canvas.h, widest));
    let (cx1, cy1) = (cx0 + widest as i32, cy0 + widest as i32);

    let (cw, ch) = (canvas.w, canvas.h);
    let hband = |t: u32| (band(ch, t), band(ch, t) + t as i32);
    let vband = |t: u32| (band(cw, t), band(cw, t) + t as i32);
    if left > 0 {
        let (y0, y1) = hband(left);
        canvas.rect(0, y0, cx1, y1, 255);
    }
    if right > 0 {
        let (y0, y1) = hband(right);
        canvas.rect(cx0, y0, w, y1, 255);
    }
    if up > 0 {
        let (x0, x1) = vband(up);
        canvas.rect(x0, 0, x1, cy1, 255);
    }
    if down > 0 {
        let (x0, x1) = vband(down);
        canvas.rect(x0, cy0, x1, h, 255);
    }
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
        assert!(render('═', w, h, 1).is_none());
    }
}
