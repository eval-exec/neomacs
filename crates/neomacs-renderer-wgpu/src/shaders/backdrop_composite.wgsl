// Frosted-glass backdrop composite shader:
// anti-aliased rounded-rect SDF clip + premultiplied-alpha-preserving
// linear-light saturation + theme-aware tint + optional 1px specular glass
// hairline + interleaved-gradient anti-banding dither.

struct BackdropCompositeUniforms {
    surface_size: vec2<f32>,
    corner_radius: f32,
    opacity: f32,
    // Target rectangle in physical pixels: (x, y, width, height)
    rect: vec4<f32>,
    // Linear RGB tint + blend alpha
    tint: vec4<f32>,
    saturation: f32,
    noise_opacity: f32,
    // Optional specular glass border highlight opacity (used for mode-line glass).
    glass_edge_opacity: f32,
    _pad: f32,
}

@group(0) @binding(0)
var blurred_texture: texture_2d<f32>;

@group(0) @binding(1)
var sharp_texture: texture_2d<f32>;

@group(0) @binding(2)
var tex_sampler: sampler;

@group(1) @binding(0)
var<uniform> composite: BackdropCompositeUniforms;

struct CompositeOut {
    @builtin(position) clip_position: vec4<f32>,
    @location(0) uv: vec2<f32>,
    @location(1) local_px: vec2<f32>,
}

// Quad covering `composite.rect` in physical pixels with zero vertex buffers.
@vertex
fn vs_composite_rect(@builtin(vertex_index) vid: u32) -> CompositeOut {
    var corners = array<vec2<f32>, 6>(
        vec2<f32>(0.0, 0.0),
        vec2<f32>(1.0, 0.0),
        vec2<f32>(0.0, 1.0),
        vec2<f32>(1.0, 0.0),
        vec2<f32>(1.0, 1.0),
        vec2<f32>(0.0, 1.0),
    );
    let corner = corners[vid];
    let local_px = corner * composite.rect.zw;
    let pixel_pos = composite.rect.xy + local_px;
    let uv = pixel_pos / max(composite.surface_size, vec2<f32>(1.0));
    let ndc_x = uv.x * 2.0 - 1.0;
    let ndc_y = 1.0 - uv.y * 2.0;

    var out: CompositeOut;
    out.clip_position = vec4<f32>(ndc_x, ndc_y, 0.0, 1.0);
    out.uv = uv;
    out.local_px = local_px;
    return out;
}

// Signed distance to a centered rounded box (negative inside, positive outside).
fn rounded_box_sdf(p: vec2<f32>, half_size: vec2<f32>, radius: f32) -> f32 {
    let clamped_r = min(radius, min(half_size.x, half_size.y));
    let q = abs(p) - (half_size - vec2<f32>(clamped_r));
    return length(max(q, vec2<f32>(0.0))) + min(max(q.x, q.y), 0.0) - clamped_r;
}

// Jorge Jimenez's interleaved gradient noise (deterministic, zero-texture dither).
fn interleaved_gradient_noise(pixel: vec2<f32>) -> f32 {
    let magic = vec3<f32>(0.06711056, 0.00583715, 52.9829189);
    return fract(magic.z * fract(dot(pixel, magic.xy)));
}

@fragment
fn fs_composite_backdrop(in: CompositeOut) -> @location(0) vec4<f32> {
    let half_size = composite.rect.zw * 0.5;
    let centered = in.local_px - half_size;
    let dist = rounded_box_sdf(centered, half_size, composite.corner_radius);
    let coverage = smoothstep(0.5, -0.5, dist);
    if coverage <= 0.001 {
        discard;
    }

    let uv = clamp(in.uv, vec2<f32>(0.0), vec2<f32>(1.0));
    let blurred = textureSample(blurred_texture, tex_sampler, uv);
    let sharp = textureSample(sharp_texture, tex_sampler, uv);

    // Unpremultiply blurred backdrop for accurate saturation & tint in linear light.
    let blurred_a = clamp(blurred.a, 0.0, 1.0);
    let straight_rgb = select(vec3<f32>(0.0), blurred.rgb / max(blurred_a, 1e-5), blurred_a > 1e-5);

    // Perceptual Rec.709 saturation boost in linear light.
    let luma = dot(straight_rgb, vec3<f32>(0.2126, 0.7152, 0.0722));
    let saturated = max(mix(vec3<f32>(luma), straight_rgb, composite.saturation), vec3<f32>(0.0));

    // Premultiplied source-over composition of straight tint over saturated backdrop,
    // preserving translucent window alpha (`alpha-background < 100`) cleanly.
    let tint_a = clamp(composite.tint.a, 0.0, 1.0);
    var glass_a = clamp(blurred_a + tint_a * (1.0 - blurred_a), 0.0, 1.0);
    var glass_premul = saturated * (blurred_a * (1.0 - tint_a)) + composite.tint.rgb * tint_a;

    // Optional crisp 1px top specular highlight and 1px bottom bevel for frosted glass bars.
    if composite.glass_edge_opacity > 0.0 {
        if in.local_px.y < 1.0 {
            let edge_a = clamp(composite.glass_edge_opacity * 0.45, 0.0, 0.45);
            glass_premul = glass_premul * (1.0 - edge_a) + vec3<f32>(edge_a);
            glass_a = clamp(glass_a + edge_a * (1.0 - glass_a), 0.0, 1.0);
        } else if in.local_px.y >= composite.rect.w - 1.0 {
            let edge_a = clamp(composite.glass_edge_opacity * 0.2, 0.0, 0.2);
            glass_premul = glass_premul * (1.0 - edge_a);
            glass_a = clamp(glass_a + edge_a * (1.0 - glass_a), 0.0, 1.0);
        }
    }

    // Subtle zero-mean dither / micro-grain suppresses 8-bit sRGB banding.
    if composite.noise_opacity > 0.0 {
        let grain = (interleaved_gradient_noise(in.clip_position.xy) - 0.5) * composite.noise_opacity;
        glass_premul = clamp(glass_premul + vec3<f32>(grain * glass_a), vec3<f32>(0.0), vec3<f32>(glass_a));
    }

    let glass = vec4<f32>(glass_premul, glass_a);
    let mask = clamp(coverage * composite.opacity, 0.0, 1.0);
    // Replace destination pixel with `mix(sharp, glass, mask)` so both RGB and
    // translucent alpha stay exact without forcing `dst.a = 1.0`.
    return mix(sharp, glass, mask);
}
