// Cell grid shader: one instanced quad per cell, drawn in a single call.
//
// Instances only carry the packed glyph word and the two colors (12 bytes),
// the cell position is derived from the instance index. Glyphs are read
// with integer texel fetches from cell sized atlas slots, so there is no
// sampler and no filtering. Image tiles are read the same way from the
// image atlas, already premultiplied. Colors are sRGB encoded and the output is
// premultiplied alpha, which is what Wayland compositors expect.

struct Uniforms {
    // surface size in pixels
    viewport: vec2<f32>,
    // cell size in pixels
    cell_size: vec2<f32>,
    cols: u32,
    // instance index of the cursor cell, 0xffffffff when hidden
    cursor: u32,
    // atlas slots per texture row
    slots_per_row: u32,
    // image atlas slots per texture row
    image_slots_per_row: u32,
    // underline y, strikethrough y, line thickness (pixels, cell local),
    // inverse text gamma
    lines: vec4<f32>,
}

@group(0) @binding(0) var<uniform> u: Uniforms;
@group(0) @binding(1) var mask_atlas: texture_2d<f32>;
@group(0) @binding(2) var color_atlas: texture_2d<f32>;
@group(0) @binding(3) var image_atlas: texture_2d<f32>;

const SLOT_MASK: u32 = 0x7fffffu;
const GLYPH_COLOR: u32 = 0x800000u;
const UNDERLINE: u32 = 0x1000000u;
const STRIKETHROUGH: u32 = 0x2000000u;
const IMAGE: u32 = 0x4000000u;

struct VertexOutput {
    @builtin(position) position: vec4<f32>,
    // straight alpha foreground
    @location(0) @interpolate(flat) fg: vec4<f32>,
    // premultiplied background
    @location(1) @interpolate(flat) bg: vec4<f32>,
    // texel origin of the glyph slot
    @location(2) @interpolate(flat) slot_origin: vec2<u32>,
    @location(3) @interpolate(flat) glyph: u32,
}

@vertex
fn vs_main(
    @builtin(vertex_index) vertex: u32,
    @builtin(instance_index) instance: u32,
    @location(0) glyph: u32,
    @location(1) fg_packed: u32,
    @location(2) bg_packed: u32,
) -> VertexOutput {
    // triangle strip corners: (0,0) (1,0) (0,1) (1,1)
    let corner = vec2<f32>(f32(vertex & 1u), f32(vertex >> 1u));
    let cell = vec2<f32>(f32(instance % u.cols), f32(instance / u.cols));
    let pixel = (cell + corner) * u.cell_size;

    var fg = unpack4x8unorm(fg_packed);
    var bg = unpack4x8unorm(bg_packed);
    if instance == u.cursor {
        // block cursor: swap the colors
        let tmp = fg;
        fg = bg;
        bg = tmp;
    }

    let slot = glyph & SLOT_MASK;
    let cell_px = vec2<u32>(u.cell_size);

    var out: VertexOutput;
    out.position = vec4<f32>(pixel.x / u.viewport.x * 2.0 - 1.0, 1.0 - pixel.y / u.viewport.y * 2.0, 0.0, 1.0);
    out.fg = fg;
    out.bg = vec4<f32>(bg.rgb * bg.a, bg.a);
    let slots_per_row = select(u.slots_per_row, u.image_slots_per_row, (glyph & IMAGE) != 0u);
    out.slot_origin = vec2<u32>(slot % slots_per_row, slot / slots_per_row) * cell_px;
    out.glyph = glyph;
    return out;
}

// premultiplied `src` over premultiplied `dst`
fn over(src: vec4<f32>, dst: vec4<f32>) -> vec4<f32> {
    return src + dst * (1.0 - src.a);
}

@fragment
fn fs_main(in: VertexOutput) -> @location(0) vec4<f32> {
    var color = in.bg;
    // pixel position inside the cell
    let local = vec2<u32>(in.position.xy) % vec2<u32>(u.cell_size);

    if (in.glyph & IMAGE) != 0u {
        // premultiplied tile, shown texel for texel
        color = over(textureLoad(image_atlas, in.slot_origin + local, 0), color);
    } else if (in.glyph & GLYPH_COLOR) != 0u {
        let texel = textureLoad(color_atlas, in.slot_origin + local, 0);
        let a = texel.a * in.fg.a;
        color = over(vec4<f32>(texel.rgb * a, a), color);
    } else if (in.glyph & SLOT_MASK) != 0u {
        let raw = textureLoad(mask_atlas, in.slot_origin + local, 0).r;
        // pow(0, y) is undefined in WGSL
        let coverage = select(pow(raw, u.lines.w), 0.0, raw <= 0.0) * in.fg.a;
        color = over(vec4<f32>(in.fg.rgb * coverage, coverage), color);
    }

    if (in.glyph & (UNDERLINE | STRIKETHROUGH)) != 0u {
        let y = f32(local.y);
        let thickness = u.lines.z;
        let underline = (in.glyph & UNDERLINE) != 0u && y >= u.lines.x && y < u.lines.x + thickness;
        let strike = (in.glyph & STRIKETHROUGH) != 0u && y >= u.lines.y && y < u.lines.y + thickness;
        if underline || strike {
            color = over(vec4<f32>(in.fg.rgb * in.fg.a, in.fg.a), color);
        }
    }
    return color;
}
