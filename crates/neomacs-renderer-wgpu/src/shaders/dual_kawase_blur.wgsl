// Dual Kawase Gaussian-equivalent blur pyramid passes
// (Marius Bjørge / ARM, SIGGRAPH 2015 "Bandwidth-Efficient Rendering").
//
// - `fs_downsample`: 5-tap bilinear pyramid downsample (1/2 res per pass)
// - `fs_upsample`: 8-tap diamond bilinear pyramid upsample (2x res per pass)
//
// `kawase.halfpixel` is `0.5 / dst_size` (matching Bjørge's SIGGRAPH 2015
// specification so upsample diagonal taps remain inside 0.5 source texels and
// always weight the center texel without hollow diamond rings). Hardware
// `ClampToEdge` linear sampling clamps borders cleanly with zero black fringes.

struct KawasePassUniforms {
    halfpixel: vec2<f32>,
    offset: f32,
    _pad: f32,
}

@group(0) @binding(0)
var src_texture: texture_2d<f32>;

@group(0) @binding(1)
var src_sampler: sampler;

@group(1) @binding(0)
var<uniform> kawase: KawasePassUniforms;

struct FullscreenOut {
    @builtin(position) clip_position: vec4<f32>,
    @location(0) uv: vec2<f32>,
}

// Fullscreen triangle covering NDC [-1, 1] x [-1, 1] with zero vertex buffers.
@vertex
fn vs_fullscreen(@builtin(vertex_index) vid: u32) -> FullscreenOut {
    var out: FullscreenOut;
    let x = f32(i32(vid & 1u) * 4 - 1);
    let y = f32(i32(vid >> 1u) * 4 - 1);
    out.clip_position = vec4<f32>(x, y, 0.0, 1.0);
    // Flip Y so UV (0, 0) is top-left in wgpu texture coordinates.
    out.uv = vec2<f32>((x + 1.0) * 0.5, (1.0 - y) * 0.5);
    return out;
}

// Dual Kawase 5-tap bilinear downsample (center weight 4, 4 diagonal taps weight 1).
@fragment
fn fs_downsample(in: FullscreenOut) -> @location(0) vec4<f32> {
    let hp = kawase.halfpixel * kawase.offset;
    let uv = in.uv;

    var sum = textureSample(src_texture, src_sampler, uv) * 4.0;
    sum += textureSample(src_texture, src_sampler, uv - hp);
    sum += textureSample(src_texture, src_sampler, uv + hp);
    sum += textureSample(src_texture, src_sampler, uv + vec2<f32>(hp.x, -hp.y));
    sum += textureSample(src_texture, src_sampler, uv - vec2<f32>(hp.x, -hp.y));
    return sum * (1.0 / 8.0);
}

// Dual Kawase 8-tap diamond bilinear upsample (4 cardinal weight 1, 4 diagonal weight 2).
@fragment
fn fs_upsample(in: FullscreenOut) -> @location(0) vec4<f32> {
    let hp = kawase.halfpixel * kawase.offset;
    let uv = in.uv;

    var sum = textureSample(src_texture, src_sampler, uv + vec2<f32>(-hp.x * 2.0, 0.0));
    sum += textureSample(src_texture, src_sampler, uv + vec2<f32>(hp.x * 2.0, 0.0));
    sum += textureSample(src_texture, src_sampler, uv + vec2<f32>(0.0, hp.y * 2.0));
    sum += textureSample(src_texture, src_sampler, uv + vec2<f32>(0.0, -hp.y * 2.0));

    sum += textureSample(src_texture, src_sampler, uv + vec2<f32>(-hp.x, hp.y)) * 2.0;
    sum += textureSample(src_texture, src_sampler, uv + vec2<f32>(hp.x, hp.y)) * 2.0;
    sum += textureSample(src_texture, src_sampler, uv + vec2<f32>(-hp.x, -hp.y)) * 2.0;
    sum += textureSample(src_texture, src_sampler, uv + vec2<f32>(hp.x, -hp.y)) * 2.0;

    return sum * (1.0 / 12.0);
}
