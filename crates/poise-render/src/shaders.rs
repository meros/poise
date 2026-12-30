//! GLES 3.00 ES shader sources for Poise's linear-light `F16` compositor pipeline.
//!
//! Includes:
//! - General `mat4 u_transform` quad vertex shader supporting 2D/2.5D rotation, scale, skew,
//!   and perspective-correct interpolation.
//! - Batched vector glyph vertex & fragment shaders (1 draw call per text run).
//! - $C^2$ superellipse squircle solid fill & Oklch border shader with screen-space derivative
//!   `|∇f|` anti-aliasing and 1px inner specular rim.
//! - Color-managed client surface & 1:1 resize crossfade shaders (`TEXTURE_2D` +
//!   `TEXTURE_EXTERNAL_OES`) implementing `wp-color-management-v1` EOTFs + 3×3 gamut matrices +
//!   reference-white scaling.
//! - Separable Lanczos-2 downscale shader for crisp Overview/PiP mipmap chains.
//! - Dual-Kawase downsample & upsample pyramid shaders operating in linear `F16` space.
//! - Analytical 8-tap rounded window shadow shader with exact `|∇f|` interior cutout.
//! - SceneFX `liquid_glass` material (`sampler2D` + `samplerExternalOES` DMA-BUF variants).
//! - Linear `F16` -> output OETF presentation shader with BT.2408 Hermite tone-mapping and
//!   Interleaved Gradient Noise (IGN) triangular dithering before 8-bit/10-bit quantization.

/// Vertex shader mapping a `[0, 1]^2` unit quad through `u_transform * (a_pos * u_quad_size)`
/// into physical screen pixel space and GL NDC with perspective-correct interpolation.
pub const QUAD_VERT_SHADER: &str = r#"#version 300 es
precision highp float;

layout(location = 0) in vec2 a_pos;

uniform mat4 u_transform;   // maps local pixel coords (0..quad_size) -> physical screen pixels
uniform vec2 u_quad_size;   // (w, h) in local pixels
uniform vec2 u_output_size; // (W, H) in physical pixels

out vec2 v_uv;        // [0, 1] top-left -> bottom-right inside quad
out vec2 v_local_px;  // [0..w, 0..h] in local pixels inside quad
out vec2 v_screen_uv; // [0, 1] bottom-up FBO texture coordinate

void main() {
    vec2 local_px = a_pos * u_quad_size;
    vec4 world = u_transform * vec4(local_px, 0.0, 1.0);
    vec2 out_sz = max(u_output_size, vec2(1.0));
    float w = abs(world.w) < 1e-6 ? 1.0 : world.w;
    // Perspective-correct clip coordinates matching ndc = (2*px/W - 1, 1 - 2*py/H).
    float clip_x = (2.0 / out_sz.x) * world.x - w;
    float clip_y = w - (2.0 / out_sz.y) * world.y;
    gl_Position = vec4(clip_x, clip_y, 0.0, w);
    v_uv = a_pos;
    v_local_px = local_px;
    vec2 px = world.xy / w;
    vec2 norm = px / out_sz;
    v_screen_uv = vec2(norm.x, 1.0 - norm.y);
}
"#;

/// Batched text run vertex shader (1 draw call per text run, supports `mat4 u_transform`).
pub const TEXT_BATCH_VERT_SHADER: &str = r#"#version 300 es
precision highp float;

layout(location = 0) in vec2 a_local_px; // glyph vertex in text-run local physical pixels
layout(location = 1) in vec2 a_uv;       // glyph atlas UV
layout(location = 2) in float a_color;   // 1.0: colour glyph (emoji), 0.0: coverage mask

uniform mat4 u_transform;   // maps text-run local pixels -> physical screen pixels
uniform vec2 u_output_size; // (W, H) in physical pixels

out vec2 v_uv;
out float v_color;

void main() {
    vec4 world = u_transform * vec4(a_local_px, 0.0, 1.0);
    vec2 out_sz = max(u_output_size, vec2(1.0));
    float w = abs(world.w) < 1e-6 ? 1.0 : world.w;
    float clip_x = (2.0 / out_sz.x) * world.x - w;
    float clip_y = w - (2.0 / out_sz.y) * world.y;
    gl_Position = vec4(clip_x, clip_y, 0.0, w);
    v_uv = a_uv;
    v_color = a_color;
}
"#;

/// Fullscreen pass vertex shader (`a_pos` in `[0, 1]^2`, `v_uv` bottom-up FBO UV).
pub const FULLSCREEN_VERT_SHADER: &str = r#"#version 300 es
precision highp float;

layout(location = 0) in vec2 a_pos;

out vec2 v_uv;

void main() {
    gl_Position = vec4(a_pos * 2.0 - 1.0, 0.0, 1.0);
    v_uv = a_pos;
}
"#;

/// [`FULLSCREEN_VERT_SHADER`] for passes between targets that hold regions
/// (`targets::GridWindow`): the source is read at `v_uv = xy + a_pos * zw`; zero, the default,
/// reads it as a whole.
pub const REGION_VERT_SHADER: &str = r#"#version 300 es
precision highp float;

layout(location = 0) in vec2 a_pos;

uniform vec4 u_uv_window;

out vec2 v_uv;

void main() {
    gl_Position = vec4(a_pos * 2.0 - 1.0, 0.0, 1.0);
    v_uv = all(equal(u_uv_window.zw, vec2(0.0))) ? a_pos : u_uv_window.xy + a_pos * u_uv_window.zw;
}
"#;

/// Shared $C^2$ superellipse squircle SDF + screen-space derivative `|∇f|` anti-aliasing helper.
macro_rules! squircle_sdf_glsl {
    () => {
        r#"
float sd_squircle(vec2 p, vec2 size, float radius, float n) {
    vec2 half_sz = size * 0.5;
    vec2 d = abs(p - half_sz);
    float r = clamp(radius, 0.0, min(half_sz.x, half_sz.y));
    if (r <= 0.001) {
        vec2 q = d - half_sz;
        return length(max(q, 0.0)) + min(max(q.x, q.y), 0.0);
    }
    vec2 q = d - (half_sz - vec2(r));
    float exp_n = max(n, 2.0);
    if (q.x > 0.0 && q.y > 0.0) {
        float px = pow(max(q.x, 1e-6), exp_n);
        float py = pow(max(q.y, 1e-6), exp_n);
        return pow(px + py, 1.0 / exp_n) - r;
    }
    return max(q.x, q.y) - r;
}

// The same for a piece of `size` of a shape that goes on as far as `past` above and below it.
float sd_piece(vec2 p, vec2 size, vec2 past, float radius, float n) {
    return sd_squircle(p + vec2(0.0, past.x), size + vec2(0.0, past.x + past.y), radius, n);
}

// True screen-space derivative |∇f| half-width for crisp SDF AA under arbitrary scale/rotation/HiDPI.
float sdf_aa_halfwidth(float dist) {
    float grad = length(vec2(dFdx(dist), dFdy(dist)));
    return max(grad * 0.65, 1e-4);
}
"#
    };
}

/// Shared `wp-color-management-v1` EOTF decoding matching `poise-math` & Vulkan SPIR-V shaders.
macro_rules! color_eotf_glsl {
    () => {
        r#"
const float PQ_M1 = 2610.0 / 16384.0;
const float PQ_M2 = (2523.0 / 4096.0) * 128.0;
const float PQ_C1 = 3424.0 / 4096.0;
const float PQ_C2 = (2413.0 / 4096.0) * 32.0;
const float PQ_C3 = (2392.0 / 4096.0) * 32.0;

const float HLG_A = 0.17883277;
const float HLG_B = 1.0 - 4.0 * 0.17883277;
const float HLG_C = 0.55991073;

float srgb_eotf_ch(float c) {
    float s = sign(c);
    float a = abs(c);
    float out_v = (a <= 0.04045) ? (a / 12.92) : pow(max((a + 0.055) / 1.055, 1e-6), 2.4);
    return s * out_v;
}

vec3 srgb_to_linear(vec3 c) {
    return vec3(srgb_eotf_ch(c.r), srgb_eotf_ch(c.g), srgb_eotf_ch(c.b));
}

float pq_eotf_ch(float e) {
    float c = clamp(e, 0.0, 1.0);
    if (c <= 0.0) return 0.0;
    float ep = pow(c, 1.0 / PQ_M2);
    float num = max(ep - PQ_C1, 0.0);
    float den = max(PQ_C2 - PQ_C3 * ep, 1e-6);
    return pow(num / den, 1.0 / PQ_M1);
}

float hlg_oetf_inv_ch(float v) {
    float c = clamp(v, 0.0, 1.0);
    if (c <= 0.5) {
        return (c * c) / 3.0;
    }
    return (exp((c - HLG_C) / HLG_A) + HLG_B) / 12.0;
}

float mirrored_pow(float v, float e) {
    if (v == 0.0) return 0.0;
    return sign(v) * pow(abs(v), e);
}

// `sdr_display_light_inverse`: HDR content for a scene whose last pass shows SDR light with
// gamma 2.2.
uniform int u_undo_display_curve;

float undo_display_curve_ch(float y) {
    float a = abs(y);
    if (a >= 1.0) return y;
    return sign(y) * srgb_eotf_ch(pow(max(a, 1e-9), 1.0 / 2.2));
}

vec3 to_scene(vec3 c) {
    if (u_undo_display_curve == 0) return c;
    return vec3(undo_display_curve_ch(c.r), undo_display_curve_ch(c.g), undo_display_curve_ch(c.b));
}

vec4 to_scene_premul(vec4 c) {
    if (u_undo_display_curve == 0 || c.a <= 0.0001) return c;
    return vec4(to_scene(c.rgb / c.a) * c.a, c.a);
}

vec3 decode_transfer(vec3 rgb, int code, float power_exp) {
    if (code == 0) {
        return srgb_to_linear(rgb);
    } else if (code == 1) {
        return vec3(mirrored_pow(rgb.r, 2.2), mirrored_pow(rgb.g, 2.2), mirrored_pow(rgb.b, 2.2));
    } else if (code == 2) {
        return vec3(mirrored_pow(rgb.r, 2.8), mirrored_pow(rgb.g, 2.8), mirrored_pow(rgb.b, 2.8));
    } else if (code == 3) {
        return vec3(mirrored_pow(rgb.r, 2.4), mirrored_pow(rgb.g, 2.4), mirrored_pow(rgb.b, 2.4));
    } else if (code == 4) {
        return vec3(pq_eotf_ch(rgb.r), pq_eotf_ch(rgb.g), pq_eotf_ch(rgb.b));
    } else if (code == 5) {
        return vec3(hlg_oetf_inv_ch(rgb.r), hlg_oetf_inv_ch(rgb.g), hlg_oetf_inv_ch(rgb.b));
    } else if (code == 6) {
        return rgb;
    } else {
        float exp_v = clamp(power_exp, 1.0, 10.0);
        return vec3(mirrored_pow(rgb.r, exp_v), mirrored_pow(rgb.g, exp_v), mirrored_pow(rgb.b, exp_v));
    }
}
"#
    };
}

/// $C^2$ squircle solid fill and Oklch window border shader (outputs premultiplied linear `F16`).
///
/// A ring with heavier sides ([`solid_heavy_frag_shader`]) has more GLSL after its uniforms, after
/// the inside of a sharp and of a rounded ring, and before the colour is used. The plain shader has
/// nothing there: every solid and ring on screen is drawn with it.
macro_rules! solid_frag_shader {
    ($ext:literal) => {
        solid_frag_shader!($ext, "", "", "", "")
    };
    ($ext:expr, $uniforms:literal, $sharp:literal, $rounded:literal, $color:literal) => {
        concat!(
            "#version 300 es\n",
            $ext,
            r#"precision highp float;

in vec2 v_uv;
in vec2 v_local_px;
in vec2 v_screen_uv;

uniform vec4 u_color;         // Linear RGBA (unpremultiplied)
uniform vec2 u_rect_size;     // (w, h) in local pixels
uniform float u_corner_radius;
uniform float u_squircle_exp; // ~3.2 for C^2 squircle, 2.0 for circular
uniform vec2 u_past;          // how far the shape goes on above and below the rect
uniform float u_opacity;
uniform float u_rim_highlight;    // subtle 1px inner top specular rim on rounded borders
uniform float u_border_thickness; // <= 0.0: solid fill; > 0.0: hollow C^2 squircle outline ring
uniform vec2 u_rect_offset;   // rect origin inside the quad (the quad is padded for sharp rects)
uniform int u_sharp;          // 1: axis-aligned, unrounded: exact box-filter pixel coverage
"#,
            $uniforms,
            r#"
// With framebuffer fetch `u_opacity` fades in sRGB over what is there, as in the surface shader, so
// a window's outline fades as the content in it. Coverage and the colour's own alpha stay linear.
#if defined(POISE_FETCH_NONCOHERENT)
layout(noncoherent) inout highp vec4 frag_color;
#elif defined(POISE_FETCH)
inout highp vec4 frag_color;
#else
out vec4 frag_color;
#endif

#if defined(POISE_FETCH)
vec3 srgb_encode(vec3 c) {
    c = clamp(c, 0.0, 1.0);
    return mix(c * 12.92, 1.055 * pow(max(c, vec3(1e-6)), vec3(1.0 / 2.4)) - 0.055, step(0.0031308, c));
}

vec3 srgb_to_linear(vec3 c) {
    c = clamp(c, 0.0, 1.0);
    return mix(c / 12.92, pow((c + 0.055) / 1.055, vec3(2.4)), step(0.04045, c));
}
#endif
"#,
    squircle_sdf_glsl!(),
    r#"
// Exact box-filter coverage of the pixel footprint [p - h, p + h] by the box [lo, hi], per axis.
vec2 box_coverage(vec2 p, vec2 h, vec2 lo, vec2 hi) {
    return clamp((min(p + h, hi) - max(p - h, lo)) / (2.0 * h), 0.0, 1.0);
}

void main() {
    vec2 p = v_local_px - u_rect_offset;
    float dist = sd_piece(p, u_rect_size, u_past, u_corner_radius, u_squircle_exp);
    // Half a screen pixel in local units, per axis (derivatives taken outside any branch).
    vec2 h = max(0.5 * (abs(dFdx(p)) + abs(dFdy(p))), vec2(1e-4));
    float aa = sdf_aa_halfwidth(dist);
    float mask;
    if (u_sharp == 1) {
        vec2 c = box_coverage(p, h, vec2(0.0), u_rect_size);
        mask = c.x * c.y;
        if (u_border_thickness > 0.001) {
            vec2 t = vec2(u_border_thickness);
            vec2 inner = u_rect_size - t;
            if (inner.x > t.x && inner.y > t.y) {
                vec2 ci = box_coverage(p, h, t, inner);
"#,
            $sharp,
            r#"                mask -= ci.x * ci.y;
            }
        }
    } else {
        mask = smoothstep(aa, -aa, dist);
        if (u_border_thickness > 0.001) {
            float inner_mask = smoothstep(-u_border_thickness - aa, -u_border_thickness + aa, dist);
"#,
            $rounded,
            r#"            mask *= inner_mask;
        }
    }
    if (mask <= 0.0005) {
        discard;
    }

"#,
            $color,
            r#"    vec3 rgb = u_color.rgb;
    if (u_rim_highlight > 0.001 && (u_corner_radius > 0.5 || u_border_thickness > 0.001)) {
        // Subtle 1px HiDPI inner specular highlight biased toward the top edge.
        float rim = smoothstep(-2.0, -0.4, dist) * smoothstep(0.4, -0.4, dist);
        float top_bias = mix(1.0, 0.25, clamp(v_uv.y, 0.0, 1.0));
        rgb += vec3(u_rim_highlight * rim * top_bias);
    }

#if defined(POISE_FETCH)
    vec4 dst = frag_color;
    float da = clamp(dst.a, 0.0, 1.0);
    vec3 under = (da > 0.0001) ? dst.rgb / da : vec3(0.0);
    float out_a = u_opacity + da * (1.0 - u_opacity);
    vec3 enc = srgb_encode(rgb) * u_opacity + srgb_encode(under) * da * (1.0 - u_opacity);
    vec3 lin = (out_a > 0.0001) ? srgb_to_linear(enc / out_a) * out_a : vec3(0.0);
    frag_color = mix(dst, vec4(lin, out_a), clamp(u_color.a * mask, 0.0, 1.0));
#else
    float a = clamp(u_color.a * u_opacity * mask, 0.0, 1.0);
    frag_color = vec4(rgb * a, a);
#endif
}
"#
        )
    };
}

/// The solid and outline shader, for fixed-function blending.
pub const SOLID_SQUIRCLE_FRAG_SHADER: &str = solid_frag_shader!("");

/// [`SOLID_SQUIRCLE_FRAG_SHADER`] with coherent framebuffer fetch: draw with blending off.
pub const SOLID_FETCH_FRAG_SHADER: &str = solid_frag_shader!(
    "#extension GL_EXT_shader_framebuffer_fetch : require\n#define POISE_FETCH 1\n"
);

/// The same with non-coherent framebuffer fetch, after `glFramebufferFetchBarrierEXT`.
pub const SOLID_FETCH_NC_FRAG_SHADER: &str = solid_frag_shader!(
    "#extension GL_EXT_shader_framebuffer_fetch_non_coherent : require\n#define POISE_FETCH 1\n#define POISE_FETCH_NONCOHERENT 1\n"
);

/// [`solid_frag_shader`] for a ring that is wider on some sides (`HeavySides`), in another colour
/// where it is.
macro_rules! solid_heavy_frag_shader {
    ($ext:literal) => {
        solid_frag_shader!(
            $ext,
            r#"uniform vec4 u_heavy;         // how much wider the ring is at the left, top, right and bottom
uniform vec4 u_heavy_color;   // of what is wider, as u_color
float own = 1.0;              // how much of what is drawn here the ring's own width covers
"#,
            r#"                own = mask - ci.x * ci.y;
                ci = box_coverage(p, h, t + u_heavy.xy, max(inner - u_heavy.zw, t + u_heavy.xy));
                own /= max(mask - ci.x * ci.y, 1e-4);
"#,
            r#"            own = inner_mask;
            float edge = sd_piece(p - u_heavy.xy, u_rect_size - u_heavy.xy - u_heavy.zw, u_past,
                                  u_corner_radius, u_squircle_exp);
            inner_mask = smoothstep(-u_border_thickness - aa, -u_border_thickness + aa, edge);
            own /= max(inner_mask, 1e-4);
"#,
            r#"    vec4 color = mix(u_heavy_color, u_color, min(own, 1.0));
    // From here on, the colour is this one.
#define u_color color
"#
        )
    };
}

/// [`SOLID_SQUIRCLE_FRAG_SHADER`] for a ring with heavier sides.
pub const SOLID_HEAVY_FRAG_SHADER: &str = solid_heavy_frag_shader!("");

/// [`SOLID_FETCH_FRAG_SHADER`] for a ring with heavier sides.
pub const SOLID_HEAVY_FETCH_FRAG_SHADER: &str = solid_heavy_frag_shader!(
    "#extension GL_EXT_shader_framebuffer_fetch : require\n#define POISE_FETCH 1\n"
);

/// [`SOLID_FETCH_NC_FRAG_SHADER`] for a ring with heavier sides.
pub const SOLID_HEAVY_FETCH_NC_FRAG_SHADER: &str = solid_heavy_frag_shader!(
    "#extension GL_EXT_shader_framebuffer_fetch_non_coherent : require\n#define POISE_FETCH 1\n#define POISE_FETCH_NONCOHERENT 1\n"
);

/// SceneFX's fill key: takes the colour a client paints only to mark its card back out of the
/// client's premultiplied pixel, so the glass underneath shows. Shared by both surface shaders.
macro_rules! fill_key_glsl {
    () => {
        r#"
// Straight sRGB and the alpha it is painted at. Tolerance 0 is off.
uniform vec4 u_fill_key;
uniform float u_fill_key_tolerance;
uniform float u_fill_key_ramp;

vec4 fill_key_edge(vec4 c, vec4 k) {
    float s = clamp(c.a / k.a, 0.0, 1.0);
    vec3 rest = c.rgb - s * k.rgb;
    float off_axis = max(max(abs(rest.r), abs(rest.g)), abs(rest.b));
    float keep = smoothstep(u_fill_key_tolerance, u_fill_key_tolerance * 3.0, off_axis);
    if (keep < 1.0) {
        return c * keep;
    }
    float kk = dot(k.rgb, k.rgb);
    if (kk <= 0.0) {
        return c;
    }
    s = clamp(dot(c.rgb, k.rgb) / kk, 0.0, 1.0);
    rest = c.rgb - s * k.rgb;
    off_axis = max(max(abs(rest.r), abs(rest.g)), abs(rest.b));
    float under_a = c.a - s * k.a;
    if (s <= 0.0 || under_a < 0.0) {
        return c;
    }
    keep = smoothstep(u_fill_key_tolerance, u_fill_key_tolerance * 3.0, off_axis);
    return mix(vec4(0.0, 0.0, 0.0, under_a), c, keep);
}

vec4 fill_key_unmix(vec4 c) {
    if (u_fill_key_tolerance <= 0.0) {
        return c;
    }
    vec4 k = vec4(u_fill_key.rgb * u_fill_key.a, u_fill_key.a);
    float below = k.a - u_fill_key_tolerance;
    if (c.a < below) {
        vec4 edge = fill_key_edge(c, k);
        if (u_fill_key_ramp <= 0.0) {
            return edge;
        }
        return edge * (1.0 - smoothstep(below - u_fill_key_ramp, below, c.a));
    }
    vec4 d = abs(c - k);
    float dist = max(max(d.r, d.g), max(d.b, d.a));
    float fa = clamp((c.a - k.a) / max(1.0 - k.a, 0.0001), 0.0, 1.0);
    vec3 frgb = clamp(c.rgb - k.rgb * (1.0 - fa), vec3(0.0), vec3(fa));
    return vec4(frgb, fa) * smoothstep(u_fill_key_tolerance, u_fill_key_tolerance * 3.0, dist);
}
"#
    };
}

/// Color-managed client surface texture shader (`sampler2D` or `samplerExternalOES`) with
/// `wp-color-management-v1` EOTF decoding, 3×3 gamut matrix, reference-white scaling,
/// `wp-viewporter` source UV crop, and `|∇f|` $C^2$ squircle SDF clipping.
macro_rules! surface_tex_frag_shader {
    ($ext:literal, $sampler:literal) => {
        concat!(
            "#version 300 es\n",
            $ext,
            r#"precision highp float;

in vec2 v_uv;
in vec2 v_local_px;
in vec2 v_screen_uv;

uniform "#,
            $sampler,
            r#" u_tex;
uniform vec4 u_src_uv;        // (u0, v0, u_span, v_span)
uniform int u_y_inverted;
uniform int u_opaque;
// 1: a translucent sRGB client blends as in sRGB. 2: so does its small copy (`copies.rs`), which
// is already working-space light; `u_gamut_mat` and `u_decode_scale` are those it was made with.
uniform int u_srgb_blend;
uniform vec4 u_shape;         // (x, y, w, h) of the shape it is cut by, in pixels of the quad
uniform vec4 u_corner_radii;  // top left, top right, bottom right, bottom left
uniform float u_squircle_exp;
uniform float u_opacity;
// Per-surface color management (`SurfaceColorTransform`).
uniform int u_src_tf;         // TransferFunction::shader_code() (0 = sRGB, 6 = ExtendedLinear)
uniform float u_power_exp;    // TransferFunction::power_exponent()
uniform float u_decode_scale; // decoded_to_ref_white_scale()
uniform mat3 u_gamut_mat;     // src linear primaries -> working primaries
// Not 0 for a small copy at half size (`copies.rs`): a quarter of a pixel of the copy, which is
// where the middles of the four source pixels under it are.
uniform vec2 u_halve;

// With framebuffer fetch the shader reads what is under it and writes the composite itself
// (blending off), so a translucent sRGB pixel blends exactly as in sRGB, like SwayFX does.
#if defined(POISE_FETCH_NONCOHERENT)
layout(noncoherent) inout highp vec4 frag_color;
#elif defined(POISE_FETCH)
inout highp vec4 frag_color;
#else
out vec4 frag_color;
#endif

float srgb_encode_ch(float c) {
    float v = clamp(c, 0.0, 1.0);
    return (v <= 0.0031308) ? (v * 12.92) : (1.055 * pow(v, 1.0 / 2.4) - 0.055);
}

vec3 srgb_encode(vec3 c) {
    return vec3(srgb_encode_ch(c.r), srgb_encode_ch(c.g), srgb_encode_ch(c.b));
}

// Write a premultiplied working-space colour: over the fetched destination when the shader
// composites itself, else to fixed-function `ONE, ONE_MINUS_SRC_ALPHA` blending.
void emit(vec4 premul) {
#if defined(POISE_FETCH)
    frag_color = premul + frag_color * (1.0 - premul.a);
#else
    frag_color = premul;
#endif
}
"#,
            color_eotf_glsl!(),
            squircle_sdf_glsl!(),
            fill_key_glsl!(),
            r#"
// The only place that reads the texture: Vulkan makes a reader of video planes of it.
vec4 read_source(vec2 uv) {
    return texture(u_tex, uv);
}

// One source pixel in the working space, premultiplied.
vec4 halve_sample(vec2 uv) {
    if (u_y_inverted != 0) {
        uv.y = 1.0 - uv.y;
    }
    vec4 s = read_source(uv);
    float a = (u_opaque != 0) ? 1.0 : clamp(s.a, 0.0, 1.0);
    vec3 straight = (a > 0.001) ? clamp(s.rgb / a, 0.0, 1.0) : vec3(0.0);
    vec3 decoded = decode_transfer(straight, u_src_tf, u_power_exp) * u_decode_scale;
    return vec4(to_scene(u_gamut_mat * decoded) * a, a);
}

void main() {
    if (u_halve.x > 0.0) {
        vec2 uv = u_src_uv.xy + v_uv * u_src_uv.zw;
        vec2 across = vec2(u_halve.x, -u_halve.y);
        emit(0.25 * (halve_sample(uv - u_halve) + halve_sample(uv + u_halve)
            + halve_sample(uv - across) + halve_sample(uv + across)));
        return;
    }
    float mask = 1.0;
    if (any(greaterThan(u_corner_radii, vec4(0.001)))) {
        vec2 p = v_local_px - u_shape.xy;
        bool right = p.x > u_shape.z * 0.5;
        // Away from the corners the distance does not depend on the radius: no seam between them.
        float radius = (p.y > u_shape.w * 0.5) ? (right ? u_corner_radii.z : u_corner_radii.w)
                                               : (right ? u_corner_radii.y : u_corner_radii.x);
        float dist = sd_squircle(p, u_shape.zw, radius, u_squircle_exp);
        float aa = sdf_aa_halfwidth(dist);
        mask = smoothstep(aa, -aa, dist);
        if (mask <= 0.0005) {
            discard;
        }
    }

    vec2 uv = u_src_uv.xy + v_uv * u_src_uv.zw;
    if (u_y_inverted != 0) {
        uv.y = 1.0 - uv.y;
    }

    vec4 s = read_source(uv);
    if (u_opaque == 0) {
        s = fill_key_unmix(s);
    }

    float a = (u_opaque != 0) ? 1.0 : clamp(s.a, 0.0, 1.0);
    float eff_a = clamp(a * u_opacity, 0.0, 1.0);
    bool copy_in_srgb = u_srgb_blend == 2 && eff_a < 0.999;

    // ExtendedLinear (`u_src_tf == 6`, also used for linear F16 offscreen groups and mipmaps):
    // preserve premultiplied HDR linear channels directly without divide-by-alpha precision loss.
    if (u_src_tf == 6 && !copy_in_srgb) {
        vec3 lin_premul = (u_srgb_blend == 2)
            ? s.rgb
            : to_scene_premul(vec4(u_gamut_mat * (s.rgb * u_decode_scale), a)).rgb;
        float k = u_opacity * mask;
        emit(vec4(lin_premul * k, a * k));
        return;
    }

    // Wayland buffers are premultiplied in their electrical transfer space; unpremultiply before EOTF.
    vec3 straight = (a > 0.001) ? (s.rgb / a) : vec3(0.0);
    if (copy_in_srgb) {
        straight = srgb_encode((inverse(u_gamut_mat) * straight) / u_decode_scale);
    } else if (u_src_tf == 0) {
        straight = clamp(straight, 0.0, 1.0);
    }

    if (copy_in_srgb || (u_srgb_blend != 0 && u_src_tf == 0 && eff_a < 0.999)) {
        // Clients pick their alpha (a menu fading in, a translucent terminal) for compositors
        // that blend in sRGB. `u_opacity` folds into `eff_a`; the geometric AA (`mask`) stays
        // linear.
#if defined(POISE_FETCH)
        // Exact: the destination, back in the surface's sRGB encoding, blended there.
        vec4 dst = frag_color;
        float da = clamp(dst.a, 0.0, 1.0);
        vec3 dst_src = (da > 0.0001) ? (inverse(u_gamut_mat) * (dst.rgb / da)) / u_decode_scale : vec3(0.0);
        vec3 out_enc = straight * eff_a + srgb_encode(dst_src) * da * (1.0 - eff_a);
        float out_a = eff_a + da * (1.0 - eff_a);
        vec3 out_lin = (out_a > 0.0001)
            ? u_gamut_mat * (srgb_to_linear(out_enc / out_a) * u_decode_scale) * out_a
            : vec3(0.0);
        frag_color = mix(dst, vec4(out_lin, out_a), mask);
#else
        // Without fetch, an equivalence exact when the source or the destination is black
        // (shadows): `premul = lin(c * a)`, `cover = 1 - lin(1 - a)`. Light over light comes
        // out too dark.
        vec3 premul_lin = u_gamut_mat * (srgb_to_linear(straight * eff_a) * u_decode_scale);
        float cover = 1.0 - srgb_eotf_ch(1.0 - eff_a);
        frag_color = vec4(premul_lin * mask, cover * mask);
#endif
        return;
    }

    vec3 decoded = decode_transfer(straight, u_src_tf, u_power_exp) * u_decode_scale;
    vec3 working = to_scene(u_gamut_mat * decoded);
    float k = eff_a * mask;
    emit(vec4(working * k, k));
}
"#
        )
    };
}

/// Client surface texture shader (`sampler2D`).
pub const SURFACE_TEX_2D_FRAG_SHADER: &str = surface_tex_frag_shader!("", "sampler2D");

/// External OES DMA-BUF texture shader (`samplerExternalOES`, GLSL ES 3.00).
pub const SURFACE_TEX_EXT_FRAG_SHADER: &str = surface_tex_frag_shader!(
    "#extension GL_OES_EGL_image_external_essl3 : require\n",
    "samplerExternalOES"
);

/// [`SURFACE_TEX_2D_FRAG_SHADER`] compositing itself over the fetched destination
/// (`GL_EXT_shader_framebuffer_fetch_non_coherent`): draw with blending off, after
/// `glFramebufferFetchBarrierEXT`.
pub const SURFACE_TEX_2D_FETCH_NC_FRAG_SHADER: &str = surface_tex_frag_shader!(
    "#extension GL_EXT_shader_framebuffer_fetch_non_coherent : require\n#define POISE_FETCH 1\n#define POISE_FETCH_NONCOHERENT 1\n",
    "sampler2D"
);

/// [`SURFACE_TEX_EXT_FRAG_SHADER`] with non-coherent framebuffer fetch.
pub const SURFACE_TEX_EXT_FETCH_NC_FRAG_SHADER: &str = surface_tex_frag_shader!(
    "#extension GL_OES_EGL_image_external_essl3 : require\n#extension GL_EXT_shader_framebuffer_fetch_non_coherent : require\n#define POISE_FETCH 1\n#define POISE_FETCH_NONCOHERENT 1\n",
    "samplerExternalOES"
);

/// [`SURFACE_TEX_2D_FRAG_SHADER`] with coherent framebuffer fetch
/// (`GL_EXT_shader_framebuffer_fetch`): no barrier needed.
pub const SURFACE_TEX_2D_FETCH_FRAG_SHADER: &str = surface_tex_frag_shader!(
    "#extension GL_EXT_shader_framebuffer_fetch : require\n#define POISE_FETCH 1\n",
    "sampler2D"
);

/// [`SURFACE_TEX_EXT_FRAG_SHADER`] with coherent framebuffer fetch.
pub const SURFACE_TEX_EXT_FETCH_FRAG_SHADER: &str = surface_tex_frag_shader!(
    "#extension GL_OES_EGL_image_external_essl3 : require\n#extension GL_EXT_shader_framebuffer_fetch : require\n#define POISE_FETCH 1\n",
    "samplerExternalOES"
);

/// Single-pass overlap-only resize crossfade shader (SwayFX PR #48 + PR #54) with full
/// `wp-color-management-v1` EOTF + 3×3 gamut matrix support and `|∇f|` squircle AA.
macro_rules! crossfade_frag_shader {
    ($ext:expr, $old_sampler:literal, $new_sampler:literal) => {
        concat!(
            "#version 300 es\n",
            $ext,
            r#"precision highp float;

in vec2 v_uv;
in vec2 v_local_px;
in vec2 v_screen_uv;

uniform "#,
            $old_sampler,
            r#" u_tex_old;
uniform vec4 u_old_src_uv;
uniform int u_old_y_inverted;
uniform int u_old_opaque;
uniform vec2 u_old_size_px;
uniform vec2 u_old_texels; // The size of the whole buffer

uniform "#,
            $new_sampler,
            r#" u_tex_new;
uniform vec4 u_new_src_uv;
uniform int u_new_y_inverted;
uniform int u_new_opaque;
uniform vec2 u_new_size_px;
uniform vec2 u_new_texels;

uniform float u_blend;

uniform int u_srgb_blend;
uniform vec2 u_rect_size;
uniform float u_corner_radius;
uniform float u_squircle_exp;
uniform vec2 u_past; // how far the shape goes on above and below the rect
uniform float u_opacity;
// Per-surface color management (`SurfaceColorTransform`).
uniform int u_src_tf;
uniform float u_power_exp;
uniform float u_decode_scale;
uniform mat3 u_gamut_mat;

// With framebuffer fetch, as in the surface shader: a translucent sRGB client is mixed and
// composited in its sRGB encoding against the destination it reads (blending off), so a window
// looks the same while it crossfades as when it is drawn alone.
#if defined(POISE_FETCH_NONCOHERENT)
layout(noncoherent) inout highp vec4 frag_color;
#elif defined(POISE_FETCH)
inout highp vec4 frag_color;
#else
out vec4 frag_color;
#endif

float srgb_encode_ch(float c) {
    float v = clamp(c, 0.0, 1.0);
    return (v <= 0.0031308) ? (v * 12.92) : (1.055 * pow(v, 1.0 / 2.4) - 0.055);
}

vec3 srgb_encode(vec3 c) {
    return vec3(srgb_encode_ch(c.r), srgb_encode_ch(c.g), srgb_encode_ch(c.b));
}

// Whether each frame composites in the client's sRGB over what is behind it.
bool encoded_mode() {
#if defined(POISE_FETCH)
    return u_srgb_blend != 0 && u_src_tf == 0;
#else
    return false;
#endif
}
"#,
            color_eotf_glsl!(),
            squircle_sdf_glsl!(),
            r#"
// Decode a premultiplied texel into `(premul_working_linear_rgb, coverage)`. The only way in for
// the old frame and the new one, so equal colours stay equal whichever covers.
vec4 decode_sample(vec4 s, int is_opaque) {
    float a = (is_opaque != 0) ? 1.0 : clamp(s.a, 0.0, 1.0);
    if (u_src_tf == 6) {
        return to_scene_premul(vec4(u_gamut_mat * (s.rgb * u_decode_scale), a)) * u_opacity;
    }
    vec3 straight = (a > 0.001) ? (s.rgb / a) : vec3(0.0);
    if (u_src_tf == 0) {
        straight = clamp(straight, 0.0, 1.0);
    }
    float eff_a = clamp(a * u_opacity, 0.0, 1.0);
    if (!encoded_mode() && u_srgb_blend != 0 && u_src_tf == 0 && eff_a < 0.999) {
        vec3 premul = u_gamut_mat * (srgb_to_linear(straight * eff_a) * u_decode_scale);
        float cover = 1.0 - srgb_eotf_ch(1.0 - eff_a);
        return vec4(premul, cover);
    }
    vec3 decoded = decode_transfer(straight, u_src_tf, u_power_exp) * u_decode_scale;
    vec3 working = to_scene(u_gamut_mat * decoded);
    return vec4(working * eff_a, eff_a);
}

#if defined(POISE_FETCH)
// Exact sRGB `over`, as in the surface shader.
vec4 over_encoded(vec4 src, vec4 dst) {
    float da = clamp(dst.a, 0.0, 1.0);
    vec3 dst_src = (da > 0.0001) ? (inverse(u_gamut_mat) * (dst.rgb / da)) / u_decode_scale : vec3(0.0);
    float sa = clamp(src.a, 0.0, 1.0);
    vec3 src_lin = (sa > 0.0001) ? src.rgb / sa : vec3(0.0);
    vec3 src_enc = srgb_encode((inverse(u_gamut_mat) * src_lin) / u_decode_scale);
    vec3 out_enc = src_enc * sa + srgb_encode(dst_src) * da * (1.0 - sa);
    float out_a = sa + da * (1.0 - sa);
    vec3 out_lin = (out_a > 0.0001)
        ? u_gamut_mat * (srgb_to_linear(out_enc / out_a) * u_decode_scale) * out_a
        : vec3(0.0);
    return vec4(out_lin, out_a);
}
#endif

// Where in `src` of a texture of `texels` a point of the frame lies. Beyond the frame it is the
// middle of its last row or column, which so repeats: what lies past it in the buffer (a client's
// own shadow) never shows.
vec2 frame_uv(vec2 norm_uv, vec4 src, vec2 texels) {
    vec2 inset = min(0.5 / max(texels, vec2(1.0)), src.zw * 0.5);
    return clamp(src.xy + norm_uv * src.zw, src.xy + inset, src.xy + src.zw - inset);
}

vec4 sample_old_at(vec2 norm_uv) {
    vec2 uv = frame_uv(norm_uv, u_old_src_uv, u_old_texels);
    if (u_old_y_inverted != 0) {
        uv.y = 1.0 - uv.y;
    }
    return decode_sample(texture(u_tex_old, uv), u_old_opaque);
}

vec4 sample_new_at(vec2 norm_uv) {
    vec2 uv = frame_uv(norm_uv, u_new_src_uv, u_new_texels);
    if (u_new_y_inverted != 0) {
        uv.y = 1.0 - uv.y;
    }
    return decode_sample(texture(u_tex_new, uv), u_new_opaque);
}

void main() {
    float mask = 1.0;
    if (u_corner_radius > 0.001) {
        float dist = sd_piece(v_local_px, u_rect_size, u_past, u_corner_radius, u_squircle_exp);
        float aa = sdf_aa_halfwidth(dist);
        mask = smoothstep(aa, -aa, dist);
        if (mask <= 0.0005) {
            discard;
        }
    }

    // Never stretch: each frame is drawn 1:1 at its own size from the clip's top-left corner, and
    // repeats its last pixels, alpha and all, where it does not reach.
    float b = clamp(u_blend, 0.0, 1.0);
    vec4 from = sample_old_at(v_local_px / max(u_old_size_px, vec2(1.0)));
    vec4 to = sample_new_at(v_local_px / max(u_new_size_px, vec2(1.0)));

#if defined(POISE_FETCH)
    vec4 dst = frag_color;
    if (encoded_mode()) {
        // Each side over the destination first, then the mix: what shows is always between the
        // two windows drawn alone. A mix composited in sRGB would leave that range.
        frag_color = mix(dst, mix(over_encoded(from, dst), over_encoded(to, dst), b), mask);
    } else {
        vec4 src = mix(from, to, b) * mask;
        frag_color = src + dst * (1.0 - src.a);
    }
#else
    frag_color = mix(from, to, b) * mask;
#endif
}
"#
        )
    };
}

pub const CROSSFADE_2D_2D_FRAG_SHADER: &str = crossfade_frag_shader!("", "sampler2D", "sampler2D");
pub const CROSSFADE_EXT_EXT_FRAG_SHADER: &str = crossfade_frag_shader!(
    "#extension GL_OES_EGL_image_external_essl3 : require\n",
    "samplerExternalOES",
    "samplerExternalOES"
);
pub const CROSSFADE_2D_EXT_FRAG_SHADER: &str = crossfade_frag_shader!(
    "#extension GL_OES_EGL_image_external_essl3 : require\n",
    "sampler2D",
    "samplerExternalOES"
);
pub const CROSSFADE_EXT_2D_FRAG_SHADER: &str = crossfade_frag_shader!(
    "#extension GL_OES_EGL_image_external_essl3 : require\n",
    "samplerExternalOES",
    "sampler2D"
);

/// The crossfade shaders with framebuffer fetch: `[2D/2D, EXT/EXT, 2D/EXT, EXT/2D]`, first
/// coherent (`GL_EXT_shader_framebuffer_fetch`), then non-coherent.
macro_rules! crossfade_fetch_shaders {
    ($fetch:literal) => {
        [
            crossfade_frag_shader!($fetch, "sampler2D", "sampler2D"),
            crossfade_frag_shader!(
                concat!(
                    "#extension GL_OES_EGL_image_external_essl3 : require\n",
                    $fetch
                ),
                "samplerExternalOES",
                "samplerExternalOES"
            ),
            crossfade_frag_shader!(
                concat!(
                    "#extension GL_OES_EGL_image_external_essl3 : require\n",
                    $fetch
                ),
                "sampler2D",
                "samplerExternalOES"
            ),
            crossfade_frag_shader!(
                concat!(
                    "#extension GL_OES_EGL_image_external_essl3 : require\n",
                    $fetch
                ),
                "samplerExternalOES",
                "sampler2D"
            ),
        ]
    };
}

pub const CROSSFADE_FETCH_FRAG_SHADERS: [&str; 4] = crossfade_fetch_shaders!(
    "#extension GL_EXT_shader_framebuffer_fetch : require\n#define POISE_FETCH 1\n"
);
pub const CROSSFADE_FETCH_NC_FRAG_SHADERS: [&str; 4] = crossfade_fetch_shaders!(
    "#extension GL_EXT_shader_framebuffer_fetch_non_coherent : require\n#define POISE_FETCH 1\n#define POISE_FETCH_NONCOHERENT 1\n"
);

/// Separable Lanczos-2 downscale shader operating in linear `F16` space for alias-free
/// clone thumbnails (Overview, PiP).
pub const LANCZOS2_DOWNSCALE_FRAG_SHADER: &str = r#"#version 300 es
precision highp float;

in vec2 v_uv;

uniform sampler2D u_tex;
uniform vec2 u_texel_step; // (1.0 / src_w, 0.0) for horizontal pass, (0.0, 1.0 / src_h) for vertical
uniform float u_support;   // downscale ratio (>= 1.0); kernel radius = 2.0 * u_support

out vec4 frag_color;

const float PI = 3.14159265358979323846;

float sinc(float x) {
    float ax = abs(x);
    if (ax < 1e-5) {
        return 1.0;
    }
    float px = PI * ax;
    return sin(px) / px;
}

float lanczos2(float x) {
    float ax = abs(x);
    if (ax >= 2.0) {
        return 0.0;
    }
    return sinc(ax) * sinc(ax * 0.5);
}

void main() {
    float ratio = max(u_support, 1.0);
    int radius = int(clamp(ceil(2.0 * ratio), 2.0, 8.0));
    vec4 sum = vec4(0.0);
    float wsum = 0.0;
    for (int i = -8; i <= 8; i++) {
        if (i < -radius || i > radius) {
            continue;
        }
        float offset = float(i);
        float w = lanczos2(offset / ratio);
        vec2 uv = clamp(v_uv + u_texel_step * offset, vec2(0.0), vec2(1.0));
        sum += texture(u_tex, uv) * w;
        wsum += w;
    }
    vec4 res = sum / max(wsum, 1e-5);
    // Clamp minor negative ringing lobes in linear light while preserving HDR headroom > 1.0.
    frag_color = vec4(max(res.rgb, vec3(0.0)), clamp(res.a, 0.0, 1.0));
}
"#;

/// Dual-Kawase downsample shader (5-tap kernel in linear `F16` space).
pub const KAWASE_DOWN_FRAG_SHADER: &str = r#"#version 300 es
precision highp float;

in vec2 v_uv;

uniform sampler2D u_tex;
uniform vec2 u_halfpixel; // 0.5 / dst_size
uniform float u_offset;
uniform vec2 u_uv_min;    // taps stay inside this box: a clip's inside, or the whole texture
uniform vec2 u_uv_max;

out vec4 frag_color;

void main() {
    vec2 off = u_halfpixel * u_offset;
    vec4 sum = texture(u_tex, clamp(v_uv, u_uv_min, u_uv_max)) * 4.0;
    sum += texture(u_tex, clamp(v_uv - off, u_uv_min, u_uv_max));
    sum += texture(u_tex, clamp(v_uv + off, u_uv_min, u_uv_max));
    sum += texture(u_tex, clamp(v_uv + vec2(off.x, -off.y), u_uv_min, u_uv_max));
    sum += texture(u_tex, clamp(v_uv - vec2(off.x, -off.y), u_uv_min, u_uv_max));
    frag_color = sum * 0.125;
}
"#;

/// Dual-Kawase upsample shader (8-tap tent filter in linear `F16` space).
pub const KAWASE_UP_FRAG_SHADER: &str = r#"#version 300 es
precision highp float;

in vec2 v_uv;

uniform sampler2D u_tex;
uniform vec2 u_halfpixel; // 0.5 / dst_size
uniform float u_offset;
uniform vec2 u_uv_min;    // taps stay inside this box: a clip's inside, or the whole texture
uniform vec2 u_uv_max;

out vec4 frag_color;

void main() {
    vec2 hp = u_halfpixel * u_offset;
    vec4 sum = vec4(0.0);
    sum += texture(u_tex, clamp(v_uv + vec2(-hp.x * 2.0, 0.0), u_uv_min, u_uv_max));
    sum += texture(u_tex, clamp(v_uv + vec2(-hp.x,  hp.y), u_uv_min, u_uv_max)) * 2.0;
    sum += texture(u_tex, clamp(v_uv + vec2(0.0,  hp.y * 2.0), u_uv_min, u_uv_max));
    sum += texture(u_tex, clamp(v_uv + vec2( hp.x,  hp.y), u_uv_min, u_uv_max)) * 2.0;
    sum += texture(u_tex, clamp(v_uv + vec2( hp.x * 2.0, 0.0), u_uv_min, u_uv_max));
    sum += texture(u_tex, clamp(v_uv + vec2( hp.x, -hp.y), u_uv_min, u_uv_max)) * 2.0;
    sum += texture(u_tex, clamp(v_uv + vec2(0.0, -hp.y * 2.0), u_uv_min, u_uv_max));
    sum += texture(u_tex, clamp(v_uv + vec2(-hp.x, -hp.y), u_uv_min, u_uv_max)) * 2.0;
    frag_color = sum / 12.0;
}
"#;

/// Blurred backdrop of a window: SceneFX's `blur_effects`, cut to the window's shape with `|∇f|` AA.
pub const BACKDROP_BLUR_FRAG_SHADER: &str = concat!(
    r#"#version 300 es
precision highp float;

in vec2 v_uv;
in vec2 v_local_px;
in vec2 v_screen_uv;

uniform sampler2D u_blur_tex;
uniform float u_opacity;
uniform vec2 u_rect_size;
uniform float u_corner_radius;
uniform float u_squircle_exp;
uniform vec2 u_past; // how far the shape goes on above and below the rect
uniform vec4 u_effects; // brightness, contrast, saturation, noise
uniform vec4 u_blur_uv;  // texture coordinate = screen uv * xy + zw (the target holds a region)

out vec4 frag_color;
"#,
    squircle_sdf_glsl!(),
    r#"
vec3 srgb_to_linear(vec3 c) {
    c = clamp(c, 0.0, 1.0);
    return mix(c / 12.92, pow((c + 0.055) / 1.055, vec3(2.4)), step(0.04045, c));
}

float noise_at(vec2 p) {
    vec3 p3 = fract(vec3(p.xyx) * 1689.1984);
    p3 += dot(p3, p3.yzx + 33.33);
    return fract((p3.x + p3.y) * p3.z) - 0.5;
}

void main() {
    float mask = 1.0;
    if (u_corner_radius > 0.001) {
        float dist = sd_piece(v_local_px, u_rect_size, u_past, u_corner_radius, u_squircle_exp);
        float aa = sdf_aa_halfwidth(dist);
        mask = smoothstep(aa, -aa, dist);
        if (mask <= 0.0005) {
            discard;
        }
    }
    vec3 c = texture(u_blur_tex, clamp(v_screen_uv * u_blur_uv.xy + u_blur_uv.zw, 0.0, 1.0)).rgb;
    c = mix(vec3(dot(c, vec3(0.3086, 0.6094, 0.0820))), c, u_effects.z);
    c = (c - 0.5) * u_effects.y + 0.5;
    c += u_effects.x - 1.0 + noise_at(v_screen_uv) * u_effects.w;
    float a = clamp(u_opacity, 0.0, 1.0) * mask;
    frag_color = vec4(srgb_to_linear(c) * a, a);
}
"#
);

/// Analytical shadow of a rounded window, outside the window only, with exact `|∇f|` interior
/// cutout and smooth 8-tap Gaussian integration.
pub const WINDOW_SHADOW_FRAG_SHADER: &str = concat!(
    r#"#version 300 es
precision highp float;

in vec2 v_uv;
in vec2 v_local_px;
in vec2 v_screen_uv;

uniform vec4 u_color;        // sRGB, unpremultiplied
uniform vec2 u_window_size;
uniform vec2 u_offset;       // of the shadow from the window
uniform float u_blur_radius; // the quad is this much larger than the window on each side
uniform float u_corner_radius;
uniform float u_squircle_exp;

out vec4 frag_color;
"#,
    squircle_sdf_glsl!(),
    r#"
vec3 srgb_to_linear(vec3 c) {
    c = clamp(c, 0.0, 1.0);
    return mix(c / 12.92, pow((c + 0.055) / 1.055, vec3(2.4)), step(0.04045, c));
}

float gaussian(float x, float sigma) {
    return exp(-(x * x) / (2.0 * sigma * sigma)) / (2.5066282746 * sigma);
}

// Approximates the error function, the integral of the gaussian.
vec2 erf(vec2 x) {
    vec2 s = sign(x);
    vec2 a = abs(x);
    x = 1.0 + (0.278393 + (0.230389 + 0.078108 * (a * a)) * a) * a;
    x *= x;
    return s - s / (x * x);
}

// The shadow blurred along x, for one row of the rounded box.
float shadow_row(float x, float y, float sigma, float corner, vec2 half_size) {
    float delta = min(half_size.y - corner - abs(y), 0.0);
    float curved = half_size.x - corner + sqrt(max(0.0, corner * corner - delta * delta));
    vec2 integral = 0.5 + 0.5 * erf((x + vec2(-curved, curved)) * (sqrt(0.5) / sigma));
    return integral.y - integral.x;
}

void main() {
    vec2 in_shadow = v_local_px - u_blur_radius;
    // Exact interior cutout: `dist <= 0` lies inside the window. Use the exact screen-space
    // derivative complement of the window's AA mask so zero shadow bleeds into translucent
    // windows while leaving zero bright seam along rounded corners.
    float win_dist = sd_squircle(in_shadow + u_offset, u_window_size, u_corner_radius, u_squircle_exp);
    float aa = max(length(vec2(dFdx(win_dist), dFdy(win_dist))) * 0.5, 1e-4);
    float outside = smoothstep(0.0, aa * 2.0, win_dist);
    if (outside <= 0.0005) {
        discard;
    }

    vec2 half_size = u_window_size * 0.5;
    vec2 p = in_shadow - half_size;
    float corner = min(u_corner_radius, min(half_size.x, half_size.y));
    float sigma = max(u_blur_radius * 0.5, 0.25);
    float low = clamp(-3.0 * sigma, p.y - half_size.y, p.y + half_size.y);
    float high = clamp(3.0 * sigma, p.y - half_size.y, p.y + half_size.y);
    float dy = (high - low) / 8.0;
    float y = low + dy * 0.5;
    float value = 0.0;
    for (int i = 0; i < 8; i++) {
        value += shadow_row(p.x, p.y - y, sigma, corner, half_size) * gaussian(y, sigma) * dy;
        y += dy;
    }

    // Blended as in sRGB, like the translucent windows (`u_srgb_blend`).
    float a = clamp(u_color.a * value * outside, 0.0, 1.0);
    frag_color = vec4(srgb_to_linear(u_color.rgb * a), 1.0 - srgb_to_linear(vec3(1.0 - a)).r);
}
"#
);

/// Liquid glass material macro supporting both `sampler2D` (SHM) and `samplerExternalOES`
/// (zero-copy DMA-BUF) backing client layer surfaces.
macro_rules! liquid_glass_frag_shader {
    ($ext:literal, $surf_sampler:literal) => {
        concat!(
            "#version 300 es\n",
            $ext,
            r#"precision highp float;

uniform sampler2D u_backdrop_tex;   // what is underneath, sharp, sRGB-encoded
uniform sampler2D u_frost_tex;      // the same, blurred to `frost * frost_radius`
uniform sampler2D u_frost_wide_tex; // and to the whole `frost_radius`
uniform "#,
            $surf_sampler,
            r#" u_surface_tex;    // the client's buffer (2D or External OES DMA-BUF)

uniform vec2 u_output_size;         // (W, H) in physical pixels
uniform vec4 u_sample_box;          // (x0, y0, x1, y1) top-left pixels the backdrop is read in
uniform vec4 u_sharp_uv;            // texture coordinate of the sharp copy = uv * xy + zw
uniform vec4 u_frost_uv;            // the same for both frost copies
uniform vec4 u_surface_rect;        // (x, y, w, h) of the owning surface in top-left pixels
uniform vec4 u_surface_src_uv;      // (u0, v0, u_span, v_span)
uniform int u_has_surface_tex;
uniform int u_surface_y_inverted;

uniform int u_shape_count;
uniform vec4 u_shape_rects[16];     // (x1, y1, x2, y2) in top-left physical pixels
uniform vec4 u_shape_radii[16];     // (tl, tr, br, bl)
uniform float u_shape_feathers[16]; // how far in from the outline the material fades up

// 1: `blur` without `liquid_glass`, only the frosted backdrop. 2: and none where the client is clear.
uniform int u_plain_blur;
uniform int u_has_frost;
uniform float u_frost_reach;        // how much of a pixel the narrow blur managed

uniform int u_surface_kind;         // 0 = convex_squircle, 1 = droplet
uniform float u_bezel;              // width of the sloped rim, physical pixels
uniform float u_thickness;          // height of the slab, physical pixels
uniform float u_contact_angle;      // droplet: the edge's angle to the backdrop, degrees
uniform float u_tail;               // droplet: weight of the gentle part
uniform float u_tail_length;        // droplet: its length, in slab thicknesses
uniform float u_refraction;         // index at the sodium D line
uniform int u_samples;              // spectral taps, 1..16
uniform vec4 u_spectrum[16];        // of each tap: its share of the colour, 1 / index of refraction
uniform float u_reflection;         // weight on the Fresnel term, 1 is physical
uniform float u_reflect_blur;       // 0 sharp reflection .. 1 fully blurred
uniform float u_lensing;            // thin-lens light concentration
uniform float u_frost;              // 0 clear .. 1 scattered over `frost_radius`
uniform float u_absorb;             // Beer-Lambert, neutral
uniform float u_photochromic;       // tone curve: > 0 folds brights down, < 0 darks up, 0 is off
uniform float u_specular;           // strength of the highlight, 0 is none
uniform float u_shine;              // its Blinn-Phong exponent
uniform float u_mask_threshold;     // client alpha above which a pixel is card
uniform vec3 u_fill_color;          // linear
uniform float u_fill_alpha;         // < 0 is the card's own
uniform int u_has_fill_color;       // 0: the card's own
uniform float u_effective_alpha;    // wp_alpha_modifier_v1 * node opacity

out vec4 frag_color;

#define MAX_SPECTRAL 16
const vec3 LIGHT_DIR = vec3(-0.45, -0.65, 0.62);
const vec3 VIEW = vec3(0.0, 0.0, 1.0);
const vec3 INCIDENT = vec3(0.0, 0.0, -1.0);
const float BODY_LIFT = 0.004;
const float SHEEN_LIFT = 0.035;
const float SHEEN_SHADE = 0.18;
const float EDGE_HAIR = 0.22;
const float EDGE_HAIR_W = 1.2;
const float EDGE_GLOW = 0.010;
const float EDGE_GLOW_W = 4.0;
const float EDGE_SHADE = 0.32;
const float EDGE_KEYLINE = 0.28;
const float LIP_PX = 7.0;
const float LIP_W = 5.0;

vec2 buffer_uv(vec2 p, vec4 window) {
    // What is underneath is read only inside the sample box (a clip's inside, else the output).
    p = clamp(p, u_sample_box.xy + 0.5, max(u_sample_box.zw - 0.5, u_sample_box.xy + 0.5));
    vec2 uv = clamp(p / u_output_size, 0.0, 1.0);
    // The copies hold the region this glass reads: `window` maps the output to them.
    return clamp(vec2(uv.x, 1.0 - uv.y) * window.xy + window.zw, 0.0, 1.0);
}

vec3 sharp_at(vec2 p) {
    return texture(u_backdrop_tex, buffer_uv(p, u_sharp_uv)).rgb;
}

vec3 frosted_at(vec2 p) {
    return texture(u_frost_tex, buffer_uv(p, u_frost_uv)).rgb;
}

vec3 frosted_wide_at(vec2 p) {
    return texture(u_frost_wide_tex, buffer_uv(p, u_frost_uv)).rgb;
}

vec3 backdrop_at(vec2 p, float extra_blur) {
    if (u_has_frost == 0) {
        return sharp_at(p);
    }
    vec3 near = frosted_at(p);
    if (u_frost_reach < 0.999) {
        near = mix(sharp_at(p), near, u_frost_reach);
    }
    float t = clamp(extra_blur, 0.0, 1.0);
    if (t <= 0.001) {
        return near;
    }
    return mix(near, frosted_wide_at(p), t);
}

vec3 scattered_at(vec2 p) {
    if (u_has_frost == 0) {
        return sharp_at(p);
    }
    return frosted_wide_at(p);
}

vec3 srgb_to_linear(vec3 c) {
    c = clamp(c, 0.0, 1.0);
    return mix(c / 12.92, pow((c + 0.055) / 1.055, vec3(2.4)), step(0.04045, c));
}

vec3 linear_to_oklab(vec3 c) {
    vec3 lms = vec3(
        dot(c, vec3(0.4122214708, 0.5363325363, 0.0514459929)),
        dot(c, vec3(0.2119034982, 0.6806995451, 0.1073969566)),
        dot(c, vec3(0.0883024619, 0.2817188376, 0.6299787005)));
    lms = pow(max(lms, vec3(0.0)), vec3(1.0 / 3.0));
    return vec3(
        dot(lms, vec3(0.2104542553, 0.7936177850, -0.0040720468)),
        dot(lms, vec3(1.9779984951, -2.4285922050, 0.4505937099)),
        dot(lms, vec3(0.0259040371, 0.7827717662, -0.8086757660)));
}

vec3 oklab_to_linear(vec3 lab) {
    vec3 lms = vec3(
        lab.x + 0.3963377774 * lab.y + 0.2158037573 * lab.z,
        lab.x - 0.1055613458 * lab.y - 0.0638541728 * lab.z,
        lab.x - 0.0894841775 * lab.y - 1.2914855480 * lab.z);
    lms = lms * lms * lms;
    return vec3(
        dot(lms, vec3(4.0767416621, -3.3077115913, 0.2309699292)),
        dot(lms, vec3(-1.2684380046, 2.6097574011, -0.3413193965)),
        dot(lms, vec3(-0.0041960863, -0.7034186147, 1.7076147010)));
}

float soft_limit(float x) {
    float t = exp(-2.0 * x);
    return (1.0 - t) / (1.0 + t);
}

const float CHROMA_CAP = 0.22;
const float GAMUT_KNEE = 0.8;
const float LIFT_CHROMA_MAX = 1.5;
const float VIBRANCY = 1.6;
const float RETAIN = 0.85;
const float LIFT_MIN = 0.3;

float gamut_chroma(float L, vec2 hue) {
    float lo = 0.0;
    float hi = 0.4;
    for (int i = 0; i < 8; i++) {
        float mid = 0.5 * (lo + hi);
        vec3 rgb = oklab_to_linear(vec3(L, hue * mid));
        if (min(rgb.r, min(rgb.g, rgb.b)) >= 0.0 && max(rgb.r, max(rgb.g, rgb.b)) <= 1.0) {
            lo = mid;
        } else {
            hi = mid;
        }
    }
    return lo;
}

vec3 photochromic_tone(vec3 c, float p) {
    vec3 lab = linear_to_oklab(max(c, vec3(0.0)));
    float L0 = max(lab.x, 0.0);
    float L = L0;
    if (p > 0.0) {
        L = L / (1.0 + L / p);
    } else {
        float x = max(1.0 - L, 0.0);
        L = 1.0 - x / (1.0 - p * x);
    }
    float C = length(lab.yz);
    if (C < 0.00001) {
        return clamp(oklab_to_linear(vec3(L, 0.0, 0.0)), 0.0, 1.0);
    }
    vec2 hue = lab.yz / C;
    float rich = smoothstep(0.02, 0.10, C);
    if (p < 0.0) {
        C *= mix(1.0, min(sqrt(L / max(L0, 0.05)), LIFT_CHROMA_MAX), rich);
    }
    C *= mix(1.0, VIBRANCY, rich);
    C = CHROMA_CAP * soft_limit(C / CHROMA_CAP);

    if (p < 0.0) {
        float retained = gamut_chroma(L, hue) / max(C, 0.00001);
        float t = mix(LIFT_MIN, 1.0, smoothstep(0.45, RETAIN, retained));
        L = mix(L0, L, t);
    }

    float lo = gamut_chroma(L, hue);
    float knee = GAMUT_KNEE * lo;
    if (C > knee) {
        float room = max(lo - knee, 0.00001);
        C = knee + room * soft_limit((C - knee) / room);
    }
    return clamp(oklab_to_linear(vec3(L, hue * C)), 0.0, 1.0);
}

vec3 backdrop_linear_at(vec2 p, float extra_blur) {
    return srgb_to_linear(backdrop_at(p, extra_blur));
}

vec3 scattered_linear_at(vec2 p) {
    return srgb_to_linear(scattered_at(p));
}

float shape_corner_radius(vec2 p, vec4 rect, vec4 radii) {
    vec2 c = 0.5 * (rect.xy + rect.zw);
    return p.x < c.x
        ? (p.y < c.y ? radii.x : radii.w)
        : (p.y < c.y ? radii.y : radii.z);
}

float shape_sdf(vec2 p, vec4 rect, vec4 radii) {
    vec2 half_size = 0.5 * (rect.zw - rect.xy);
    vec2 q = p - (rect.xy + half_size);
    float r = min(shape_corner_radius(p, rect, radii),
        min(half_size.x, half_size.y));
    vec2 d = abs(q) - half_size + r;
    return min(max(d.x, d.y), 0.0) + length(max(d, 0.0)) - r;
}

float pick_shape(vec2 p, out vec4 rect, out vec4 radii, out float feather) {
    float best = 1.0e4;
    rect = u_shape_rects[0];
    radii = u_shape_radii[0];
    feather = u_shape_feathers[0];
    for (int i = 0; i < 16; i++) {
        if (i >= u_shape_count) { break; }
        float d = shape_sdf(p, u_shape_rects[i], u_shape_radii[i]);
        if (d < best) {
            best = d;
            rect = u_shape_rects[i];
            radii = u_shape_radii[i];
            feather = u_shape_feathers[i];
        }
    }
    return best;
}

// The client's own pixel at `p`, premultiplied sRGB. Clear outside its surface.
vec4 client_at(vec2 p) {
    vec2 suv = (p - u_surface_rect.xy) / max(u_surface_rect.zw, vec2(1.0));
    if (suv.x < 0.0 || suv.y < 0.0 || suv.x > 1.0 || suv.y > 1.0) {
        return vec4(0.0);
    }
    suv = u_surface_src_uv.xy + suv * u_surface_src_uv.zw;
    return texture(u_surface_tex, vec2(suv.x, u_surface_y_inverted != 0 ? 1.0 - suv.y : suv.y));
}

// The client alpha from which a blur shows in full (`blur_ignore_transparent`). Below it the blur
// fades with the alpha: a hard limit would give jagged corners, and a blur that jumps in and out
// while a client fades. It is low, so that a faint tint keeps its whole blur.
const float BLUR_FULL_ALPHA = 0.05;

const float SLAB_STOP_BLEND = 0.5;
vec2 slab_exit(vec2 p, vec2 off, vec4 rect, vec4 radii) {
    float reach = 1.0 + SLAB_STOP_BLEND;
    float e = reach;
    if (shape_sdf(p + off * reach, rect, radii) > 0.0) {
        float lo = 0.0;
        float hi = reach;
        for (int i = 0; i < 7; i++) {
            float mid = 0.5 * (lo + hi);
            if (shape_sdf(p + off * mid, rect, radii) <= 0.0) {
                lo = mid;
            } else {
                hi = mid;
            }
        }
        e = lo;
    }
    float h = max(SLAB_STOP_BLEND - abs(1.0 - e), 0.0) / SLAB_STOP_BLEND;
    float m = min(1.0, e) - h * h * SLAB_STOP_BLEND * 0.25;
    return p + off * m;
}

float rim_distance(float s) {
    return (abs(s - 2.0) + abs(s) + abs(s + 2.0)) / 3.0;
}

float profile_from_t(float t) {
    t = clamp(t, 0.0, 1.0);
    float u = 1.0 - t;
    return u_thickness * pow(max(1.0 - u * u * u * u, 0.0), 0.25);
}

float smooth_field(vec2 p, vec4 rect, vec4 radii) {
    float e = max(shape_corner_radius(p, rect, radii) * 0.62, 0.5);
    vec4 u = vec4(p - rect.xy, rect.zw - p) / e + 1.0;
    float m = min(min(u.x, u.y), min(u.z, u.w));
    if (m <= 0.05) {
        return (m - 1.0) * e;
    }
    vec4 a = 1.0 / (u * u);
    return (inversesqrt(a.x + a.y + a.z + a.w) - 1.0) * e;
}

void main() {
    vec2 p = vec2(gl_FragCoord.x, u_output_size.y - gl_FragCoord.y);
    vec4 s_rect;
    vec4 s_radii;
    float s_feather;
    float d = pick_shape(p, s_rect, s_radii, s_feather);

    // True screen-space derivative |∇f| edge coverage.
    float aa = max(length(vec2(dFdx(d), dFdy(d))) * 0.5, 1e-4);
    float cov = 1.0 - smoothstep(-aa, aa, d);
    if (cov <= 0.0) {
        discard;
    }
    if (u_plain_blur != 0) {
        float ba = u_effective_alpha * cov;
        if (s_feather > 0.0) {
            ba *= smoothstep(0.0, s_feather, -d);
        }
        if (u_plain_blur == 2) {
            ba *= clamp(client_at(p).a / BLUR_FULL_ALPHA, 0.0, 1.0);
        }
        frag_color = vec4(srgb_to_linear(frosted_at(p)) * ba, ba);
        return;
    }

    const float en = 1.0;
    vec2 on = vec2(shape_sdf(p + vec2(en, 0.0), s_rect, s_radii) - shape_sdf(p - vec2(en, 0.0), s_rect, s_radii),
        shape_sdf(p + vec2(0.0, en), s_rect, s_radii) - shape_sdf(p - vec2(0.0, en), s_rect, s_radii));
    on = on / max(length(on), 0.0001);
    float d_in = max(-d, 0.0);

    float h0, lap;
    vec2 grad;
    float slab_top = max(u_thickness, 1.0);
    if (u_surface_kind == 1) {
        float H = max(u_thickness, 1.0);
        float ta = clamp(u_tail, 0.0, 0.95);
        float theta = radians(clamp(u_contact_angle, 1.0, 89.5));
        float W = max(smooth_field(0.5 * (s_rect.xy + s_rect.zw), s_rect, s_radii), 1.0);
        float A = H;
        float l2 = max(u_tail_length * H, 1.0);
        float q2 = exp(-2.0 * W / l2);
        float r2 = 2.0 * exp(-W / l2) / (1.0 + q2);
        float tail_slope = ta * A * ((1.0 - q2) / (1.0 + q2)) / l2;
        float l = (1.0 - ta) * A / max(tan(theta) - tail_slope, 0.1 * tan(theta));
        l = max(l, 0.05);
        const float he = 1.5;
        vec2 tap[5];
        tap[0] = p;
        tap[1] = p + vec2(he, 0.0);
        tap[2] = p - vec2(he, 0.0);
        tap[3] = p + vec2(0.0, he);
        tap[4] = p - vec2(0.0, he);
        const float RIM_HANDOFF = 3.0;
        float f[5];
        float g[5];
        for (int i = 0; i < 5; i++) {
            f[i] = smooth_field(tap[i], s_rect, s_radii);
            float de = -shape_sdf(tap[i], s_rect, s_radii);
            g[i] = mix(f[i], de, exp(-max(de, 0.0) / RIM_HANDOFF));
        }
        vec2 gs = vec2(g[1] - g[2], g[3] - g[4]) / (2.0 * he);
        float D = g[0];
        float q1 = exp(-2.0 * W / l);
        float a1 = exp(-D / l);
        float b1 = exp(-(2.0 * W - D) / l);
        float a2 = exp(-D / l2);
        float b2 = exp(-(2.0 * W - D) / l2);
        float c1 = (a1 + b1) / (1.0 + q1);
        float c2 = (a2 + b2) / (1.0 + q2);
        float s1 = (a1 - b1) / ((1.0 + q1) * l);
        float s2 = (a2 - b2) / ((1.0 + q2) * l2);
        h0 = max(A * (1.0 - (1.0 - ta) * c1 - ta * c2), 0.0);
        float dz = A * ((1.0 - ta) * s1 + ta * s2);
        float ddz = -A * ((1.0 - ta) * c1 / (l * l) + ta * c2 / (l2 * l2));
        float r1 = 2.0 * exp(-W / l) / (1.0 + q1);
        slab_top = max(A * (1.0 - (1.0 - ta) * r1 - ta * r2), 1.0);
        grad = dz * gs;
        float lap_s = (f[1] + f[2] + f[3] + f[4] - 4.0 * f[0]) / (he * he);
        lap = ddz * dot(gs, gs) + dz * lap_s;
    } else {
        float b = max(u_bezel, 0.5);
        float f0 = smooth_field(p, s_rect, s_radii);
        float s = rim_distance(f0);
        float t = s / b;
        const float dt = 0.02;
        if (t - dt >= 1.0) {
            h0 = u_thickness;
            grad = vec2(0.0);
            lap = 0.0;
        } else {
            const float he = 4.0;
            float fxp = smooth_field(p + vec2(he, 0.0), s_rect, s_radii);
            float fxm = smooth_field(p - vec2(he, 0.0), s_rect, s_radii);
            float fyp = smooth_field(p + vec2(0.0, he), s_rect, s_radii);
            float fym = smooth_field(p - vec2(0.0, he), s_rect, s_radii);
            vec2 gs = vec2(rim_distance(fxp) - rim_distance(fxm),
                rim_distance(fyp) - rim_distance(fym)) / (2.0 * he);
            float lap_s = (fxp + fxm + fyp + fym - 4.0 * f0) / (he * he);

            float z0 = profile_from_t(t);
            float zp = profile_from_t(t + dt);
            float zm = profile_from_t(t - dt);
            float dz = (zp - zm) / (2.0 * dt);
            float ddz = (zp + zm - 2.0 * z0) / (dt * dt);

            h0 = z0;
            grad = dz * gs / b;
            lap = ddz * dot(gs, gs) / (b * b) + dz * lap_s / b;
        }
    }

    vec3 n = normalize(vec3(-grad, 1.0));

    float depth = clamp(h0 / slab_top, 0.0, 1.0);
    if (u_surface_kind == 1) {
        float u = 1.0 - depth;
        depth = 1.0 - u * u * u * u;
    }
    float depth_blur = clamp(u_frost * mix(0.45, 1.0, depth) * 2.2, 0.0, 1.0);

    vec2 ps = p - on * LIP_PX * exp(-d_in / LIP_W);
    vec3 trans;
    if (grad == vec2(0.0) && d_in > 5.0 * LIP_W) {
        trans = backdrop_linear_at(p, depth_blur);
    } else {
        trans = vec3(0.0);
        for (int i = 0; i < MAX_SPECTRAL; i++) {
            if (i >= u_samples) { break; }
            vec3 r = refract(INCIDENT, n, u_spectrum[i].a);
            trans += u_spectrum[i].rgb * backdrop_linear_at(slab_exit(ps, r.xy * (h0 / -r.z), s_rect, s_radii), depth_blur);
        }
    }

    trans *= clamp(1.0 - u_lensing * lap * 6.0, 0.45, 2.2);
    trans *= exp(-u_absorb);

    if (u_photochromic != 0.0) {
        trans = photochromic_tone(trans, u_photochromic);
    }

    vec3 body = trans;
    float ca = 1.0;
    vec3 card_rgb = trans;
    if (u_has_surface_tex != 0) {
        vec4 client = client_at(p);
        ca = clamp(client.a, 0.0, 1.0);
        card_rgb = srgb_to_linear(client.rgb / max(ca, 0.001));
    } else if (u_fill_alpha < 0.0) {
        ca = 0.0;
    }
    if (ca > 0.001) {
        float fill_weight = smoothstep(u_mask_threshold - 0.12, u_mask_threshold + 0.12, ca);
        vec3 fc = u_has_fill_color != 0 ? u_fill_color : card_rgb;
        float fa = u_fill_alpha < 0.0 ? ca : u_fill_alpha;
        body = mix(trans, fc, clamp(fa, 0.0, 1.0) * fill_weight);
    }

    {
        vec2 half_size = max(0.5 * (s_rect.zw - s_rect.xy), vec2(1.0));
        vec2 q = (p - 0.5 * (s_rect.xy + s_rect.zw)) / half_size;
        float g = dot(q, -normalize(LIGHT_DIR.xy));
        body += SHEEN_LIFT * (1.0 - smoothstep(-1.0, 0.7, g));
        body *= 1.0 - SHEEN_SHADE * smoothstep(-0.1, 1.0, g);
    }

    {
        float facing = dot(on, normalize(LIGHT_DIR.xy));
        float lit = max(facing, 0.0);
        float dark = max(-facing, 0.0);
        float hair = exp(-d_in / EDGE_HAIR_W);
        float glow = exp(-d_in / EDGE_GLOW_W);
        body *= 1.0 - EDGE_SHADE * glow * dark - EDGE_KEYLINE * hair * dark * dark;
        body += EDGE_HAIR * hair * lit * lit * lit + EDGE_GLOW * glow * lit * lit;
    }

    float f0 = pow((1.0 - u_refraction) / (1.0 + u_refraction), 2.0);
    float fres = f0 + (1.0 - f0) * pow(clamp(1.0 - n.z, 0.0, 1.0), 5.0);

    vec3 rv = reflect(INCIDENT, n);
    float refl_mask = smoothstep(0.0, 0.5, -rv.z);

    vec3 glass = body;
    float refl_weight = clamp(fres * u_reflection * refl_mask, 0.0, 1.0);
    if (refl_weight > 0.0) {
        vec3 env = scattered_linear_at(p);
        float hit_dist = min(h0 / max(-rv.z, 0.05), max(u_bezel, 1.0) * 1.5);
        vec2 hit = p + rv.xy * hit_dist;
        env = mix(env, srgb_to_linear(mix(sharp_at(hit), scattered_at(hit), u_reflect_blur)), refl_mask);
        glass = mix(body, env, refl_weight);
    }

    glass += BODY_LIFT;

    vec3 l = normalize(LIGHT_DIR);
    if (u_specular > 0.0) {
        glass += pow(max(dot(n, normalize(l + VIEW)), 0.0), max(u_shine, 1.0)) * u_specular;
    }

    float a = u_effective_alpha * cov;
    if (s_feather > 0.0) {
        a *= smoothstep(0.0, s_feather, -d);
    }

    frag_color = vec4(glass * a, a);
}
"#
        )
    };
}

/// Liquid glass shader for standard `sampler2D` (SHM / offscreen) client surfaces.
pub const LIQUID_GLASS_FRAG_SHADER: &str = liquid_glass_frag_shader!("", "sampler2D");

/// Liquid glass shader for zero-copy DMA-BUF (`samplerExternalOES`) client layer surfaces.
pub const LIQUID_GLASS_EXT_FRAG_SHADER: &str = liquid_glass_frag_shader!(
    "#extension GL_OES_EGL_image_external_essl3 : require\n",
    "samplerExternalOES"
);

/// Full-screen copy of the linear scene as sRGB: the backdrop `LIQUID_GLASS_FRAG_SHADER` reads.
pub const ENCODE_SRGB_FRAG_SHADER: &str = r#"#version 300 es
precision highp float;

in vec2 v_uv;

uniform sampler2D u_tex;

out vec4 frag_color;

void main() {
    vec3 c = clamp(texture(u_tex, v_uv).rgb, 0.0, 1.0);
    vec3 srgb = mix(c * 12.92, 1.055 * pow(c, vec3(1.0 / 2.4)) - 0.055, step(vec3(0.0031308), c));
    frag_color = vec4(srgb, 1.0);
}
"#;

/// Raw linear `F16` blit copy shader (keeps and puts back the scene around a damage slice).
pub const COPY_LINEAR_FRAG_SHADER: &str = r#"#version 300 es
precision highp float;

in vec2 v_uv;

uniform sampler2D u_tex;

out vec4 frag_color;

void main() {
    frag_color = texture(u_tex, v_uv);
}
"#;

/// Batched vector glyph atlas fragment shader (outputs premultiplied linear `F16`).
pub const TEXT_GLYPH_FRAG_SHADER: &str = r#"#version 300 es
precision highp float;

in vec2 v_uv;
in float v_color;

uniform sampler2D u_atlas;
uniform vec4 u_color;   // Linear RGBA (unpremultiplied)
uniform float u_opacity;

out vec4 frag_color;

vec3 srgb_to_linear(vec3 c) {
    return mix(c / 12.92, pow((c + 0.055) / 1.055, vec3(2.4)), step(vec3(0.04045), c));
}

void main() {
    vec4 texel = texture(u_atlas, v_uv);
    float glyph_a = texel.a;
    if (glyph_a <= 0.004) {
        discard;
    }
    if (v_color > 0.5) {
        // Colour glyph: premultiplied sRGB texels; keep their colour, fade with the label.
        vec3 straight = srgb_to_linear(clamp(texel.rgb / glyph_a, 0.0, 1.0));
        float ca = clamp(u_color.a * u_opacity * glyph_a, 0.0, 1.0);
        frag_color = vec4(straight * ca, ca);
        return;
    }
    float a = clamp(u_color.a * u_opacity * glyph_a, 0.0, 1.0);
    frag_color = vec4(u_color.rgb * a, a);
}
"#;

/// Final linear `F16` -> output OETF presentation shader with full `OutputColorTransform`
/// (3×3 gamut matrix, ITU-R BT.2408 Hermite knee tone-mapping, sRGB / Gamma22 / Gamma28 / BT.1886 /
/// ST 2084 PQ / HLG / ExtendedLinear / Power OETFs) and Interleaved Gradient Noise (IGN)
/// triangular dithering before 8-bit/10-bit quantization.
pub const TONEMAP_PRESENT_FRAG_SHADER: &str = r#"#version 300 es
precision highp float;

in vec2 v_uv;

uniform sampler2D u_scene_tex;
uniform int u_flip_y;
// OutputColorTransform uniforms.
uniform int u_dst_tf;         // TransferFunction::shader_code() (0 = sRGB, 4 = PQ, 5 = HLG, ...)
uniform float u_power_exp;    // TransferFunction::power_exponent()
uniform int u_is_sdr;         // 1 when targeting SDR (content as it is; above white clips)
uniform float u_src_peak_ref; // scene peak in reference-white units
uniform float u_dst_peak_ref; // output peak in reference-white units
uniform float u_encode_scale; // ref_white_to_encoded_scale()
uniform mat3 u_gamut_mat;     // working primaries -> dst primaries
uniform int u_display_curve;  // 1: a PQ/HLG screen; show SDR light with gamma 2.2 (`sdr_display_light`)
uniform int u_ramp_size;      // > 0: gamma-control ramp, applied to the sRGB codes
uniform sampler2D u_ramp_tex; // u_ramp_size x 1
uniform float u_quant_steps;  // 255.0 for 8-bit, 1023.0 for 10-bit, <= 0.0 disables dithering

out vec4 frag_color;

const float PQ_M1 = 2610.0 / 16384.0;
const float PQ_M2 = (2523.0 / 4096.0) * 128.0;
const float PQ_C1 = 3424.0 / 4096.0;
const float PQ_C2 = (2413.0 / 4096.0) * 32.0;
const float PQ_C3 = (2392.0 / 4096.0) * 32.0;

const float HLG_A = 0.17883277;
const float HLG_B = 1.0 - 4.0 * 0.17883277;
const float HLG_C = 0.55991073;

float srgb_oetf_ch(float c) {
    float s = sign(c);
    float a = abs(c);
    float out_v = (a <= 0.0031308) ? (a * 12.92) : (1.055 * pow(max(a, 1e-6), 1.0 / 2.4) - 0.055);
    return s * out_v;
}

float pq_oetf_ch(float y) {
    float c = clamp(y, 0.0, 1.0);
    if (c <= 0.0) return 0.0;
    float yp = pow(c, PQ_M1);
    return pow((PQ_C1 + PQ_C2 * yp) / (1.0 + PQ_C3 * yp), PQ_M2);
}

float hlg_oetf_ch(float e) {
    float c = clamp(e, 0.0, 1.0);
    if (c <= 1.0 / 12.0) {
        return sqrt(3.0 * c);
    }
    return HLG_A * log(12.0 * c - HLG_B) + HLG_C;
}

float mirrored_pow(float v, float e) {
    if (v == 0.0) return 0.0;
    return sign(v) * pow(abs(v), e);
}

vec3 ramp_at(vec3 code) {
    if (u_ramp_size <= 0) return code;
    float n = float(u_ramp_size);
    vec3 at = (clamp(code, 0.0, 1.0) * (n - 1.0) + 0.5) / n;
    return vec3(
        texture(u_ramp_tex, vec2(at.r, 0.5)).r,
        texture(u_ramp_tex, vec2(at.g, 0.5)).g,
        texture(u_ramp_tex, vec2(at.b, 0.5)).b);
}

// Working-space light as an SDR screen shows it: sRGB code, gamma ramp, gamma 2.2. Light above SDR
// white keeps its value (times what the ramp does to white).
vec3 display_light(vec3 lin) {
    vec3 a = abs(lin);
    vec3 code = vec3(srgb_oetf_ch(min(a.r, 1.0)), srgb_oetf_ch(min(a.g, 1.0)), srgb_oetf_ch(min(a.b, 1.0)));
    vec3 light = pow(max(ramp_at(code), vec3(0.0)), vec3(2.2));
    return sign(lin) * light * max(a, vec3(1.0));
}

vec3 encode_transfer(vec3 rgb, int code, float power_exp) {
    if (code == 0) {
        return vec3(srgb_oetf_ch(rgb.r), srgb_oetf_ch(rgb.g), srgb_oetf_ch(rgb.b));
    } else if (code == 1) {
        return vec3(mirrored_pow(rgb.r, 1.0 / 2.2), mirrored_pow(rgb.g, 1.0 / 2.2), mirrored_pow(rgb.b, 1.0 / 2.2));
    } else if (code == 2) {
        return vec3(mirrored_pow(rgb.r, 1.0 / 2.8), mirrored_pow(rgb.g, 1.0 / 2.8), mirrored_pow(rgb.b, 1.0 / 2.8));
    } else if (code == 3) {
        return vec3(mirrored_pow(rgb.r, 1.0 / 2.4), mirrored_pow(rgb.g, 1.0 / 2.4), mirrored_pow(rgb.b, 1.0 / 2.4));
    } else if (code == 4) {
        return vec3(pq_oetf_ch(rgb.r), pq_oetf_ch(rgb.g), pq_oetf_ch(rgb.b));
    } else if (code == 5) {
        return vec3(hlg_oetf_ch(rgb.r), hlg_oetf_ch(rgb.g), hlg_oetf_ch(rgb.b));
    } else if (code == 6) {
        return rgb;
    } else {
        float inv = 1.0 / max(power_exp, 1.0);
        return vec3(mirrored_pow(rgb.r, inv), mirrored_pow(rgb.g, inv), mirrored_pow(rgb.b, inv));
    }
}

float tonemap_bt2408_scalar(float x, float src_peak, float dst_peak) {
    float v = max(x, 0.0);
    if (src_peak <= dst_peak * 1.0001 || dst_peak <= 0.0) {
        return min(v, max(dst_peak, 0.0));
    }
    float max_lum = clamp(dst_peak / src_peak, 0.01, 1.0);
    float ks = clamp(1.5 * max_lum - 0.5, 0.0, max_lum * 0.85);
    if (dst_peak > 1.001) {
        // With headroom above SDR white, SDR content next to a highlight keeps its brightness.
        ks = max(ks, min(1.0 / src_peak, max_lum * 0.95));
    }
    float e = clamp(v / src_peak, 0.0, 1.0);
    float mapped;
    if (e <= ks) {
        mapped = e;
    } else {
        float t = clamp((e - ks) / max(1.0 - ks, 1e-6), 0.0, 1.0);
        float t2 = t * t;
        float t3 = t2 * t;
        float h00 = 2.0 * t3 - 3.0 * t2 + 1.0;
        float h10 = t3 - 2.0 * t2 + t;
        float h01 = -2.0 * t3 + 3.0 * t2;
        mapped = clamp(h00 * ks + h10 * (1.0 - ks) + h01 * max_lum, ks, max_lum);
    }
    return mapped * src_peak;
}

vec3 tonemap_bt2408_rgb(vec3 rgb, float src_peak, float dst_peak) {
    float max_c = max(max(rgb.r, rgb.g), rgb.b);
    if (max_c <= 1e-6) {
        return vec3(0.0);
    }
    float mapped_max = tonemap_bt2408_scalar(max_c, src_peak, dst_peak);
    return max(rgb * (mapped_max / max_c), vec3(0.0));
}

// Jimenez Interleaved Gradient Noise (IGN) mapped to a zero-mean triangular PDF in [-1, 1].
float ign(vec2 p) {
    return fract(52.9829189 * fract(dot(p, vec2(0.06711056, 0.00583715))));
}

vec3 triangular_dither(vec2 frag_xy, float quant_steps) {
    // Channel-decorrelated triangular PDF noise in [-1, 1] scaled to +-0.75 LSB so dark gradients
    // break up smoothly without shifting exact 0.0 black or 1.0 white.
    float n0 = ign(frag_xy) + ign(frag_xy + vec2(17.0, 31.0)) - 1.0;
    float n1 = ign(frag_xy + vec2(5.0, 13.0)) + ign(frag_xy + vec2(23.0, 7.0)) - 1.0;
    float n2 = ign(frag_xy + vec2(11.0, 29.0)) + ign(frag_xy + vec2(37.0, 19.0)) - 1.0;
    return vec3(n0, n1, n2) * (0.75 / quant_steps);
}

void main() {
    vec2 uv = u_flip_y != 0 ? vec2(v_uv.x, 1.0 - v_uv.y) : v_uv;
    vec3 lin = texture(u_scene_tex, uv).rgb;
    if (u_display_curve != 0) {
        lin = display_light(lin);
    }
    vec3 rgb = u_gamut_mat * lin;

    if (u_dst_tf != 6) {
        rgb = max(rgb, vec3(0.0));
    }

    vec3 mapped;
    if (u_src_peak_ref > u_dst_peak_ref * 1.001) {
        mapped = tonemap_bt2408_rgb(rgb, u_src_peak_ref, u_dst_peak_ref);
    } else {
        // SDR content shows as it is, as SwayFX does: a client's full white is 255. On SDR,
        // light above white (bright glass highlights) clips per channel in the encode.
        mapped = rgb;
    }

    vec3 encoded = encode_transfer(mapped * u_encode_scale, u_dst_tf, u_power_exp);

    if (u_quant_steps > 1.0 && u_dst_tf != 6) {
        vec3 clamped = clamp(encoded, 0.0, 1.0);
        // Gate dithering off at exact 0.0 black and 1.0 white endpoints.
        vec3 interior = step(vec3(1e-5), clamped) * step(clamped, vec3(1.0 - 1e-5));
        encoded = clamp(clamped + triangular_dither(gl_FragCoord.xy, u_quant_steps) * interior, 0.0, 1.0);
    }

    frag_color = vec4(encoded, 1.0);
}
"#;

#[cfg(test)]
mod tests {
    use super::*;

    /// Every solid and ring on screen pays for what these hold: 3 % of the GPU time of a drag, when
    /// they had the heavier sides.
    #[test]
    fn only_a_ring_with_heavier_sides_has_the_code_for_them() {
        for plain in [
            SOLID_SQUIRCLE_FRAG_SHADER,
            SOLID_FETCH_FRAG_SHADER,
            SOLID_FETCH_NC_FRAG_SHADER,
        ] {
            assert!(!plain.contains("u_heavy"));
        }
        assert!(SOLID_HEAVY_FRAG_SHADER.contains("u_heavy"));
    }
}
