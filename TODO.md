# 🚀 TODOs

## Replace glyphon with in-house glyph rendering

Target stack: `fontdb` (font discovery) + `swash` (rasterization, hinting,
color emoji, synthetic bold / italic) + `wgpu`.

### 1. Clean up first
- [ ] Remove unused dependencies: `ab_glyph`, `tempfile`
- [ ] Remove stale CPU backend references (`init_cpu`, `CpuWindow`) from `lib.rs`, `events.rs` docs and the `bar` / `menu` examples
- [ ] Check that `cargo build --examples` and `cargo test --doc` pass before starting
- [ ] Add `swash = "0.2"` (0.2.6 is already in `Cargo.lock` through glyphon)

### 2. Font loading
- [ ] Load the font bytes with `fontdb` and keep them alive yourself (`Arc<[u8]>` + face index). `swash::FontRef` only borrows the data
- [ ] Write a small `Font` struct holding `data`, `offset` and `key` (`swash::CacheKey`), with a `as_ref() -> FontRef` method, as recommended in the swash docs
- [ ] Load bold, italic and bold-italic faces with `fontdb::Query` (`Weight::BOLD`, `Style::Italic`). If one is missing, use the regular face and synthesize it (step 7)
- [ ] Load a few fallback fonts (CJK, symbols, emoji) for characters missing from the main font
- [ ] Write a `pick_font(ch, style)` helper returning the first face where `font.charmap().map(ch) != 0`
- [ ] Replace `WindowBuilder::get_font` (fontdue) with the new loader and drop `fontdue` from `Cargo.toml`

### 3. Cell metrics
- [ ] Compute `cell_width` from the advance of `'M'`: `font.glyph_metrics(&[]).scale(size).advance_width(glyph_id)`, replacing `measure_advance`
- [ ] Compute `cell_height` and the baseline from `font.metrics(&[]).scale(size)` (`ascent`, `descent`, `leading`)
- [ ] Round both to whole pixels so cells don't drift or leave seams

### 4. Glyph rasterization and atlas
- [ ] Create one `swash::scale::ScaleContext` and keep it in the renderer (it caches scalers, don't recreate it per glyph)
- [ ] Build a scaler per font / size: `context.builder(font).size(size).hint(true).build()`
- [ ] Render with `Render::new(&[Source::ColorOutline(0), Source::ColorBitmap(StrikeWith::BestFit), Source::Outline])`, so emoji come out in color and everything else as a mask
- [ ] Handle both `image.content` types: `Content::Mask` (1 byte per pixel coverage) and `Content::Color` (RGBA)
- [ ] Create an `Rgba8Unorm` atlas texture split into fixed-size slots of `cell_width × cell_height` (masks are stored in the alpha channel, color glyphs as is)
- [ ] Add a `HashMap<(glyph_id, font_key, Style), SlotIndex>` cache
- [ ] On a cache miss: render the glyph → place the bitmap in the slot using `image.placement.left` / `top` and the baseline → `queue.write_texture` only that slot
- [ ] Evict least-recently-used slots when the atlas is full (or grow the texture)
- [ ] Clear the cache when the font size changes

### 5. Grid data
- [ ] Replace `ch_buffer: Vec<glyphon::Buffer>` with a plain `Vec<CellData>` (char, style, fg, bg)
- [ ] Make `set_ch` only store data; no shaping or allocation per cell
- [ ] Remove the `FontSystem` parameter from `set_ch` and `set_cell`

### 6. Shader and pipeline
- [ ] Define a per-instance struct: `cell position`, `atlas slot`, `fg`, `bg`, `flags` (derive `bytemuck::Pod`)
- [ ] Write the WGSL: vertex shader expands a unit quad per instance, fragment shader does `mix(bg, fg, texel.a)` for masks and blends `texel` over `bg` when the color flag is set
- [ ] Add a bind group for the atlas texture + sampler (nearest filtering) and a uniform with the window size
- [ ] Replace `render_background` + `render_text` with a single `draw(0..6, 0..cols*rows)`
- [ ] Keep premultiplied alpha behaviour consistent with the current fix (`bg_alpha` / `fg_alpha`)

### 7. Modifiers
- [ ] Bold / italic: select the matching face from step 2
- [ ] Missing bold / italic faces: use `font.attributes().synthesize(requested)` and apply `Render::embolden(strength)` / `.transform(Some(Transform::skew(..)))`
- [ ] Include the style in the atlas cache key so synthesized glyphs are cached separately
- [ ] Underline / crossed out: draw as extra lines in the shader or as a flag in the instance data
- [ ] Wide characters and emoji: let a glyph span two slots / cells

### 8. Remove glyphon
- [ ] Drop `glyphon` from `Cargo.toml`
- [ ] Remove `TextRenderPrepareError` / `TextRenderError` from `error.rs`
- [ ] Remove `From<RaclettuiColor> for glyphon::Color` from `colors.rs`
- [ ] Remove `get_font_system` from `builder.rs`
- [ ] Check `cargo tree` no longer pulls in `cosmic-text` / `etagere` / `fontdue`
- [ ] Run all examples and compare against `assets/demo.png`

## Optimisations

### Rendering
- [ ] Skip rendering when nothing changed: add a `dirty` flag set by `draw`, `set_cell`, `clear` and resize
- [ ] When not dirty, don't commit or request a frame callback; wait for input or a ~16 ms timeout instead (`prepare_read` + `poll` on the connection fd)
- [ ] Keep a persistent instance buffer and update it with `queue.write_buffer` instead of `create_buffer_init` every frame
- [ ] Only upload the instances of changed cells (track dirty ranges)
- [ ] Skip text sampling for space characters (flag in instance data)
- [ ] Pre-rasterize printable ASCII into the atlas at startup

### Events
- [ ] `WindowEventQueue::drain`: use `std::mem::take` instead of `drain(..).collect()`
- [ ] Coalesce consecutive pointer `Motion` events between frames

### Other
- [ ] Client side key repeat using `wl_keyboard.repeat_info`
- [ ] HiDPI / fractional scale support (rasterize glyphs at the scaled size)
- [ ] Draw a cursor at the position set by `Frame::set_cursor_position`
- [ ] Grapheme cluster handling for the backend (combining marks; would need `rustybuzz`)
- [ ] Popup window widget
- [ ] Vulkan backend libraries in nix
