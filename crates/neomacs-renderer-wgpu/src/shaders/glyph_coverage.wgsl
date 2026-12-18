// Background-aware glyph rendering for grayscale and LCD masks.
//
// The glyph texture stores per-channel coverage in RGB. We composite the glyph
// against the per-vertex background color directly in the shader so black text
// can preserve colored subpixel fringes instead of collapsing back to grayscale.

struct VertexInput {
    @location(0) position: vec2<f32>,
    @location(1) tex_coords: vec2<f32>,
    @location(2) fg_color: vec4<f32>,
    @location(3) bg_color: vec4<f32>,
    // [mode (0 = Standard, 1 = DirectWrite), enhanced_contrast, contrast_boost, clear_type_level]
    @location(4) blend_params: vec4<f32>,
}

struct VertexOutput {
    @builtin(position) clip_position: vec4<f32>,
    @location(0) tex_coords: vec2<f32>,
    @location(1) fg_color: vec4<f32>,
    @location(2) bg_color: vec4<f32>,
    // Constant per coverage quad; preserve exact f32 parameters without interpolation.
    @location(3) @interpolate(flat) blend_params: vec4<f32>,
}

struct Uniforms {
    screen_size: vec2<f32>,
    time: f32,
    content_alpha: f32,
    content_scale: f32,
    // Keeps content_pivot at an 8-byte-aligned offset, matching the CPU side.
    _pivot_padding: f32,
    content_pivot: vec2<f32>,
}

@group(0) @binding(0)
var<uniform> uniforms: Uniforms;

// Child-frame picture transform: scale positions away from the anchor. The
// CPU side normalizes the identity to (1.0, (0,0)), which makes this a
// no-op for every settled frame.
fn scale_position(p: vec2<f32>) -> vec2<f32> {
    return vec2<f32>(
        uniforms.content_pivot.x + (p.x - uniforms.content_pivot.x) * uniforms.content_scale,
        uniforms.content_pivot.y + (p.y - uniforms.content_pivot.y) * uniforms.content_scale,
    );
}


@group(1) @binding(0)
var glyph_texture: texture_2d<f32>;
@group(1) @binding(1)
var glyph_sampler: sampler;

@vertex
fn vs_main(in: VertexInput) -> VertexOutput {
    var out: VertexOutput;
    let scaled = scale_position(in.position);
    let x = (scaled.x / uniforms.screen_size.x) * 2.0 - 1.0;
    let y = 1.0 - (scaled.y / uniforms.screen_size.y) * 2.0;
    out.clip_position = vec4<f32>(x, y, 0.0, 1.0);
    out.tex_coords = in.tex_coords;
    out.fg_color = in.fg_color;
    out.bg_color = in.bg_color;
    out.blend_params = in.blend_params;
    return out;
}

// Cairo/FreeType text coverage is composited in encoded RGB. The surface
// attachment is sRGB, so its fragment input/output must remain linear RGB.
fn linear_to_srgb(rgb: vec3<f32>) -> vec3<f32> {
    return select(1.055 * pow(max(rgb, vec3(0.0)), vec3(1.0 / 2.4)) - 0.055,
                  12.92 * rgb, rgb <= vec3(0.0031308));
}

fn srgb_to_linear(rgb: vec3<f32>) -> vec3<f32> {
    return select(pow((rgb + 0.055) / 1.055, vec3(2.4)),
                  rgb / 12.92, rgb <= vec3(0.04045));
}

// DirectWrite gamma-1.4 alpha-correction ratios from Microsoft Terminal's
// `DWrite_GetGammaRatios(1.4)` (`src/renderer/atlas/dwrite_helpers.cpp`,
// MIT license), used on transparent frames (`fs_transparent`) where no
// opaque background color is available for power-space compositing.
const DWRITE_GAMMA_1_4_RATIOS: vec4<f32> = vec4<f32>(
    0.07448074,
    -0.39785412,
    0.82311803,
    -0.22959686,
);

// GNU Emacs 31.1 creates DirectWrite rendering params with `gamma = 1.4f`
// (`src/w32dwrite.c:1072-1084`) and blends via `IDWriteBitmapRenderTarget::DrawGlyphRun`
// (`src/w32dwrite.c:1218`) in gamma-1.4 space. Blending opaque glyph patches
// directly in gamma-1.4 space matches native `DrawGlyphRun` within 1-3/255
// across dark-on-light, light-on-dark, and saturated colors.
const DWRITE_GAMMA: f32 = 1.4;
const DWRITE_INV_GAMMA: f32 = 1.0 / 1.4;

// DirectWrite light-on-dark contrast attenuation, enhanced contrast curve, and
// gamma-correction helpers (Microsoft Terminal `dwrite_helpers.hlsl`, MIT).
fn dwrite_light_on_dark_contrast(base_contrast: f32, fg_srgb: vec3<f32>) -> f32 {
    return base_contrast * clamp(dot(fg_srgb, vec3<f32>(0.30, 0.59, 0.11) * -4.0) + 3.0, 0.0, 1.0);
}

fn dwrite_calc_color_intensity(fg_srgb: vec3<f32>) -> f32 {
    return dot(fg_srgb, vec3<f32>(0.25, 0.5, 0.25));
}

fn dwrite_enhance_contrast(alpha: f32, k: f32) -> f32 {
    return alpha * (k + 1.0) / (alpha * k + 1.0);
}

fn dwrite_enhance_contrast3(alpha: vec3<f32>, k: f32) -> vec3<f32> {
    return alpha * (k + 1.0) / (alpha * k + 1.0);
}

fn dwrite_apply_alpha_correction(a: f32, f: f32, g: vec4<f32>) -> f32 {
    return a + a * (1.0 - a) * ((g.x * f + g.y) * a + (g.z * f + g.w));
}

fn dwrite_gamma_blend(bg_srgb: vec3<f32>, fg_srgb: vec3<f32>, alpha: vec3<f32>) -> vec3<f32> {
    let bg_g = pow(max(bg_srgb, vec3<f32>(0.0)), vec3<f32>(DWRITE_GAMMA));
    let fg_g = pow(max(fg_srgb, vec3<f32>(0.0)), vec3<f32>(DWRITE_GAMMA));
    return pow(
        clamp(mix(bg_g, fg_g, alpha), vec3<f32>(0.0), vec3<f32>(1.0)),
        vec3<f32>(DWRITE_INV_GAMMA),
    );
}

fn dwrite_grayscale_alpha(raw_coverage: f32, fg_srgb: vec3<f32>, blend_params: vec4<f32>) -> f32 {
    let k = blend_params.z + dwrite_light_on_dark_contrast(blend_params.y, fg_srgb);
    let intensity = dwrite_calc_color_intensity(fg_srgb);
    let contrasted = dwrite_enhance_contrast(raw_coverage, k);
    return clamp(
        dwrite_apply_alpha_correction(contrasted, intensity, DWRITE_GAMMA_1_4_RATIOS),
        0.0,
        1.0,
    );
}

fn composite_subpixel_coverage(in: VertexOutput, coverage: vec3<f32>) -> vec4<f32> {
    if max(coverage.r, max(coverage.g, coverage.b)) <= 0.0 {
        discard;
    }
    let fg_srgb = linear_to_srgb(in.fg_color.rgb);
    let bg_srgb = linear_to_srgb(in.bg_color.rgb);
    var rgb: vec3<f32>;
    if in.blend_params.x > 0.5 {
        var effective = coverage;
        // Neomacs approximation for partial ClearType levels, unverified against
        // native DirectWrite. This chroma mix is absent from Terminal's
        // DWrite_ClearTypeBlend; level 1.0 leaves raw RGB coverage unchanged.
        let level = clamp(in.blend_params.w, 0.0, 1.0);
        if level < 1.0 {
            let gray = vec3<f32>((coverage.r + coverage.g + coverage.b) / 3.0);
            effective = mix(gray, coverage, level);
        }
        let k = in.blend_params.z + dwrite_light_on_dark_contrast(in.blend_params.y, fg_srgb);
        let contrasted = dwrite_enhance_contrast3(effective, k);
        rgb = dwrite_gamma_blend(bg_srgb, fg_srgb, contrasted * in.fg_color.a);
    } else {
        rgb = mix(bg_srgb, fg_srgb, coverage * in.fg_color.a);
    }
    // The coverage pass paints an opaque glyph patch (text plus its
    // background). A fading child frame scales the *whole patch* toward
    // transparency so the parent's pixels show through proportionally.
    return vec4<f32>(srgb_to_linear(rgb), uniforms.content_alpha);
}

fn composite_grayscale_coverage(in: VertexOutput, coverage: f32) -> vec4<f32> {
    if coverage <= 0.0 {
        discard;
    }
    let fg_srgb = linear_to_srgb(in.fg_color.rgb);
    let bg_srgb = linear_to_srgb(in.bg_color.rgb);
    var rgb: vec3<f32>;
    if in.blend_params.x > 0.5 {
        let k = in.blend_params.z + dwrite_light_on_dark_contrast(in.blend_params.y, fg_srgb);
        let contrasted = dwrite_enhance_contrast(coverage, k);
        rgb = dwrite_gamma_blend(bg_srgb, fg_srgb, vec3<f32>(contrasted * in.fg_color.a));
    } else {
        rgb = mix(bg_srgb, fg_srgb, vec3<f32>(coverage * in.fg_color.a));
    }
    return vec4<f32>(srgb_to_linear(rgb), uniforms.content_alpha);
}

@fragment
fn fs_subpixel(in: VertexOutput) -> @location(0) vec4<f32> {
    return composite_subpixel_coverage(in, textureSample(glyph_texture, glyph_sampler, in.tex_coords).rgb);
}

// Transparent backgrounds cannot use opaque LCD glyph patches: their
// precomputed background would become an opaque halo. Grayscale source-over
// leaves the background alpha intact, with fully covered text still opaque.
@fragment
fn fs_transparent(in: VertexOutput) -> @location(0) vec4<f32> {
    let raw_coverage = textureSample(glyph_texture, glyph_sampler, in.tex_coords).r;
    var effective = raw_coverage;
    if in.blend_params.x > 0.5 && raw_coverage > 0.0 {
        effective = dwrite_grayscale_alpha(raw_coverage, linear_to_srgb(in.fg_color.rgb), in.blend_params);
    }
    return vec4<f32>(in.fg_color.rgb, effective * in.fg_color.a * uniforms.content_alpha);
}

@fragment
fn fs_grayscale(in: VertexOutput) -> @location(0) vec4<f32> {
    return composite_grayscale_coverage(in, textureSample(glyph_texture, glyph_sampler, in.tex_coords).r);
}
