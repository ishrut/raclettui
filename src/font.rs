//! Font discovery, cell metrics and glyph rasterization.
//!
//! Glyphs are rasterized with `swash` into bitmaps exactly one (or two, for
//! wide characters) cells large, ready to be copied into an atlas slot.
//! Box drawing, block elements, braille and powerline symbols are drawn
//! procedurally by [`crate::boxdraw`] so they join seamlessly between cells.

use std::collections::HashMap;
use std::sync::Arc;

use swash::scale::{Render, ScaleContext, Source, StrikeWith, image::Content};
use swash::shape::ShapeContext;
use swash::zeno::{Angle, Format, Transform};
use swash::{Attributes, CacheKey, FontRef, Stretch, Synthesis, Weight};

use crate::builder::WindowBuilder;
use crate::Error;

type FontData = Arc<dyn AsRef<[u8]> + Send + Sync>;

/// Families tried first, in order, for characters missing from the configured
/// font. If none has the character every other system font is checked.
const FALLBACK_FAMILIES: &[&str] = &[
    "Symbols Nerd Font Mono",
    "Symbols Nerd Font",
    "Noto Sans Mono",
    "DejaVu Sans Mono",
    "Noto Sans Symbols",
    "Noto Sans Symbols 2",
    "Noto Color Emoji",
    "Twemoji",
    "Noto Emoji",
    "Noto Sans CJK SC",
    "Noto Sans CJK JP",
    "Source Han Sans SC",
    "WenQuanYi Micro Hei",
    "Noto Sans",
    "DejaVu Sans",
];

/// One of the four faces of the grid font.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub(crate) enum FontStyle {
    Regular = 0,
    Bold = 1,
    Italic = 2,
    BoldItalic = 3,
}

impl FontStyle {
    pub const ALL: [FontStyle; 4] = [Self::Regular, Self::Bold, Self::Italic, Self::BoldItalic];

    pub fn new(bold: bool, italic: bool) -> Self {
        match (bold, italic) {
            (false, false) => Self::Regular,
            (true, false) => Self::Bold,
            (false, true) => Self::Italic,
            (true, true) => Self::BoldItalic,
        }
    }

    fn attributes(self) -> Attributes {
        let bold = matches!(self, Self::Bold | Self::BoldItalic);
        let italic = matches!(self, Self::Italic | Self::BoldItalic);
        Attributes::new(
            Stretch::NORMAL,
            if bold { Weight::BOLD } else { Weight::NORMAL },
            if italic { swash::Style::Italic } else { swash::Style::Normal },
        )
    }

    fn query(self) -> (fontdb::Weight, fontdb::Style) {
        let bold = matches!(self, Self::Bold | Self::BoldItalic);
        let italic = matches!(self, Self::Italic | Self::BoldItalic);
        (
            if bold { fontdb::Weight::BOLD } else { fontdb::Weight::NORMAL },
            if italic { fontdb::Style::Italic } else { fontdb::Style::Normal },
        )
    }
}

/// Size of a cell and positions of the lines drawn in it, in whole pixels.
#[derive(Debug, Clone, Copy, PartialEq)]
pub(crate) struct CellMetrics {
    pub width: u32,
    pub height: u32,
    /// Distance from the top of the cell to the baseline.
    pub baseline: i32,
    /// Font size in pixels per em, adjusted so a cell is exactly one advance wide.
    pub font_size: f32,
    pub underline_y: u32,
    /// Thickness of underlines, strikethroughs and light box drawing lines.
    pub stroke: u32,
    /// Thickness of light box drawing lines, measured from the font's own
    /// `─` so procedural lines look like the font's.
    pub box_stroke: u32,
    pub strike_y: u32,
}

/// A rasterized glyph covering `cells` cells.
pub(crate) struct Raster {
    /// `cells * width * height` coverage bytes, or 4 times that for RGBA.
    pub data: Vec<u8>,
    pub color: bool,
}

impl Raster {
    pub fn is_empty(&self) -> bool {
        if self.color {
            self.data.chunks_exact(4).all(|px| px[3] == 0)
        } else {
            self.data.iter().all(|&a| a == 0)
        }
    }
}

struct Font {
    data: FontData,
    offset: u32,
    key: CacheKey,
    attributes: Attributes,
}

impl Font {
    fn new(data: FontData, index: u32) -> Option<Self> {
        let font = FontRef::from_index((*data).as_ref(), index as usize)?;
        let (offset, key, attributes) = (font.offset, font.key, font.attributes());
        Some(Self { data, offset, key, attributes })
    }

    fn as_ref(&self) -> FontRef<'_> {
        FontRef { data: (*self.data).as_ref(), offset: self.offset, key: self.key }
    }

    fn has_char(&self, ch: char) -> bool {
        self.as_ref().charmap().map(ch) != 0
    }
}

/// The grid font: four styled faces, lazily loaded fallback fonts and a
/// scaler cache.
pub(crate) struct FontSet {
    db: fontdb::Database,
    fonts: Vec<Font>,
    /// Index into `fonts` per loaded fontdb face, `None` if it failed to load.
    loaded: HashMap<fontdb::ID, Option<usize>>,
    /// Font index of each [`FontStyle`].
    faces: [usize; 4],
    /// Preferred fallback faces, resolved on the first missing character.
    fallbacks: Option<Vec<fontdb::ID>>,
    /// Every other system face, best candidates first, resolved when a
    /// character is missing from the preferred fallbacks.
    all_faces: Option<Vec<fontdb::ID>>,
    /// Nerd Font faces, tried first for private use characters.
    nerd_faces: Option<Vec<fontdb::ID>>,
    /// Font used for characters missing from the primary faces.
    fallback_for: HashMap<char, Option<usize>>,
    scale: ScaleContext,
    shape: ShapeContext,
    pub metrics: CellMetrics,
}

impl FontSet {
    pub fn new(builder: &WindowBuilder) -> Result<Self, Error> {
        let mut db = fontdb::Database::new();
        db.load_system_fonts();

        let mut family = fontdb::Family::Monospace;
        let custom_name;
        if let Some(path) = &builder.font_path {
            let data = std::fs::read(path).map_err(Error::IoError)?;
            let ids = db.load_font_source(fontdb::Source::Binary(Arc::new(data)));
            custom_name = ids
                .first()
                .and_then(|id| db.face(*id))
                .and_then(|face| face.families.first())
                .map(|(name, _)| name.clone())
                .ok_or(Error::FontLoadingError)?;
            family = fontdb::Family::Name(&custom_name);
        }

        let mut set = Self {
            db: fontdb::Database::new(),
            fonts: Vec::new(),
            loaded: HashMap::new(),
            faces: [0; 4],
            fallbacks: None,
            all_faces: None,
            nerd_faces: None,
            fallback_for: HashMap::new(),
            scale: ScaleContext::new(),
            shape: ShapeContext::new(),
            metrics: CellMetrics {
                width: 1,
                height: 1,
                baseline: 0,
                font_size: builder.font_size,
                underline_y: 0,
                stroke: 1,
                box_stroke: 1,
                strike_y: 0,
            },
        };

        for style in FontStyle::ALL {
            let (weight, font_style) = style.query();
            let query = fontdb::Query {
                families: &[family, fontdb::Family::Monospace],
                weight,
                style: font_style,
                ..Default::default()
            };
            let id = db.query(&query).ok_or(Error::FontLoadingError)?;
            set.faces[style as usize] = load(&mut db, &mut set.fonts, &mut set.loaded, id)
                .ok_or(Error::FontLoadingError)?;
        }
        set.db = db;
        set.metrics = set.compute_metrics(builder.font_size)?;
        set.measure_box_stroke();
        Ok(set)
    }

    /// Cell metrics of the regular face at `requested_size`. The font size is
    /// adjusted slightly so the advance is a whole number of pixels, a
    /// fractional cell width would leave seams between cells.
    fn compute_metrics(&self, requested_size: f32) -> Result<CellMetrics, Error> {
        let requested_size = requested_size.max(1.0);
        let font = self.fonts[self.faces[FontStyle::Regular as usize]].as_ref();
        let glyph = font.charmap().map('M');
        let advance = font.glyph_metrics(&[]).scale(requested_size).advance_width(glyph);
        if advance <= 0.0 {
            return Err(Error::CharWidthError);
        }
        let width = advance.round().max(1.0);
        let font_size = requested_size * width / advance;

        let m = font.metrics(&[]).scale(font_size);
        let (ascent, descent, leading) = (m.ascent, m.descent.abs(), m.leading.max(0.0));
        let height = (ascent + descent + leading).ceil().max(1.0);
        let baseline = (leading / 2.0 + ascent).round();
        let stroke = m.stroke_size.round().max(1.0);
        let underline_y = (baseline - m.underline_offset).round().clamp(0.0, height - stroke);
        let strike_offset = if m.strikeout_offset > 0.0 { m.strikeout_offset } else { m.x_height / 2.0 };
        let strike_y = (baseline - strike_offset - stroke / 2.0).round().clamp(0.0, height - stroke);

        Ok(CellMetrics {
            width: width as u32,
            height: height as u32,
            baseline: baseline as i32,
            font_size,
            underline_y: underline_y as u32,
            stroke: stroke as u32,
            box_stroke: stroke as u32,
            strike_y: strike_y as u32,
        })
    }

    /// Sets [`CellMetrics::box_stroke`] to the thickness of the regular
    /// face's `─`, keeping the underline thickness if the font has none.
    fn measure_box_stroke(&mut self) {
        let font = self.fonts[self.faces[FontStyle::Regular as usize]].as_ref();
        let glyph = font.charmap().map('─');
        if glyph == 0 {
            return;
        }
        let mut scaler = self.scale.builder(font).size(self.metrics.font_size).hint(true).build();
        let Some(image) = Render::new(&[Source::Outline]).format(Format::Alpha).render(&mut scaler, glyph) else {
            return;
        };
        let p = image.placement;
        if p.width == 0 || p.height == 0 {
            return;
        }
        // total coverage of the middle column: the line thickness, also when
        // antialiasing spreads it over two partially covered rows
        let x = (p.width / 2) as usize;
        let ink: u32 = (0..p.height as usize).map(|y| u32::from(image.data[y * p.width as usize + x])).sum();
        let thickness = (ink + 127) / 255;
        if thickness > 0 {
            self.metrics.box_stroke = thickness.min(self.metrics.height / 4).max(1);
        }
    }

    /// Changes the font size, e.g. for a new output scale.
    pub fn set_font_size(&mut self, size: f32) -> Result<(), Error> {
        self.metrics = self.compute_metrics(size)?;
        self.measure_box_stroke();
        Ok(())
    }

    /// Font index and synthesis used to draw `ch` in `style`.
    fn face_for(&mut self, ch: char, style: FontStyle) -> (usize, Synthesis) {
        let styled = self.faces[style as usize];
        let synthesis = |font: &Font| font.attributes.synthesize(style.attributes());
        if self.fonts[styled].has_char(ch) {
            return (styled, synthesis(&self.fonts[styled]));
        }
        let regular = self.faces[FontStyle::Regular as usize];
        if self.fonts[regular].has_char(ch) {
            return (regular, synthesis(&self.fonts[regular]));
        }
        let font = match self.fallback_for.get(&ch) {
            Some(font) => *font,
            None => {
                let font = self.find_fallback(ch);
                self.fallback_for.insert(ch, font);
                font
            }
        };
        match font {
            Some(font) => (font, synthesis(&self.fonts[font])),
            // draw the .notdef glyph of the primary font
            None => (styled, Synthesis::default()),
        }
    }

    fn find_fallback(&mut self, ch: char) -> Option<usize> {
        // icons: other fonts put unrelated glyphs at the same code points
        // (old Mac encodings have `fi` at U+F001, Nerd Fonts a music note)
        if private_use(ch) {
            let db = &self.db;
            let nerd = self.nerd_faces.get_or_insert_with(|| nerd_faces(db)).clone();
            for id in nerd {
                if let Some(index) = load(&mut self.db, &mut self.fonts, &mut self.loaded, id)
                    && self.fonts[index].has_char(ch)
                {
                    return Some(index);
                }
            }
        }
        let candidates = self.fallbacks.get_or_insert_with(|| {
            let mut ids: Vec<fontdb::ID> = Vec::new();
            let families = FALLBACK_FAMILIES
                .iter()
                .map(|name| fontdb::Family::Name(name))
                .chain([fontdb::Family::SansSerif, fontdb::Family::Serif]);
            for family in families {
                let query = fontdb::Query { families: &[family], ..Default::default() };
                if let Some(id) = self.db.query(&query)
                    && !ids.contains(&id)
                {
                    ids.push(id);
                }
            }
            ids
        });
        let preferred = candidates.clone();
        for &id in &preferred {
            if let Some(index) = load(&mut self.db, &mut self.fonts, &mut self.loaded, id)
                && self.fonts[index].has_char(ch)
            {
                return Some(index);
            }
        }

        // coverage scan of every other face, like fontconfig's charset
        // matching: monospace, upright, regular weight faces first
        let db = &self.db;
        let all = self.all_faces.get_or_insert_with(|| {
            let mut faces: Vec<_> = db.faces().filter(|face| !preferred.contains(&face.id)).collect();
            faces.sort_by_key(|face| {
                (
                    !face.monospaced,
                    face.style != fontdb::Style::Normal,
                    face.weight.0.abs_diff(fontdb::Weight::NORMAL.0),
                )
            });
            faces.into_iter().map(|face| face.id).collect()
        });
        for &id in all.iter() {
            let covered = match self.loaded.get(&id) {
                Some(Some(index)) => self.fonts[*index].has_char(ch),
                Some(None) => false,
                // check the cmap from a temporary mapping, only keep the face if it matches
                None => db
                    .with_face_data(id, |data, index| {
                        FontRef::from_index(data, index as usize).is_some_and(|font| font.charmap().map(ch) != 0)
                    })
                    .unwrap_or(false),
            };
            if covered {
                return load(&mut self.db, &mut self.fonts, &mut self.loaded, id);
            }
        }
        None
    }

    /// Font for an emoji presentation sequence starting with `ch`: the
    /// first emoji font of the fallback list that has it.
    fn emoji_face(&mut self, ch: char) -> Option<usize> {
        for name in FALLBACK_FAMILIES.iter().filter(|name| name.contains("Emoji")) {
            let query = fontdb::Query { families: &[fontdb::Family::Name(name)], ..Default::default() };
            let Some(id) = self.db.query(&query) else { continue };
            if let Some(index) = load(&mut self.db, &mut self.fonts, &mut self.loaded, id)
                && self.fonts[index].has_char(ch)
            {
                return Some(index);
            }
        }
        None
    }

    /// Rasterizes the symbol of a cell (one character or a grapheme
    /// cluster) into a bitmap `cells` cells wide.
    pub fn rasterize(&mut self, text: &str, style: FontStyle, cells: u32) -> Raster {
        let m = self.metrics;
        let (width, height) = (m.width * cells, m.height);
        let mut chars = text.chars();
        let first = chars.next().unwrap_or(' ');
        let single = chars.next().is_none();
        if single && let Some(data) = crate::boxdraw::render(first, width, height, m.box_stroke) {
            return Raster { data, color: false };
        }

        // ZWJ sequences, flags and U+FE0F ask for the emoji presentation
        let emoji = !single
            && (text.contains(['\u{200D}', '\u{FE0F}']) || ('\u{1F1E6}'..='\u{1F1FF}').contains(&first));
        let (font_index, synthesis) = match emoji.then(|| self.emoji_face(first)).flatten() {
            Some(font) => (font, Synthesis::default()),
            None => self.face_for(first, style),
        };
        let font = self.fonts[font_index].as_ref();

        // glyphs with their pen positions; clusters are shaped so marks,
        // ligatures and sequences are positioned by the font
        let glyphs: Vec<(u16, f32, f32)> = if single {
            vec![(font.charmap().map(first), 0.0, 0.0)]
        } else {
            let mut shaper = self
                .shape
                .builder(font)
                .size(m.font_size)
                .variations(synthesis.variations().iter().copied())
                .build();
            shaper.add_str(text);
            let mut glyphs = Vec::new();
            let mut pen = 0.0;
            shaper.shape_with(|cluster| {
                for glyph in cluster.glyphs {
                    glyphs.push((glyph.id, pen + glyph.x, glyph.y));
                    pen += glyph.advance;
                }
            });
            glyphs
        };

        let mut scaler = self
            .scale
            .builder(font)
            .size(m.font_size)
            .hint(true)
            .variations(synthesis.variations().iter().copied())
            .build();
        let mut render = Render::new(&[
            Source::ColorOutline(0),
            Source::ColorBitmap(StrikeWith::BestFit),
            Source::Outline,
        ]);
        render.format(Format::Alpha);
        if synthesis.embolden() {
            render.embolden((m.font_size / 28.0).max(0.5));
        }
        if let Some(angle) = synthesis.skew() {
            render.transform(Some(Transform::skew(Angle::from_degrees(angle), Angle::ZERO)));
        }
        let images: Vec<_> = glyphs
            .iter()
            .filter_map(|&(id, x, y)| render.render(&mut scaler, id).map(|image| (image, x, y)))
            .collect();

        let color = images.iter().any(|(image, ..)| image.content == Content::Color);
        let bpp = if color { 4 } else { 1 };
        let mut data = vec![0u8; (width * height * bpp) as usize];
        for (image, x, y) in &images {
            let p = image.placement;
            let (x, y) = (x.round() as i32 + p.left, m.baseline - y.round() as i32 - p.top);
            match (color, image.content) {
                (true, Content::Color) if p.height > height || p.width > width => {
                    // bitmap emoji come in fixed sizes far larger than a cell
                    scale_into(&image.data, p.width, p.height, &mut data, width, height);
                }
                (true, Content::Color) => blit(&image.data, p.width, p.height, 4, &mut data, width, height, x, y),
                (false, _) => blit(&image.data, p.width, p.height, 1, &mut data, width, height, x, y),
                // monochrome parts of a color sequence have no color to draw with
                (true, _) => {}
            }
        }
        Raster { data, color }
    }
}

/// Loads face `id` into `fonts` once, memory mapping the font file.
/// Whether `ch` is in a Private Use Area, where Nerd Fonts keep their
/// icons.
fn private_use(ch: char) -> bool {
    matches!(ch as u32, 0xE000..=0xF8FF | 0xF0000..=0xFFFFD | 0x100000..=0x10FFFD)
}

/// How suitable a Nerd Font family is for a cell grid: the `Mono` variants
/// (icons one cell wide) first, the proportional `Propo` ones last.
fn nerd_rank(family: &str) -> u8 {
    // the variant is the last word: `DaddyTimeMono Nerd Font Mono`
    if family.ends_with("Nerd Font Mono") {
        0
    } else if family.ends_with("Propo") {
        2
    } else {
        1
    }
}

/// The installed Nerd Font faces, best suited first.
fn nerd_faces(db: &fontdb::Database) -> Vec<fontdb::ID> {
    let mut faces: Vec<_> = db
        .faces()
        .filter_map(|face| {
            let family = face.families.iter().find(|(name, _)| name.contains("Nerd Font"))?;
            Some((nerd_rank(&family.0), face.style != fontdb::Style::Normal, face.weight.0.abs_diff(fontdb::Weight::NORMAL.0), face.id))
        })
        .collect();
    faces.sort_by_key(|&(rank, italic, weight, _)| (rank, italic, weight));
    faces.into_iter().map(|(.., id)| id).collect()
}

fn load(
    db: &mut fontdb::Database,
    fonts: &mut Vec<Font>,
    loaded: &mut HashMap<fontdb::ID, Option<usize>>,
    id: fontdb::ID,
) -> Option<usize> {
    *loaded.entry(id).or_insert_with(|| {
        // SAFETY: font files are not expected to be modified while mapped,
        // the same assumption every application using fontdb makes.
        let (data, index) = unsafe { db.make_shared_face_data(id) }?;
        let font = Font::new(data, index)?;
        fonts.push(font);
        Some(fonts.len() - 1)
    })
}

/// Draws a `src_w * src_h` image into `dst` at `(x, y)`, clipping to the
/// destination. Coverage masks (`bpp == 1`) combine with `max`, RGBA images
/// are composited with straight alpha "over".
#[allow(clippy::too_many_arguments)]
fn blit(src: &[u8], src_w: u32, src_h: u32, bpp: usize, dst: &mut [u8], dst_w: u32, dst_h: u32, x: i32, y: i32) {
    for row in 0..src_h as i32 {
        let dy = y + row;
        if dy < 0 || dy >= dst_h as i32 {
            continue;
        }
        let x0 = x.max(0);
        let x1 = (x + src_w as i32).min(dst_w as i32);
        if x0 >= x1 {
            continue;
        }
        let sx = (x0 - x) as usize;
        let len = (x1 - x0) as usize;
        let s = (row as usize * src_w as usize + sx) * bpp;
        let d = (dy as usize * dst_w as usize + x0 as usize) * bpp;
        let (src, dst) = (&src[s..s + len * bpp], &mut dst[d..d + len * bpp]);
        if bpp == 1 {
            for (d, &s) in dst.iter_mut().zip(src) {
                *d = (*d).max(s);
            }
        } else {
            for (d, s) in dst.chunks_exact_mut(4).zip(src.chunks_exact(4)) {
                over(s, d);
            }
        }
    }
}

/// Composites the straight alpha RGBA pixel `src` over `dst`.
fn over(src: &[u8], dst: &mut [u8]) {
    let (sa, da) = (u32::from(src[3]), u32::from(dst[3]));
    if sa == 255 || da == 0 {
        dst.copy_from_slice(src);
        return;
    }
    // alpha in 0..=255 * 255
    let out_a = sa * 255 + da * (255 - sa);
    if out_a == 0 {
        return;
    }
    for c in 0..3 {
        let value = (u32::from(src[c]) * sa * 255 + u32::from(dst[c]) * da * (255 - sa)) / out_a;
        dst[c] = value as u8;
    }
    dst[3] = (out_a / 255) as u8;
}

/// Downscales an RGBA image with area averaging to fit `dst_w * dst_h`,
/// keeping its aspect ratio and centering it.
fn scale_into(src: &[u8], src_w: u32, src_h: u32, dst: &mut [u8], dst_w: u32, dst_h: u32) {
    let scale = (dst_w as f32 / src_w as f32).min(dst_h as f32 / src_h as f32);
    let out_w = ((src_w as f32 * scale).round() as u32).clamp(1, dst_w);
    let out_h = ((src_h as f32 * scale).round() as u32).clamp(1, dst_h);
    let off_x = (dst_w - out_w) / 2;
    let off_y = (dst_h - out_h) / 2;
    for oy in 0..out_h {
        let sy0 = oy * src_h / out_h;
        let sy1 = ((oy + 1) * src_h / out_h).max(sy0 + 1);
        for ox in 0..out_w {
            let sx0 = ox * src_w / out_w;
            let sx1 = ((ox + 1) * src_w / out_w).max(sx0 + 1);
            let mut sum = [0u32; 4];
            for sy in sy0..sy1 {
                for sx in sx0..sx1 {
                    let i = ((sy * src_w + sx) * 4) as usize;
                    for c in 0..4 {
                        sum[c] += u32::from(src[i + c]);
                    }
                }
            }
            let n = (sy1 - sy0) * (sx1 - sx0);
            let o = (((oy + off_y) * dst_w + ox + off_x) * 4) as usize;
            for c in 0..4 {
                dst[o + c] = (sum[c] / n) as u8;
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn nerd_fonts_for_private_use_icons() {
        assert!(private_use('\u{f001}') && private_use('\u{f0632}'));
        assert!(!private_use('a') && !private_use('♫'));
        assert!(nerd_rank("DaddyTimeMono Nerd Font Mono") < nerd_rank("DaddyTimeMono Nerd Font"));
        assert!(nerd_rank("DaddyTimeMono Nerd Font") < nerd_rank("DaddyTimeMono Nerd Font Propo"));
        assert_eq!(nerd_rank("Symbols Nerd Font Mono"), 0);
    }

    #[test]
    fn blit_clips() {
        let src = [1u8, 2, 3, 4];
        let mut dst = [0u8; 9];
        blit(&src, 2, 2, 1, &mut dst, 3, 3, 2, -1);
        assert_eq!(dst, [0, 0, 3, 0, 0, 0, 0, 0, 0]);
        // masks combine with max
        blit(&[1, 9], 2, 1, 1, &mut dst, 3, 3, 1, 0);
        assert_eq!(&dst[..3], [0, 1, 9]);
    }

    #[test]
    fn over_composites_straight_alpha() {
        let mut dst = [0, 0, 255, 255];
        over(&[255, 0, 0, 255], &mut dst);
        assert_eq!(dst, [255, 0, 0, 255]);
        let mut dst = [0, 0, 255, 255];
        over(&[255, 0, 0, 0], &mut dst);
        assert_eq!(dst, [0, 0, 255, 255]);
        let mut dst = [0, 0, 0, 0];
        over(&[10, 20, 30, 128], &mut dst);
        assert_eq!(dst, [10, 20, 30, 128]);
    }

    #[test]
    fn scale_into_averages() {
        // 2x2 image of opaque white and transparent black, scaled to 1x1
        let src = [255, 255, 255, 255, 0, 0, 0, 0, 255, 255, 255, 255, 0, 0, 0, 0];
        let mut dst = [0u8; 4];
        scale_into(&src, 2, 2, &mut dst, 1, 1);
        assert_eq!(dst, [127, 127, 127, 127]);
    }
}

#[cfg(test)]
mod system_font_tests {
    #[test]
    #[ignore = "depends on the installed fonts"]
    fn print_metrics() {
        for size in [12.0, 17.0, 18.0, 24.0, 34.0] {
            let set = super::FontSet::new(&crate::WindowBuilder::new().set_font_size(size)).unwrap();
            println!("{size}px: {:?}", set.metrics);
        }
    }
}
