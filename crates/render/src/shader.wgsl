// Quads in pixels from the viewport's top-left corner, drawn as triangle
// strips of four vertices per instance.

struct Globals {
    // The viewport's top-left corner in the target's pixels.
    origin: vec2<f32>,
    target_size: vec2<f32>,
    cell: vec2<f32>,
}

@group(0) @binding(0) var<uniform> globals: Globals;
@group(0) @binding(1) var atlas: texture_2d<f32>;
// A grid's cell backgrounds, one texel per cell, premultiplied.
@group(1) @binding(0) var cells: texture_2d<f32>;

fn corner(vertex: u32) -> vec2<f32> {
    return vec2<f32>(f32(vertex & 1u), f32((vertex >> 1u) & 1u));
}

fn clip_position(px: vec2<f32>) -> vec4<f32> {
    let ndc = (globals.origin + px) / globals.target_size * 2.0 - 1.0;
    return vec4<f32>(ndc.x, -ndc.y, 0.0, 1.0);
}

struct Background {
    @builtin(position) position: vec4<f32>,
    @location(0) @interpolate(flat) origin: vec2<f32>,
    @location(1) @interpolate(flat) size: vec2<i32>,
    @location(2) @interpolate(flat) pad: vec4<f32>,
    @location(3) @interpolate(flat) extend: u32,
}

// A pane's rectangle `rect` (x, y, width, height), whose grid has its cell
// (0, 0) at `origin` and `size` columns and rows.
@vertex
fn vs_background(
    @builtin(vertex_index) vertex: u32,
    @location(0) rect: vec4<f32>,
    @location(1) origin: vec2<f32>,
    @location(2) size: vec2<u32>,
    @location(3) pad: vec4<f32>,
    @location(4) extend: u32,
) -> Background {
    var out: Background;
    out.position = clip_position(rect.xy + corner(vertex) * rect.zw);
    out.origin = origin;
    out.size = vec2<i32>(size);
    out.pad = pad;
    out.extend = extend;
    return out;
}

// The background of the cell under the pixel, or the padding's around the
// cells, except on the sides whose padding takes the nearest cell's: 1 left,
// 2 right, 4 up, 8 down (ghostty's cell_bg).
@fragment
fn fs_background(in: Background) -> @location(0) vec4<f32> {
    let px = in.position.xy - globals.origin;
    var cell = vec2<i32>(floor((px - in.origin) / globals.cell));
    var pad = false;
    if cell.x < 0 {
        if (in.extend & 1u) != 0u { cell.x = 0; } else { pad = true; }
    } else if cell.x >= in.size.x {
        if (in.extend & 2u) != 0u { cell.x = in.size.x - 1; } else { pad = true; }
    }
    if cell.y < 0 {
        if (in.extend & 4u) != 0u { cell.y = 0; } else { pad = true; }
    } else if cell.y >= in.size.y {
        if (in.extend & 8u) != 0u { cell.y = in.size.y - 1; } else { pad = true; }
    }
    if pad {
        return in.pad;
    }
    return textureLoad(cells, cell, 0);
}

struct Quad {
    @builtin(position) position: vec4<f32>,
    // Atlas texels, which pixel centers hit at their centers.
    @location(0) uv: vec2<f32>,
    @location(1) @interpolate(flat) color: vec4<f32>,
    @location(2) @interpolate(flat) flags: u32,
}

@vertex
fn vs_quad(
    @builtin(vertex_index) vertex: u32,
    @location(0) pos: vec2<i32>,
    @location(1) size: vec2<u32>,
    @location(2) uv: vec2<u32>,
    @location(3) color: vec4<f32>,
    @location(4) flags: u32,
) -> Quad {
    let offset = corner(vertex) * vec2<f32>(size);
    var out: Quad;
    out.position = clip_position(vec2<f32>(pos) + offset);
    out.uv = vec2<f32>(uv) + offset;
    out.color = color;
    out.flags = flags;
    return out;
}

// Flags: 1 a colored glyph (premultiplied RGBA), 2 a rectangle in `color`;
// otherwise a glyph's coverage in `color`. Colors have straight alpha.
@fragment
fn fs_quad(in: Quad) -> @location(0) vec4<f32> {
    if (in.flags & 2u) != 0u {
        return vec4<f32>(in.color.rgb * in.color.a, in.color.a);
    }
    let texel = textureLoad(atlas, vec2<i32>(floor(in.uv)), 0);
    if (in.flags & 1u) != 0u {
        return texel;
    }
    let a = texel.a * in.color.a;
    return vec4<f32>(in.color.rgb * a, a);
}
