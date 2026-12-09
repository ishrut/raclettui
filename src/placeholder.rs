//! Placeholder cells: ratatui cells that show one tile of an image.
//!
//! Like kitty's Unicode placeholders, an image is drawn by writing ordinary
//! cells into the ratatui `Buffer`, each naming the image and which
//! cell-sized tile of it to show. Diffing, clipping, layering and partial
//! redraws keep working, and the pixels reach the renderer separately, once
//! (see [`crate::images`]).
//!
//! A placeholder cell has:
//!
//! - the symbol [`MARKER`] (`U+10EEEE`, a private use character of width 1)
//!   followed by four supplementary variation selectors (`U+E0100..`,
//!   width 0): two digits in base 240 for the tile row, two for the column.
//!   The symbol is one column wide, so ratatui doesn't skip the cells after
//!   it, and short enough (20 bytes) to be stored inline in the cell.
//! - the image id as its 24 bit RGB foreground color.

use ratatui_core::style::Color;

/// First character of a placeholder symbol.
pub(crate) const MARKER: char = '\u{10EEEE}';
/// Variation selector 17, digit 0.
const SELECTOR: u32 = 0xE0100;
/// Number of supplementary variation selectors, the base of the digits.
const BASE: u32 = 240;
/// Tiles per axis an image can have.
pub(crate) const MAX_TILES: u32 = BASE * BASE;
/// Length of a placeholder symbol in bytes.
pub(crate) const SYMBOL_LEN: usize = 4 + 4 * 4;
/// Largest image id, ids are stored in 24 bits.
pub(crate) const MAX_ID: u32 = 0xFF_FFFF;

/// The symbol of the placeholder of tile `(row, col)`, written into `buf`.
/// Coordinates are clamped to [`MAX_TILES`].
#[cfg_attr(not(feature = "image"), allow(dead_code))]
pub(crate) fn encode(row: u32, col: u32, buf: &mut [u8; SYMBOL_LEN]) -> &str {
    let (row, col) = (row.min(MAX_TILES - 1), col.min(MAX_TILES - 1));
    let digits = [row / BASE, row % BASE, col / BASE, col % BASE];
    MARKER.encode_utf8(&mut buf[..4]);
    for (i, digit) in digits.into_iter().enumerate() {
        let ch = char::from_u32(SELECTOR + digit).unwrap_or('\u{E0100}');
        ch.encode_utf8(&mut buf[4 + i * 4..8 + i * 4]);
    }
    // only valid UTF-8 was written
    std::str::from_utf8(buf).unwrap_or_default()
}

/// The tile `(row, col)` named by a placeholder symbol, `None` for any other symbol.
#[inline]
pub(crate) fn decode(symbol: &str) -> Option<(u32, u32)> {
    if symbol.len() != SYMBOL_LEN {
        return None;
    }
    let mut chars = symbol.chars();
    if chars.next() != Some(MARKER) {
        return None;
    }
    let mut digits = [0; 4];
    for digit in &mut digits {
        let value = (chars.next()? as u32).checked_sub(SELECTOR)?;
        if value >= BASE {
            return None;
        }
        *digit = value;
    }
    Some((digits[0] * BASE + digits[1], digits[2] * BASE + digits[3]))
}

/// The foreground color carrying image id `id`.
#[cfg_attr(not(feature = "image"), allow(dead_code))]
pub(crate) fn id_color(id: u32) -> Color {
    Color::Rgb((id >> 16) as u8, (id >> 8) as u8, id as u8)
}

/// The image id carried by a placeholder's foreground color.
#[inline]
pub(crate) fn color_id(color: Color) -> Option<u32> {
    match color {
        Color::Rgb(r, g, b) => Some(u32::from(r) << 16 | u32::from(g) << 8 | u32::from(b)),
        _ => None,
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use ratatui_core::buffer::{Buffer, Cell};
    use ratatui_core::layout::Rect;
    use unicode_width::UnicodeWidthStr;

    #[test]
    fn round_trip() {
        let mut buf = [0; SYMBOL_LEN];
        for (row, col) in [(0, 0), (1, 239), (240, 241), (MAX_TILES - 1, MAX_TILES - 1), (17, 4000)] {
            let symbol = encode(row, col, &mut buf);
            assert_eq!(symbol.len(), SYMBOL_LEN);
            assert_eq!(decode(symbol), Some((row, col)));
        }
        assert_eq!(decode(encode(MAX_TILES + 5, 0, &mut buf)), Some((MAX_TILES - 1, 0)));
        for id in [1, 0x123456, MAX_ID] {
            assert_eq!(color_id(id_color(id)), Some(id));
        }
    }

    #[test]
    fn other_symbols_are_not_placeholders() {
        for symbol in ["", " ", "a", "\u{10EEEE}", "abcdefghijklmnopqrst", "👍🏽", "\u{10EEEE}\u{E0100}\u{E0100}\u{E0100}a\u{E0100}"] {
            assert_eq!(decode(symbol), None, "{symbol:?}");
        }
    }

    #[test]
    fn placeholder_is_one_column_wide() {
        let mut buf = [0; SYMBOL_LEN];
        for (row, col) in [(0, 0), (239, 239), (1000, 57_000)] {
            assert_eq!(encode(row, col, &mut buf).width(), 1);
        }
    }

    #[test]
    fn buffer_diff_keeps_every_placeholder() {
        let area = Rect::new(0, 0, 8, 1);
        let old = Buffer::empty(area);
        let mut new = Buffer::empty(area);
        let mut buf = [0; SYMBOL_LEN];
        for x in 0..8 {
            let cell: &mut Cell = &mut new[(x, 0)];
            cell.set_symbol(encode(0, u32::from(x), &mut buf)).set_fg(id_color(7));
        }
        let diff = old.diff(&new);
        assert_eq!(diff.len(), 8);
        for (i, (x, _, cell)) in diff.into_iter().enumerate() {
            assert_eq!(usize::from(x), i);
            assert_eq!(decode(cell.symbol()), Some((0, i as u32)));
        }
    }
}
