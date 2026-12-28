struct Globals { res: vec2<f32>, pad: vec2<f32> }
@group(0) @binding(0) var<uniform> g: Globals;
@group(0) @binding(1) var atlas: texture_2d<f32>;
@group(0) @binding(2) var samp: sampler;

struct VsIn {
    @builtin(vertex_index) vi: u32,
    @location(0) rect: vec4<f32>,
    @location(1) uv: vec4<f32>,
    @location(2) color: vec4<f32>,
    @location(3) clip: vec4<f32>, // min x, min y, max x, max y
}
struct VsOut {
    @builtin(position) pos: vec4<f32>,
    @location(0) uv: vec2<f32>,
    @location(1) color: vec4<f32>,
}

@vertex
fn vs(v: VsIn) -> VsOut {
    var corners = array<vec2<f32>, 6>(
        vec2<f32>(0.0, 0.0), vec2<f32>(1.0, 0.0), vec2<f32>(0.0, 1.0),
        vec2<f32>(0.0, 1.0), vec2<f32>(1.0, 0.0), vec2<f32>(1.0, 1.0),
    );
    let c = corners[v.vi];
    let p = clamp(v.rect.xy + c * v.rect.zw, v.clip.xy, v.clip.zw);
    var o: VsOut;
    o.pos = vec4<f32>(p.x / g.res.x * 2.0 - 1.0, 1.0 - p.y / g.res.y * 2.0, 0.0, 1.0);
    o.uv = mix(v.uv.xy, v.uv.zw, (p - v.rect.xy) / max(v.rect.zw, vec2<f32>(1e-6)));
    o.color = v.color;
    return o;
}

@fragment
fn fs(v: VsOut) -> @location(0) vec4<f32> {
    let a = textureSample(atlas, samp, v.uv).r;
    return vec4<f32>(v.color.rgb, v.color.a * a);
}
