// Every instance is a quad: a rounded rect with a border, or a glyph. The layout of `Entry`
// and of the instance fields is in instance.rs.

struct Globals {
    res: vec2<f32>,   // of the surface, logical px
    texel: vec2<f32>, // size of an atlas texel, in uv
}
struct Entry {
    clip: vec4<f32>,   // min x, min y, max x, max y
    offset: vec2<f32>, // added to the instance's position
    pad: vec2<f32>,
}
@group(0) @binding(0) var<uniform> g: Globals;
@group(0) @binding(1) var atlas: texture_2d_array<f32>;
@group(0) @binding(2) var samp: sampler;
// Of one window. The first is where the window is on the surface, the others are relative to it.
@group(1) @binding(0) var<storage, read> entries: array<Entry>;

const ENTRY_MASK: u32 = 0xfffffu;
const LAYER_SHIFT: u32 = 20u;
const LAYER_MASK: u32 = 0x7ffu;
const GLYPH: u32 = 0x80000000u;

struct VsIn {
    @builtin(vertex_index) vi: u32,
    @location(0) rect: vec4<f32>,
    @location(1) color: vec4<f32>,
    @location(2) extra: vec2<u32>,
    @location(3) refs: u32,
}
struct VsOut {
    @builtin(position) pos: vec4<f32>,
    @location(0) local: vec2<f32>, // from the top left of the whole quad, px
    @location(1) uv: vec2<f32>,
    @location(2) @interpolate(flat) color: vec4<f32>,
    @location(3) @interpolate(flat) border_color: vec4<f32>,
    @location(4) @interpolate(flat) size: vec2<f32>,
    @location(5) @interpolate(flat) shape: vec2<f32>, // radius, border width
    @location(6) @interpolate(flat) layer: i32,       // of the atlas, -1 for a rect
}

// The two 16 bit halves of a word, low one first.
fn halves(v: u32) -> vec2<f32> {
    return vec2<f32>(f32(v & 0xffffu), f32(v >> 16u));
}

@vertex
fn vs(v: VsIn) -> VsOut {
    var corners = array<vec2<f32>, 6>(
        vec2<f32>(0.0, 0.0), vec2<f32>(1.0, 0.0), vec2<f32>(0.0, 1.0),
        vec2<f32>(0.0, 1.0), vec2<f32>(1.0, 0.0), vec2<f32>(1.0, 1.0),
    );
    let window = entries[0];
    let entry = entries[v.refs & ENTRY_MASK];
    let origin = v.rect.xy + entry.offset + window.offset;
    let low = max(entry.clip.xy + window.offset, window.clip.xy);
    let high = max(min(entry.clip.zw + window.offset, window.clip.zw), low);
    // clipping shrinks the quad; `local` still refers to the whole one
    let p = clamp(origin + corners[v.vi] * v.rect.zw, low, high);
    var o: VsOut;
    o.pos = vec4<f32>(p.x / g.res.x * 2.0 - 1.0, 1.0 - p.y / g.res.y * 2.0, 0.0, 1.0);
    o.local = p - origin;
    o.color = v.color;
    o.size = v.rect.zw;
    if (v.refs & GLYPH) != 0u {
        let at = o.local / max(v.rect.zw, vec2<f32>(1e-6));
        o.uv = mix(halves(v.extra.x), halves(v.extra.y), at) * g.texel;
        o.layer = i32((v.refs >> LAYER_SHIFT) & LAYER_MASK);
    } else {
        o.border_color = unpack4x8unorm(v.extra.x);
        o.shape = halves(v.extra.y) / 16.0;
        o.layer = -1;
    }
    return o;
}

@fragment
fn fs(v: VsOut) -> @location(0) vec4<f32> {
    let half_size = v.size * 0.5;
    let radius = min(v.shape.x, min(half_size.x, half_size.y));
    let q = abs(v.local - half_size) - half_size + vec2<f32>(radius, radius);
    let distance = length(max(q, vec2<f32>(0.0))) + min(max(q.x, q.y), 0.0) - radius;
    // derivatives are only allowed before the flow depends on the instance
    let aa = max(fwidth(distance), 0.001);
    if v.layer >= 0 {
        let coverage = textureSampleLevel(atlas, samp, v.uv, v.layer, 0.0).r;
        return vec4<f32>(v.color.rgb, v.color.a * coverage);
    }
    let outer = 1.0 - smoothstep(-aa, aa, distance);
    let inner = 1.0 - smoothstep(-aa, aa, distance + v.shape.y);
    if v.shape.y <= 0.0 {
        // only round corners are smoothed: neighbours share their straight edges
        let inside = select(clamp(0.5 - distance / aa, 0.0, 1.0), 1.0, v.shape.x <= 0.0);
        return vec4<f32>(v.color.rgb, v.color.a * inside);
    }
    let fill = v.color * inner;
    let border = v.border_color * max(outer - inner, 0.0);
    return fill + border;
}
