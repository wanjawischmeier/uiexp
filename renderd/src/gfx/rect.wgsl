struct Globals {
    res: vec2<f32>,
    pad: vec2<f32>,
}
@group(0) @binding(0) var<uniform> g: Globals;

struct VsIn {
    @builtin(vertex_index) vi: u32,
    @location(0) rect: vec4<f32>,
    @location(1) color: vec4<f32>,
    @location(2) shape: vec2<f32>,
    @location(3) border_color: vec4<f32>,
    @location(4) clip: vec4<f32>, // min x, min y, max x, max y
}
struct VsOut {
    @builtin(position) pos: vec4<f32>,
    @location(0) color: vec4<f32>,
    @location(1) local: vec2<f32>,
    @location(2) size: vec2<f32>,
    @location(3) shape: vec2<f32>,
    @location(4) border_color: vec4<f32>,
}

@vertex
fn vs(v: VsIn) -> VsOut {
    var corners = array<vec2<f32>, 6>(
        vec2<f32>(0.0, 0.0), vec2<f32>(1.0, 0.0), vec2<f32>(0.0, 1.0),
        vec2<f32>(0.0, 1.0), vec2<f32>(1.0, 0.0), vec2<f32>(1.0, 1.0),
    );
    let c = corners[v.vi];
    // clipping shrinks the quad; `local` still refers to the whole rect
    let p = clamp(v.rect.xy + c * v.rect.zw, v.clip.xy, v.clip.zw);
    var o: VsOut;
    o.pos = vec4<f32>(p.x / g.res.x * 2.0 - 1.0, 1.0 - p.y / g.res.y * 2.0, 0.0, 1.0);
    o.color = v.color;
    o.local = (p - v.rect.xy) / max(v.rect.zw, vec2<f32>(1e-6));
    o.size = v.rect.zw;
    o.shape = v.shape;
    o.border_color = v.border_color;
    return o;
}

@fragment
fn fs(v: VsOut) -> @location(0) vec4<f32> {
    let half_size = v.size * 0.5;
    let radius = clamp(v.shape.x, 0.0, min(half_size.x, half_size.y));
    let p = (v.local - vec2<f32>(0.5, 0.5)) * v.size;
    let q = abs(p) - half_size + vec2<f32>(radius, radius);
    let distance = length(max(q, vec2<f32>(0.0))) + min(max(q.x, q.y), 0.0) - radius;
    let aa = max(fwidth(distance), 0.001);
    let outer = 1.0 - smoothstep(-aa, aa, distance);
    let inner_distance = distance + v.shape.y;
    let inner = 1.0 - smoothstep(-aa, aa, inner_distance);
    let fill_weight = select(inner, 1.0, v.shape.y <= 0.0);
    let fill = v.color * fill_weight;
    let border = v.border_color * max(outer - inner, 0.0);
    return fill + border;
}
