//! GLES 3.00 ES shader sources for Poise's linear-light `F16` compositor pipeline.
//!
//! Includes:
//! - Unit-quad vertex shader mapping top-left logical/physical rects to GL NDC.
//! - $C^2$ superellipse squircle solid fill & Oklch border shader with 1px inner specular rim.
//! - Client surface texture shader (`TEXTURE_2D` + `TEXTURE_EXTERNAL_OES`) with sRGB->linear
//!   decoding, `wp-viewporter` source UV cropping, and $C^2$ squircle SDF clipping.
//! - Dual-Kawase downsample & upsample pyramid shaders operating in linear `F16` space.
//! - The SceneFX `liquid_glass` material and fill key, driven by
//!   `wlrfx-background-effect-shape-v1` v2 + `wp-alpha-modifier-v1`.
//! - Linear `F16` -> sRGB output presentation shader with highlight roll-off.

/// Vertex shader mapping a `[0, 1]^2` unit quad to `u_rect = (x, y, w, h)` in top-left pixels.
pub const QUAD_VERT_SHADER: &str = r#"#version 300 es
precision highp float;

layout(location = 0) in vec2 a_pos;

uniform vec4 u_rect;        // (x, y, w, h) in top-left physical pixels
uniform vec2 u_output_size; // (W, H) in physical pixels

out vec2 v_uv;        // [0, 1] top-left -> bottom-right inside quad
out vec2 v_local_px;  // [0..w, 0..h] in pixels inside quad
out vec2 v_screen_uv; // [0, 1] bottom-up FBO texture coordinate

void main() {
    vec2 px = u_rect.xy + a_pos * u_rect.zw;
    vec2 norm = px / max(u_output_size, vec2(1.0));
    vec2 ndc = vec2(norm.x * 2.0 - 1.0, 1.0 - norm.y * 2.0);
    gl_Position = vec4(ndc, 0.0, 1.0);
    v_uv = a_pos;
    v_local_px = a_pos * u_rect.zw;
    v_screen_uv = vec2(norm.x, 1.0 - norm.y);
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

/// $C^2$ squircle solid fill and Oklch window border shader (outputs premultiplied linear `F16`).
pub const SOLID_SQUIRCLE_FRAG_SHADER: &str = r#"#version 300 es
precision highp float;

in vec2 v_uv;
in vec2 v_local_px;
in vec2 v_screen_uv;

uniform vec4 u_color;         // Linear RGBA (unpremultiplied)
uniform vec2 u_rect_size;     // (w, h) in pixels
uniform float u_corner_radius;
uniform float u_squircle_exp; // ~3.2 for C^2 squircle, 2.0 for circular
uniform float u_opacity;
uniform float u_rim_highlight;    // subtle 1px inner top specular rim on rounded borders
uniform float u_border_thickness; // <= 0.0: solid fill; > 0.0: hollow C^2 squircle outline ring

out vec4 frag_color;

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

void main() {
    float dist = sd_squircle(v_local_px, u_rect_size, u_corner_radius, u_squircle_exp);
    float mask = smoothstep(0.65, -0.65, dist);
    if (u_border_thickness > 0.001) {
        float inner_mask = smoothstep(-u_border_thickness - 0.65, -u_border_thickness + 0.65, dist);
        mask *= inner_mask;
    }
    if (mask <= 0.0005) {
        discard;
    }

    vec3 rgb = u_color.rgb;
    if (u_rim_highlight > 0.001 && (u_corner_radius > 0.5 || u_border_thickness > 0.001)) {
        // Subtle 1px HiDPI inner specular highlight biased toward the top edge.
        float rim = smoothstep(-2.0, -0.4, dist) * smoothstep(0.4, -0.4, dist);
        float top_bias = mix(1.0, 0.25, clamp(v_uv.y, 0.0, 1.0));
        rgb += vec3(u_rim_highlight * rim * top_bias);
    }

    float a = clamp(u_color.a * u_opacity * mask, 0.0, 1.0);
    frag_color = vec4(rgb * a, a);
}
"#;

/// SceneFX's fill key: takes the colour a client paints only to mark its card back out of the
/// client's premultiplied pixel, so the glass underneath shows. Shared by both surface shaders.
macro_rules! fill_key_glsl {
    () => {
        r#"
// Straight sRGB and the alpha it is painted at. Tolerance 0 is off.
uniform vec4 u_fill_key;
uniform float u_fill_key_tolerance;
uniform float u_fill_key_ramp;

// The key's own antialiased edge.
//
// Where the card's outline crosses a pixel, the client composited the key at
// the fraction s of the pixel the card covers over whatever lay under the
// card there: nothing on the transparent apron, black on a lock or greeter
// scrim. So C = s * K + (1 - s * K.a) * U with U black at some alpha, and
// C.rgb = s * K.rgb exactly. Projected onto K that gives s, and the pixel
// minus the key's share is U at alpha C.a - s * K.a: the apron's nothing or
// the scrim's black, drawn as they would have been with no card.
//
// Left alone, as before, these pixels kept s * K and drew a ring of partly
// covered key around the card: dark dots along every rounded corner, on the
// rim the material has already antialiased itself. A pixel with anything
// else in it (a glyph, a hairline, a shadow) is off the K axis or lighter
// than s * K allows and is returned as it is.
vec4 fill_key_edge(vec4 c, vec4 k) {
    // Over nothing, the common case: alpha is the only channel with the
    // precision to give s (the key is dark, so its premultiplied colour is a
    // dozen 8-bit steps), and the colour only has to agree with it.
    float s = clamp(c.a / k.a, 0.0, 1.0);
    vec3 rest = c.rgb - s * k.rgb;
    float off_axis = max(max(abs(rest.r), abs(rest.g)), abs(rest.b));
    float keep = smoothstep(u_fill_key_tolerance, u_fill_key_tolerance * 3.0, off_axis);
    if (keep < 1.0) {
        return c * keep;
    }
    // Over a black scrim: the scrim adds alpha and no colour, so s comes from
    // the colour instead, and what is left is the scrim at its own alpha.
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

// The client's pixel, with the keyed fill taken out from under it.
//
// On the card, everything the client drew went over the key: its buffer
// holds C = F + K * (1 - F.a), premultiplied, where K is the key and F is
// what was drawn on the card - a fill, a glyph, a hover. K is known, so F is
// recovered exactly:
//
//   F.a   = (C.a - K.a) / (1 - K.a)
//   F.rgb = C.rgb - K.rgb * (1 - F.a)
//
// and drawn over the effect as if the card had no fill at all. A pixel that
// is the key and nothing else has F = 0 and contributes nothing, which is
// what the key always did. Before this only exact key pixels were dropped,
// so every fill on the card arrived pre-mixed with the key's tint: on dark
// glass that hid, on light glass it showed as a grey patch under every tile
// and hover.
//
// Off the card - the transparent apron, a scrim below the key's alpha -
// nothing was drawn over the key and the pixel is left as it is.
//
// Read before the node's own alpha and corner terms, because those are the
// compositor's and the key describes what the client committed.
vec4 fill_key_unmix(vec4 c) {
    if (u_fill_key_tolerance <= 0.0) {
        return c;
    }
    vec4 k = vec4(u_fill_key.rgb * u_fill_key.a, u_fill_key.a);
    float below = k.a - u_fill_key_tolerance;
    if (c.a < below) {
        vec4 edge = fill_key_edge(c, k);
        // Under the key's alpha the un-mix below is exactly nothing (no
        // alpha over the key's), so the ramp is a fade of the edge's answer
        // to zero as the alpha climbs to where the un-mix takes over.
        if (u_fill_key_ramp <= 0.0) {
            return edge;
        }
        return edge * (1.0 - smoothstep(below - u_fill_key_ramp, below, c.a));
    }
    // The 8-bit round trip leaves an exact key pixel a step or two off, which
    // would un-mix into a faint speck: those snap to nothing, and the ramp to
    // three times the radius keeps an antialiased edge from stepping.
    vec4 d = abs(c - k);
    float dist = max(max(d.r, d.g), max(d.b, d.a));
    float fa = clamp((c.a - k.a) / max(1.0 - k.a, 0.0001), 0.0, 1.0);
    vec3 frgb = clamp(c.rgb - k.rgb * (1.0 - fa), vec3(0.0), vec3(fa));
    return vec4(frgb, fa) * smoothstep(u_fill_key_tolerance, u_fill_key_tolerance * 3.0, dist);
}
"#
    };
}

/// Client surface texture shader (`sampler2D`) with sRGB->linear decoding, `wp-viewporter`
/// source UV crop, and $C^2$ squircle SDF clipping.
pub const SURFACE_TEX_2D_FRAG_SHADER: &str = concat!(
    r#"#version 300 es
precision highp float;

in vec2 v_uv;
in vec2 v_local_px;
in vec2 v_screen_uv;

uniform sampler2D u_tex;
uniform vec4 u_src_uv;        // (u0, v0, u_span, v_span)
uniform int u_y_inverted;
uniform int u_opaque;
uniform int u_srgb_blend;
uniform vec2 u_rect_size;
uniform float u_corner_radius;
uniform float u_squircle_exp;
uniform float u_opacity;

out vec4 frag_color;

vec3 srgb_to_linear(vec3 c) {
    vec3 clamped = clamp(c, 0.0, 1.0);
    vec3 lo = clamped / 12.92;
    vec3 hi = pow(max((clamped + 0.055) / 1.055, vec3(1e-6)), vec3(2.4));
    return mix(lo, hi, step(vec3(0.04045), clamped));
}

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

"#,
    fill_key_glsl!(),
    r#"
void main() {
    float mask = 1.0;
    if (u_corner_radius > 0.001) {
        float dist = sd_squircle(v_local_px, u_rect_size, u_corner_radius, u_squircle_exp);
        mask = smoothstep(0.65, -0.65, dist);
        if (mask <= 0.0005) {
            discard;
        }
    }

    vec2 uv = u_src_uv.xy + v_uv * u_src_uv.zw;
    if (u_y_inverted != 0) {
        uv.y = 1.0 - uv.y;
    }

    vec4 s = texture(u_tex, uv);
    if (u_opaque == 0) {
        s = fill_key_unmix(s);
    }
    float a = (u_opaque != 0) ? 1.0 : clamp(s.a, 0.0, 1.0);
    // Wayland buffers are premultiplied sRGB; unpremultiply before sRGB->linear decode.
    vec3 straight_srgb = (a > 0.001) ? clamp(s.rgb / a, 0.0, 1.0) : vec3(0.0);
    vec3 premul = srgb_to_linear(straight_srgb) * a;
    float cover = a;
    if (u_srgb_blend != 0) {
        // Clients pick a window's opacity for compositors that blend in sRGB. Blended in linear
        // light, 85 % over a bright wallpaper looks like 60 %. The scene is linear, so give it the
        // premultiplied colour and coverage that end where the sRGB blend does: exact over or
        // under black, and close in between.
        premul = srgb_to_linear(straight_srgb * a);
        cover = 1.0 - srgb_to_linear(vec3(1.0 - a)).r;
    }
    float k = u_opacity * mask;
    frag_color = vec4(premul * k, cover * k);
}
"#
);

/// External OES DMA-BUF texture shader (`samplerExternalOES`, GLSL ES 3.00).
pub const SURFACE_TEX_EXT_FRAG_SHADER: &str = concat!(
    r#"#version 300 es
#extension GL_OES_EGL_image_external_essl3 : require
precision highp float;

in vec2 v_uv;
in vec2 v_local_px;
in vec2 v_screen_uv;

uniform samplerExternalOES u_tex;
uniform vec4 u_src_uv;
uniform int u_y_inverted;
uniform int u_opaque;
uniform int u_srgb_blend;
uniform vec2 u_rect_size;
uniform float u_corner_radius;
uniform float u_squircle_exp;
uniform float u_opacity;

out vec4 frag_color;

vec3 srgb_to_linear(vec3 c) {
    vec3 clamped = clamp(c, 0.0, 1.0);
    vec3 lo = clamped / 12.92;
    vec3 hi = pow(max((clamped + 0.055) / 1.055, vec3(1e-6)), vec3(2.4));
    return mix(lo, hi, step(vec3(0.04045), clamped));
}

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

"#,
    fill_key_glsl!(),
    r#"
void main() {
    float mask = 1.0;
    if (u_corner_radius > 0.001) {
        float dist = sd_squircle(v_local_px, u_rect_size, u_corner_radius, u_squircle_exp);
        mask = smoothstep(0.65, -0.65, dist);
        if (mask <= 0.0005) {
            discard;
        }
    }

    vec2 uv = u_src_uv.xy + v_uv * u_src_uv.zw;
    if (u_y_inverted != 0) {
        uv.y = 1.0 - uv.y;
    }

    vec4 s = texture(u_tex, uv);
    if (u_opaque == 0) {
        s = fill_key_unmix(s);
    }
    float a = (u_opaque != 0) ? 1.0 : clamp(s.a, 0.0, 1.0);
    vec3 straight_srgb = (a > 0.001) ? clamp(s.rgb / a, 0.0, 1.0) : vec3(0.0);
    vec3 premul = srgb_to_linear(straight_srgb) * a;
    float cover = a;
    if (u_srgb_blend != 0) {
        // Clients pick a window's opacity for compositors that blend in sRGB. Blended in linear
        // light, 85 % over a bright wallpaper looks like 60 %. The scene is linear, so give it the
        // premultiplied colour and coverage that end where the sRGB blend does: exact over or
        // under black, and close in between.
        premul = srgb_to_linear(straight_srgb * a);
        cover = 1.0 - srgb_to_linear(vec3(1.0 - a)).r;
    }
    float k = u_opacity * mask;
    frag_color = vec4(premul * k, cover * k);
}
"#
);

/// Single-pass overlap-only resize crossfade shader (SwayFX PR #48 + PR #54).
///
/// Draws `u_tex_old` (pre-resize snapshot) and `u_tex_new` (live surface) in one pass:
/// - In pure shrink/grow (`u_scale_both == 0`), both sample at exact 1:1 physical pixels clipped
///   to the animated outer squircle (`u_rect_size`), eliminating text stretching, translucent
///   double-darkening, and interior rounded-corner notches.
/// - In the old-only shrink overhang, draws `old` at full fidelity (zero wallpaper bleed).
/// - In the new-only grow overhang, blends `u_edge_fill_color` over `new` (or stands in for an
///   unpainted strip) by `u_edge_fill_alpha`.
/// - In mixed-sign resizes (`u_scale_both != 0`), scales both textures to the animated box and
///   crossfades linearly so no corner is ever left uncovered.
macro_rules! crossfade_frag_shader {
    ($ext:literal, $old_sampler:literal, $new_sampler:literal) => {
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

uniform "#,
            $new_sampler,
            r#" u_tex_new;
uniform vec4 u_new_src_uv;
uniform int u_new_y_inverted;
uniform int u_new_opaque;
uniform vec2 u_new_size_px;

uniform float u_blend;
uniform int u_scale_both;
uniform vec4 u_edge_fill_color; // Linear RGBA (unpremultiplied)
uniform float u_edge_fill_alpha;

uniform int u_srgb_blend;
uniform vec2 u_rect_size;
uniform float u_corner_radius;
uniform float u_squircle_exp;
uniform float u_opacity;

out vec4 frag_color;

vec3 srgb_to_linear(vec3 c) {
    vec3 clamped = clamp(c, 0.0, 1.0);
    vec3 lo = clamped / 12.92;
    vec3 hi = pow(max((clamped + 0.055) / 1.055, vec3(1e-6)), vec3(2.4));
    return mix(lo, hi, step(vec3(0.04045), clamped));
}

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

// Decode premultiplied sRGB texture sample into `(premul_linear_rgb, coverage)`.
vec4 decode_sample(vec4 s, int is_opaque) {
    float a = (is_opaque != 0) ? 1.0 : clamp(s.a, 0.0, 1.0);
    vec3 straight_srgb = (a > 0.001) ? clamp(s.rgb / a, 0.0, 1.0) : vec3(0.0);
    if (u_srgb_blend != 0) {
        vec3 premul = srgb_to_linear(straight_srgb * a);
        float cover = 1.0 - srgb_to_linear(vec3(1.0 - a)).r;
        return vec4(premul, cover);
    }
    return vec4(srgb_to_linear(straight_srgb) * a, a);
}

vec4 sample_old_at(vec2 norm_uv) {
    vec2 uv = u_old_src_uv.xy + clamp(norm_uv, vec2(0.0), vec2(1.0)) * u_old_src_uv.zw;
    if (u_old_y_inverted != 0) {
        uv.y = 1.0 - uv.y;
    }
    return decode_sample(texture(u_tex_old, uv), u_old_opaque);
}

vec4 sample_new_at(vec2 norm_uv) {
    vec2 uv = u_new_src_uv.xy + clamp(norm_uv, vec2(0.0), vec2(1.0)) * u_new_src_uv.zw;
    if (u_new_y_inverted != 0) {
        uv.y = 1.0 - uv.y;
    }
    return decode_sample(texture(u_tex_new, uv), u_new_opaque);
}

void main() {
    float mask = 1.0;
    if (u_corner_radius > 0.001) {
        float dist = sd_squircle(v_local_px, u_rect_size, u_corner_radius, u_squircle_exp);
        mask = smoothstep(0.65, -0.65, dist);
        if (mask <= 0.0005) {
            discard;
        }
    }

    vec4 out_c;
    if (u_scale_both != 0) {
        vec4 old_c = sample_old_at(v_uv);
        vec4 new_c = sample_new_at(v_uv);
        out_c = mix(old_c, new_c, clamp(u_blend, 0.0, 1.0));
    } else {
        vec2 old_sz = max(u_old_size_px, vec2(1.0));
        vec2 new_sz = max(u_new_size_px, vec2(1.0));
        bool in_old = v_local_px.x <= old_sz.x && v_local_px.y <= old_sz.y;
        bool in_new = v_local_px.x <= new_sz.x && v_local_px.y <= new_sz.y;
        float b = clamp(u_blend, 0.0, 1.0);

        if (in_old && in_new) {
            vec4 old_c = sample_old_at(v_local_px / old_sz);
            vec4 new_c = sample_new_at(v_local_px / new_sz);
            out_c = mix(old_c, new_c, b);
        } else if (in_old) {
            // Shrink overhang: crisp 1:1 pre-resize pixels, zero wallpaper bleed.
            out_c = sample_old_at(v_local_px / old_sz);
        } else {
            // Newly exposed grow strip (outside old_sz).
            float fill_a = clamp(u_edge_fill_alpha, 0.0, 1.0);
            float fa = clamp(u_edge_fill_color.a, 0.0, 1.0);
            vec4 fill_c = vec4(u_edge_fill_color.rgb * fa, fa);
            if (in_new) {
                vec4 new_c = sample_new_at(v_local_px / new_sz);
                out_c = (fill_a > 0.001) ? mix(new_c, fill_c, fill_a) : new_c;
            } else if (fill_a > 0.001) {
                out_c = fill_c * fill_a;
            } else {
                discard;
            }
        }
    }

    float k = u_opacity * mask;
    frag_color = out_c * k;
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

/// Dual-Kawase downsample shader (5-tap kernel in linear `F16` space).
pub const KAWASE_DOWN_FRAG_SHADER: &str = r#"#version 300 es
precision highp float;

in vec2 v_uv;

uniform sampler2D u_tex;
uniform vec2 u_halfpixel; // 0.5 / dst_size
uniform float u_offset;

out vec4 frag_color;

void main() {
    vec2 off = u_halfpixel * u_offset;
    vec4 sum = texture(u_tex, v_uv) * 4.0;
    sum += texture(u_tex, clamp(v_uv - off, vec2(0.0), vec2(1.0)));
    sum += texture(u_tex, clamp(v_uv + off, vec2(0.0), vec2(1.0)));
    sum += texture(u_tex, clamp(v_uv + vec2(off.x, -off.y), vec2(0.0), vec2(1.0)));
    sum += texture(u_tex, clamp(v_uv - vec2(off.x, -off.y), vec2(0.0), vec2(1.0)));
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

out vec4 frag_color;

void main() {
    vec2 hp = u_halfpixel * u_offset;
    vec4 sum = vec4(0.0);
    sum += texture(u_tex, clamp(v_uv + vec2(-hp.x * 2.0, 0.0), vec2(0.0), vec2(1.0)));
    sum += texture(u_tex, clamp(v_uv + vec2(-hp.x,  hp.y), vec2(0.0), vec2(1.0))) * 2.0;
    sum += texture(u_tex, clamp(v_uv + vec2(0.0,  hp.y * 2.0), vec2(0.0), vec2(1.0)));
    sum += texture(u_tex, clamp(v_uv + vec2( hp.x,  hp.y), vec2(0.0), vec2(1.0))) * 2.0;
    sum += texture(u_tex, clamp(v_uv + vec2( hp.x * 2.0, 0.0), vec2(0.0), vec2(1.0)));
    sum += texture(u_tex, clamp(v_uv + vec2( hp.x, -hp.y), vec2(0.0), vec2(1.0))) * 2.0;
    sum += texture(u_tex, clamp(v_uv + vec2(0.0, -hp.y * 2.0), vec2(0.0), vec2(1.0)));
    sum += texture(u_tex, clamp(v_uv + vec2(-hp.x, -hp.y), vec2(0.0), vec2(1.0))) * 2.0;
    frag_color = sum / 12.0;
}
"#;

/// Blurred backdrop of a window: SceneFX's `blur_effects`, cut to the window's shape. The blurred
/// copy is sRGB-encoded, which is the space the effects are defined in.
pub const BACKDROP_BLUR_FRAG_SHADER: &str = r#"#version 300 es
precision highp float;

in vec2 v_uv;
in vec2 v_local_px;
in vec2 v_screen_uv;

uniform sampler2D u_blur_tex;
uniform float u_opacity;
uniform vec2 u_rect_size;
uniform float u_corner_radius;
uniform float u_squircle_exp;
uniform vec4 u_effects; // brightness, contrast, saturation, noise

out vec4 frag_color;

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
        float dist = sd_squircle(v_local_px, u_rect_size, u_corner_radius, u_squircle_exp);
        mask = smoothstep(0.65, -0.65, dist);
        if (mask <= 0.0005) {
            discard;
        }
    }
    vec3 c = texture(u_blur_tex, v_screen_uv).rgb;
    c = mix(vec3(dot(c, vec3(0.3086, 0.6094, 0.0820))), c, u_effects.z);
    c = (c - 0.5) * u_effects.y + 0.5;
    c += u_effects.x - 1.0 + noise_at(v_screen_uv) * u_effects.w;
    float a = clamp(u_opacity, 0.0, 1.0) * mask;
    frag_color = vec4(srgb_to_linear(c) * a, a);
}
"#;

/// Shadow of a rounded window, outside the window only: SceneFX's `box_shadow`, after
/// <https://madebyevan.com/shaders/fast-rounded-rectangle-shadows/>.
pub const WINDOW_SHADOW_FRAG_SHADER: &str = r#"#version 300 es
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
    float outside = smoothstep(-0.65, 0.65,
        sd_squircle(in_shadow + u_offset, u_window_size, u_corner_radius, u_squircle_exp));
    if (outside <= 0.0005) {
        discard;
    }

    vec2 half_size = u_window_size * 0.5;
    vec2 p = in_shadow - half_size;
    float corner = min(u_corner_radius, min(half_size.x, half_size.y));
    float sigma = max(u_blur_radius * 0.5, 0.25);
    float low = clamp(-3.0 * sigma, p.y - half_size.y, p.y + half_size.y);
    float high = clamp(3.0 * sigma, p.y - half_size.y, p.y + half_size.y);
    float dy = (high - low) / 4.0;
    float y = low + dy * 0.5;
    float value = 0.0;
    for (int i = 0; i < 4; i++) {
        value += shadow_row(p.x, p.y - y, sigma, corner, half_size) * gaussian(y, sigma) * dy;
        y += dy;
    }

    // Blended as in sRGB, like the translucent windows (`u_srgb_blend`).
    float a = clamp(u_color.a * value * outside, 0.0, 1.0);
    frag_color = vec4(srgb_to_linear(u_color.rgb * a), 1.0 - srgb_to_linear(vec3(1.0 - a)).r);
}
"#;

/// Liquid glass material, ported from the SceneFX/SwayFX `liquid_glass` patch so that one
/// `layer_effects` block gives the same surface under both compositors. Every `liquid_glass_*`
/// parameter keeps its SceneFX meaning; in particular `shine` is the Blinn-Phong exponent of the
/// highlight and `specular` its strength. Driven by `wlrfx-background-effect-shape-v1` v2 (up to
/// 16 rounded, feathered shapes), it reads sRGB-encoded copies of the backdrop and writes linear.
pub const LIQUID_GLASS_FRAG_SHADER: &str = r#"#version 300 es
precision highp float;

uniform sampler2D u_backdrop_tex;   // what is underneath, sharp, sRGB-encoded
uniform sampler2D u_frost_tex;      // the same, blurred to `frost * frost_radius`
uniform sampler2D u_frost_wide_tex; // and to the whole `frost_radius`
uniform sampler2D u_surface_tex;    // the client's buffer, for a card that dictates its own tint

uniform vec2 u_output_size;         // (W, H) in physical pixels
uniform vec4 u_surface_rect;        // (x, y, w, h) of the owning surface in top-left pixels
uniform vec4 u_surface_src_uv;      // (u0, v0, u_span, v_span)
uniform int u_has_surface_tex;
uniform int u_surface_y_inverted;

uniform int u_shape_count;
uniform vec4 u_shape_rects[16];     // (x1, y1, x2, y2) in top-left physical pixels
uniform vec4 u_shape_radii[16];     // (tl, tr, br, bl)
uniform float u_shape_feathers[16]; // how far in from the outline the material fades up

uniform int u_plain_blur;           // 1: `blur` without `liquid_glass`, only the frosted backdrop
uniform int u_has_frost;
uniform float u_frost_reach;        // how much of a pixel the narrow blur managed

uniform int u_surface_kind;         // 0 = convex_squircle, 1 = droplet
uniform float u_bezel;              // width of the sloped rim, physical pixels
uniform float u_thickness;          // height of the slab, physical pixels
uniform float u_contact_angle;      // droplet: the edge's angle to the backdrop, degrees
uniform float u_tail;               // droplet: weight of the gentle part
uniform float u_tail_length;        // droplet: its length, in slab thicknesses
uniform float u_refraction;         // index at the sodium D line
uniform float u_dispersion;         // Cauchy B
uniform int u_samples;              // spectral taps, 1..16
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
// Upper left, as in SceneFX.
const vec3 LIGHT_DIR = vec3(-0.45, -0.65, 0.62);
const vec3 VIEW = vec3(0.0, 0.0, 1.0);
const vec3 INCIDENT = vec3(0.0, 0.0, -1.0);
// The floor under every material, in linear light. Black backdrop, tone
// that only darkens, no fill: the slab drew pure black and the card was not
// there. This is added to the finished body whatever the fill and the tone
// are, so it does not depend on either (13/255 in sRGB). Over white it is
// clamped away.
const float BODY_LIFT = 0.004;
// The body's sheen: light added toward the light's corner, taken away from the far one.
const float SHEEN_LIFT = 0.035;
const float SHEEN_SHADE = 0.18;
// The edge: a lit hairline and glow on the light's side, a shade on the far side.
const float EDGE_HAIR = 0.22;
const float EDGE_HAIR_W = 1.2;
const float EDGE_GLOW = 0.010;
const float EDGE_GLOW_W = 4.0;
const float EDGE_SHADE = 0.32;
// A hairline of shade on the far side, and the lens lip: how far the rim
// pulls its picture in from the inside, and over how many pixels.
const float EDGE_KEYLINE = 0.28;
const float LIP_PX = 7.0;
const float LIP_W = 5.0;

// The copies hold sRGB-encoded colour, as SceneFX's do, so the blur averages the same values.
vec2 buffer_uv(vec2 p) {
    vec2 uv = p / u_output_size;
    return clamp(vec2(uv.x, 1.0 - uv.y), 0.0, 1.0);
}

vec3 sharp_at(vec2 p) {
    return texture(u_backdrop_tex, buffer_uv(p)).rgb;
}

vec3 frosted_at(vec2 p) {
    return texture(u_frost_tex, buffer_uv(p)).rgb;
}

vec3 frosted_wide_at(vec2 p) {
    return texture(u_frost_wide_tex, buffer_uv(p)).rgb;
}

// The backdrop as this material sees it, anywhere between a clean image and
// scattered light.
//
// Two blurred copies, not one blurred copy and the sharp one. That distinction
// is the whole of this function. `frost` is a property of the material and so
// is constant across the node, which means the renderer can run its blur at
// the radius this material actually wants rather than at a fixed wide one --
// and then there is nothing to fade toward, because `tex_frost` already *is*
// the answer.
//
// What it replaced faded between the sharp output and one wide blur. A fade
// scales every spatial frequency by the same factor where a blur attenuates
// high ones far more, so a perfectly sharp copy of the desktop survived at
// every setting below 1.0: 2.6x the high-frequency energy a real blur of the
// same apparent strength carries, measured on a code editor. That is why
// raising the frost never made a card readable and never looked like glass.
//
// `extra_blur` is per-pixel -- the thick middle of a slab scatters more than
// its rim -- so it interpolates toward a second, wider copy. Both ends are
// blurred, so this mix cannot resurrect a sharp edge the way the old one did.
vec3 backdrop_at(vec2 p, float extra_blur) {
    if (u_has_frost == 0) {
        return sharp_at(p);
    }
    vec3 near = frosted_at(p);
    // Below about a pixel the blur chain has nothing left to resolve, so the
    // renderer reports how much of a pixel it managed and the rest comes from
    // the sharp copy. This is the one place the two are still mixed, and it
    // is a sub-pixel band.
    if (u_frost_reach < 0.999) {
        near = mix(sharp_at(p), near, u_frost_reach);
    }
    float t = clamp(extra_blur, 0.0, 1.0);
    if (t <= 0.001) {
        return near;
    }
    return mix(near, frosted_wide_at(p), t);
}

// Heavily scattered: the reflection fallback wants light that has lost its
// structure, which is the widest copy there is.
vec3 scattered_at(vec2 p) {
    if (u_has_frost == 0) {
        return sharp_at(p);
    }
    return frosted_wide_at(p);
}

// Conversion between gamma-encoded sRGB framebuffer textures and linear radiometric space.
vec3 srgb_to_linear(vec3 c) {
    c = clamp(c, 0.0, 1.0);
    return mix(c / 12.92, pow((c + 0.055) / 1.055, vec3(2.4)), step(0.04045, c));
}

// OKLab (Björn Ottosson, 2020): lightness, and two axes whose length is
// chroma, in a space where equal steps look equal. The photochromic tone
// works in it so it can move lightness and leave hue alone.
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

// tanh, which GLSL ES 1.00 lacks, for x >= 0: a soft limit at 1.
float soft_limit(float x) {
    float t = exp(-2.0 * x);
    return (1.0 - t) / (1.0 + t);
}

// The photochromic tone: dark glass a little darker, light glass a little
// lighter, a colour keeping its hue and about its chroma either way, and
// nothing pushed past what the screen can show.
//
// Lightness follows one curve per mode, the same curve mirrored. Dark,
// p > 0: L / (1 + L/p), slope 1 at black, so the darks pass as they are
// and the brights fold down, white landing at p / (1 + p). Light, p < 0:
// the mirror on 1 - L with strength -p, so the brights pass and the darks
// fold up, black landing at -p / (1 - p). p toward +inf or 0- is the
// identity, which is what swaypplet's mode fade (src/settings/glass_fade.rs)
// interpolates through.
//
// Chroma is kept, then softly limited to CHROMA_CAP so no backdrop turns
// neon, then compressed into what sRGB holds at the new lightness and the
// same hue, from GAMUT_KNEE of that edge outward. Two failures this
// replaces: the old lift added white to reach its floor, which read as
// pastel wash, and a gain past the gamut clipped a channel, which read as
// neon and as a hard band at the rim. Here nothing leaves [0, 1].
// (Glass bench and an offline OKLab model, 2026-10-05; swaypplet
// src/tokens/material.rs models the same curve.)
const float CHROMA_CAP = 0.22;
const float GAMUT_KNEE = 0.8;
const float LIFT_CHROMA_MAX = 1.5;
const float VIBRANCY = 1.6;
const float RETAIN = 0.85;
const float LIFT_MIN = 0.3;

// The most chroma sRGB holds at lightness L and this hue, by bisection.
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
    // Colour that is already there is handed back richer, and colour that is
    // barely there is left alone: a beige stays a beige and does not turn
    // orange. `rich` is how much of a colour there is to enrich.
    float rich = smoothstep(0.02, 0.10, C);
    // Light glass lifts the lightness and would leave the chroma behind, so a
    // saturated backdrop turns pastel. Chroma follows the lift, part of the
    // way and never past LIFT_CHROMA_MAX.
    if (p < 0.0) {
        C *= mix(1.0, min(sqrt(L / max(L0, 0.05)), LIFT_CHROMA_MAX), rich);
    }
    // Vibrancy: the glass hands colour back a little richer than it took it, as
    // Apple's does, so a darkened blue stays a blue and not a navy veil. The
    // soft limit and the gamut compression below keep it from going neon.
    C *= mix(1.0, VIBRANCY, rich);
    C = CHROMA_CAP * soft_limit(C / CHROMA_CAP);

    // A saturated colour cannot be lifted far and stay saturated: sRGB holds
    // less chroma the further a hue's lightness is from its own peak, so a
    // pure blue lifted to a pale one is a pastel by geometry. Light glass lifts
    // a colour only as far as it keeps RETAIN of its chroma, and never less
    // than LIFT_MIN of the way, so a grey or a near-grey (which lose nothing)
    // still take the whole lift and the text keeps its ground.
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

// The radius of the card's corner nearest p, by quadrant about its centre.
float shape_corner_radius(vec2 p, vec4 rect, vec4 radii) {
    vec2 c = 0.5 * (rect.xy + rect.zw);
    return p.x < c.x
        ? (p.y < c.y ? radii.x : radii.w)
        : (p.y < c.y ? radii.y : radii.z);
}

// Signed distance to one card, negative inside, with the card's own corner
// radius. Coverage reads it directly; the heights read smooth_field, so
// the fold inside each corner never reaches them.
float shape_sdf(vec2 p, vec4 rect, vec4 radii) {
    vec2 half_size = 0.5 * (rect.zw - rect.xy);
    vec2 q = p - (rect.xy + half_size);
    float r = min(shape_corner_radius(p, rect, radii),
        min(half_size.x, half_size.y));
    vec2 d = abs(q) - half_size + r;
    return min(max(d.x, d.y), 0.0) + length(max(d, 0.0)) - r;
}

// The card this pixel belongs to, and its signed distance. Cards do not
// overlap, so inside one the nearest card is the one containing p; outside
// all of them it is the one whose antialiased rim p may still be in.
float pick_shape(vec2 p, out vec4 rect, out vec4 radii, out float feather) {
    float best = 1.0e4;
    rect = u_shape_rects[0];
    radii = u_shape_radii[0];
    feather = u_shape_feathers[0];
    // A constant bound and a break, as the spectral loop does: GLES2 indexes
    // a uniform array in a fragment shader only by a loop's own index.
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

// Where the ray that travels `off` sideways through the slab ends. The
// walls are vertical, so a ray whose path crosses the outline leaves
// through the side before it reaches the surface under the glass; reading
// the backdrop at its far end showed what lies beyond the opposite edge of
// a thin card.
//
// A hard stop at the outline would flatten the rim: every pixel whose ray
// leaves reads the same point, and the slope of the map jumps where the
// stop starts. So the end point is a smooth minimum of the full travel and
// the distance to the outline, which eases the travel to a halt over the
// last SLAB_STOP_BLEND of it. Exact on both sides of that band.
const float SLAB_STOP_BLEND = 0.5;
vec2 slab_exit(vec2 p, vec2 off, vec4 rect, vec4 radii) {
    // The outline's distance along the path, in units of `off`, searched out
    // to where the blend ends. A card is convex, so the path crosses once.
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

// The rim the materials were tuned against, in closed form.
//
// The materials in glass.nix were tuned on a rim measured as an unsigned
// distance averaged over taps 2px apart, which at the outline reads
// (2 + 0 + 2) / 3 rather than 0: the bevel's vertical tangent never reaches a
// pixel centre. An exact distance puts the tangent on the outermost
// pixels instead, where a nearly horizontal normal reflects and refracts
// bright backdrop into a light band a few pixels wide just inside the edge.
// This is the same three-tap average of |s| along the normal, exact: it is s
// itself from 2px in, and 4/3 at the outline.
float rim_distance(float s) {
    return (abs(s - 2.0) + abs(s) + abs(s + 2.0)) / 3.0;
}

// The squircle's height as a function of distance alone: t = 0 at the outer
// edge, 1 at the top of the bezel. A superellipse of order 4: it leaves the
// outline with a vertical tangent and reaches the flat top within a few
// pixels, so the card reads as a slab with a rounded edge.
float profile_from_t(float t) {
    t = clamp(t, 0.0, 1.0);
    float u = 1.0 - t;
    return u_thickness * pow(max(1.0 - u * u * u * u, 0.0), 0.25);
}

// The field both surfaces stand on: smooth to every order inside the card,
// so neither the slope that refraction reads nor the curvature the lens
// term reads draws a line anywhere.
//
// The distances to the four sides of the box grown by e, combined by a p-norm
// soft minimum (p = 2): (sum u^-2)^(-1/2) - e. The rounding is homogeneous,
// so it grows with depth and no contour ever folds; along a straight side the
// other three terms vanish and the field is the distance. e = 0.62 r is the
// least outline error for p = 2: the zero contour passes through each corner
// arc's midpoint and runs at most 0.054 r inside the drawn arc, near its ends.
// Its slope on the corner's diagonal is about half the slope on a side, which
// the squircle's near-vertical edge does not show. Lengths in units of e, for
// precision. Unclamped outside the card, so differences taken across the
// outline see a smooth function.
//
// It replaced box_field, whose curvature stepped where its pieces met: a
// straight line ran from each corner along the diagonal to where the bezel
// ends, and a clamp on the curvature only dimmed it.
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

float gauss_seg(float x, float mu, float s1, float s2) {
    float t = (x - mu) * ((x < mu) ? (1.0 / s1) : (1.0 / s2));
    return exp(-0.5 * t * t);
}

// Wyman, Sloan & Shirley (JCGT 2013) fit to the CIE 1931 colour matching
// functions, so each wavelength lands in R, G and B by how the eye sees it
// rather than by a three-tap RGB approximation.
vec3 spectral_weight(float nm) {
    vec3 c = vec3(
        gauss_seg(nm, 442.0, 22.4, 34.0) * 0.362
            + gauss_seg(nm, 599.8, 37.9, 31.0) * 1.056
            + gauss_seg(nm, 501.1, 20.4, 26.2) * -0.065,
        gauss_seg(nm, 568.8, 46.9, 40.5) * 0.821
            + gauss_seg(nm, 530.9, 16.3, 31.1) * 0.286,
        gauss_seg(nm, 437.0, 11.8, 36.0) * 1.217
            + gauss_seg(nm, 459.0, 26.0, 13.8) * 0.681
    );
    return max(vec3(dot(c, vec3(3.2406, -1.5372, -0.4986)),
                    dot(c, vec3(-0.9689, 1.8758, 0.0415)),
                    dot(c, vec3(0.0557, -0.2040, 1.0570))),
               vec3(0.0));
}

void main() {
    // Top-left physical pixels, the space the shapes are in.
    vec2 p = vec2(gl_FragCoord.x, u_output_size.y - gl_FragCoord.y);
    // The card this pixel belongs to, and the exact distance to it.
    vec4 s_rect;
    vec4 s_radii;
    float s_feather;
    float d = pick_shape(p, s_rect, s_radii, s_feather);

    // Coverage: the card's own edge, a pixel either side of the exact
    // outline and centred on it. GLES2 has no derivatives without an
    // extension, so the pixel is fixed.
    float cov = 1.0 - smoothstep(-0.5, 0.5, d);
    if (cov <= 0.0) {
        discard;
    }
    if (u_plain_blur != 0) {
        float ba = u_effective_alpha * cov;
        if (s_feather > 0.0) {
            ba *= smoothstep(0.0, s_feather, -d);
        }
        frag_color = vec4(srgb_to_linear(frosted_at(p)) * ba, ba);
        return;
    }

    // The card's outward normal in the plane and the depth in from its outline.
    // The edge light and the lens lip both read them.
    const float en = 1.0;
    vec2 on = vec2(shape_sdf(p + vec2(en, 0.0), s_rect, s_radii) - shape_sdf(p - vec2(en, 0.0), s_rect, s_radii),
        shape_sdf(p + vec2(0.0, en), s_rect, s_radii) - shape_sdf(p - vec2(0.0, en), s_rect, s_radii));
    on = on / max(length(on), 0.0001);
    float d_in = max(-d, 0.0);

    // The slab's height, its slope and its curvature at this pixel, and the
    // height of its top, which the depth terms below measure against.
    float h0, lap;
    vec2 grad;
    float slab_top = max(u_thickness, 1.0);
    if (u_surface_kind == 1) {
        // The droplet, laid out as a puddle: its own size decides its height.
        //
        // It stands on smooth_field, which is smooth to every order inside
        // the card, ridge and corners included, so the surface is too: any
        // smooth profile of a smooth field is. Its contours round out in
        // proportion to their depth, so inside a corner the turn is always
        // wider than the refraction offset and no X forms there. The offset
        // contours it replaced (2026-10-05) followed the CSS outline inward
        // and carried its curvature jump, where an arc meets a side, into
        // the surface; past the first derivative they could not be smooth.
        //
        // Across a strip of half-width W (the field's ridge, its value at the
        // card's centre), each part of the profile is the linearised meniscus
        //   c(D) = cosh((W - D) / l) / cosh(W / l),
        // 1 at the edge, flat on the ridge. Where l is much shorter than W
        // that is the old e^(-D/l), and a wide card is unchanged. Where l is
        // longer than W, a thin bar, the part never reaches its top: it
        // rounds over into a dome and meets the other side's with zero slope,
        // so the curve runs smoothly across however long it is.
        //
        //   h(D) = A (1 - (1 - a) c(D; l) - a c(D; l2))
        //
        // a steep part and a gentle part of weight a = tail. The gentle part
        // runs over l2 = tail_length * thickness, a length of the material
        // rather than of the card, which is what lets it outrun a thin bar.
        //
        // A = thickness. The size sets the height by itself: on a card wider
        // than the tail the ridge is at A, and on a bar the gentle part rises
        // only 1 - sech(W / l2) of its share before it meets the other side.
        //
        // The steep part's run l is solved so the two slopes at the edge sum
        // to tan(theta), whatever the tail and the size are.
        float H = max(u_thickness, 1.0);
        float ta = clamp(u_tail, 0.0, 0.95);
        float theta = radians(clamp(u_contact_angle, 1.0, 89.5));
        float W = max(smooth_field(0.5 * (s_rect.xy + s_rect.zw), s_rect, s_radii), 1.0);
        float A = H;
        float l2 = max(u_tail_length * H, 1.0);
        float q2 = exp(-2.0 * W / l2);
        float r2 = 2.0 * exp(-W / l2) / (1.0 + q2);   // sech(W / l2)
        float tail_slope = ta * A * ((1.0 - q2) / (1.0 + q2)) / l2;
        float l = (1.0 - ta) * A / max(tan(theta) - tail_slope, 0.1 * tan(theta));
        l = max(l, 0.05);
        // The field is smooth, so differences over 1.5px are exact enough.
        const float he = 1.5;
        vec2 tap[5];
        tap[0] = p;
        tap[1] = p + vec2(he, 0.0);
        tap[2] = p - vec2(he, 0.0);
        tap[3] = p + vec2(0.0, he);
        tap[4] = p - vec2(0.0, he);
        // The smooth field's zero line runs up to a few pixels inside the
        // drawn outline near each corner, and the height there was 0: a flat
        // band inside the card. So the field is the exact distance at the
        // rim, handing over to the smooth field over RIM_HANDOFF px inward.
        // The exact distance is smooth there except where an arc meets a
        // side, and that sits under the near-vertical wall; the curvature
        // the lens reads comes from the smooth field alone.
        const float RIM_HANDOFF = 3.0;
        float f[5];
        float g[5];
        for (int i = 0; i < 5; i++) {
            f[i] = smooth_field(tap[i], s_rect, s_radii);
            float de = -shape_sdf(tap[i], s_rect, s_radii);
            g[i] = mix(f[i], de, exp(-max(de, 0.0) / RIM_HANDOFF));
        }
        vec2 gs = vec2(g[1] - g[2], g[3] - g[4]) / (2.0 * he);
        // c and its slope in exponentials that cannot overflow: cosh(W / l)
        // is past a float's range on a panel with l near a pixel.
        float D = g[0];
        float q1 = exp(-2.0 * W / l);
        float a1 = exp(-D / l);
        float b1 = exp(-(2.0 * W - D) / l);
        float a2 = exp(-D / l2);
        float b2 = exp(-(2.0 * W - D) / l2);
        float c1 = (a1 + b1) / (1.0 + q1);
        float c2 = (a2 + b2) / (1.0 + q2);
        float s1 = (a1 - b1) / ((1.0 + q1) * l);   // -dc/dD
        float s2 = (a2 - b2) / ((1.0 + q2) * l2);
        h0 = max(A * (1.0 - (1.0 - ta) * c1 - ta * c2), 0.0);
        float dz = A * ((1.0 - ta) * s1 + ta * s2);
        float ddz = -A * ((1.0 - ta) * c1 / (l * l) + ta * c2 / (l2 * l2));
        // The top, on the ridge, is what the depth terms call full.
        float r1 = 2.0 * exp(-W / l) / (1.0 + q1);
        slab_top = max(A * (1.0 - (1.0 - ta) * r1 - ta * r2), 1.0);
        grad = dz * gs;
        // The full Laplacian, the profile's curvature and the field's: both
        // are smooth now, so the lens term reads the surface as it is.
        float lap_s = (f[1] + f[2] + f[3] + f[4] - 4.0 * f[0]) / (he * he);
        lap = ddz * dot(gs, gs) + dz * lap_s;
    } else {
        // The squircle: its superellipse profile over smooth_field, from the
        // rim to the flat top one bevel in.
        float b = max(u_bezel, 0.5);
        float f0 = smooth_field(p, s_rect, s_radii);
        float s = rim_distance(f0);
        float t = s / b;
        const float dt = 0.02;
        if (t - dt >= 1.0) {
            // The flat top: all three profile taps below clamp to the top, so
            // the slope and the curvature are exactly zero whatever the field's
            // four taps would say. Skipping them is most of a card's pixels.
            h0 = u_thickness;
            grad = vec2(0.0);
            lap = 0.0;
        } else {
            // Slope and curvature by differences of the field. Over 4px: the
            // field is smooth, but rim_distance below has kinks 2px either side
            // of the outline, and a shorter step would read them.
            const float he = 4.0;
            float fxp = smooth_field(p + vec2(he, 0.0), s_rect, s_radii);
            float fxm = smooth_field(p - vec2(he, 0.0), s_rect, s_radii);
            float fyp = smooth_field(p + vec2(0.0, he), s_rect, s_radii);
            float fym = smooth_field(p - vec2(0.0, he), s_rect, s_radii);
            // Height and slope over the rim the materials were tuned on; the
            // curvature from the field itself. rim_distance's kink at 2px stands in
            // for the tap average that rim was measured with, not a shape the slab
            // has, and read as curvature it focused a dark band around the card
            // through the lens term.
            vec2 gs = vec2(rim_distance(fxp) - rim_distance(fxm),
                rim_distance(fyp) - rim_distance(fym)) / (2.0 * he);
            float lap_s = (fxp + fxm + fyp + fym - 4.0 * f0) / (he * he);

            // The profile over that field, by central differences: it is smooth and
            // one-dimensional, so this is exact enough and costs no fetches.
            //
            // t is deliberately not clamped here, and neither are the two
            // neighbours: profile_from_t clamps internally, so past the bevel all
            // three taps return the same height and the difference and the second
            // difference are exactly zero - which is what a flat top is. Clamping
            // first makes both one-sided at t = 1 and leaves the flat top holding the
            // slope and curvature of the profile's last millimetre: a uniform lens
            // gain across the card (about 22% at the defaults). Then the chain rule
            // through the field, with both of its terms.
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
    // The droplet's gentle part keeps the slab short of full height well in
    // from the rim, where the squircle is full within two pixels. Frost is the
    // body's, not the shape's, so it reaches full depth as fast as the
    // squircle's does; the height the light bends through is unchanged.
    if (u_surface_kind == 1) {
        float u = 1.0 - depth;
        depth = 1.0 - u * u * u * u;
    }
    // Thicker glass scatters more, so the middle frosts harder than the rim.
    float depth_blur = clamp(u_frost * mix(0.45, 1.0, depth) * 2.2, 0.0, 1.0);

    // ---- transmitted: light that went through the slab -----------------
    // On a level surface every wavelength goes straight down onto the same
    // texel, and the weighted mean of one colour is that colour, so the
    // backdrop is read once and the spectral loop is skipped. That is the
    // whole flat top. (Not one sample through the loop: a single wavelength's
    // weight has channels at zero, and the mean of those is zero, not the
    // backdrop.)
    // The lens lip: the rim shows the picture from a little further in, so a
    // line that crosses the edge bends there and the edge reads as glass.
    vec2 ps = p - on * LIP_PX * exp(-d_in / LIP_W);
    vec3 trans;
    if (grad == vec2(0.0) && d_in > 5.0 * LIP_W) {
        trans = backdrop_linear_at(p, depth_blur);
    } else {
        int k = int(clamp(float(u_samples), 1.0, float(MAX_SPECTRAL)));
        vec3 acc = vec3(0.0);
        vec3 wsum = vec3(0.0);
        for (int i = 0; i < MAX_SPECTRAL; i++) {
            if (i >= k) { break; }
            float f = (k == 1) ? 0.5 : float(i) / float(k - 1);
            float nm = mix(400.0, 700.0, f);
            float lu = nm * 0.001;
            // Cauchy, anchored so `refraction` is the index at the sodium D line,
            // which is the number glass is normally quoted at.
            float ior = max(u_refraction + u_dispersion * (1.0 / (lu * lu) - 1.0 / (0.5893 * 0.5893)), 1.0001);

            // Air into glass: eta < 1, so the ray always refracts, and |r.z| is at
            // least sqrt(1 - eta^2), 0.014 at the lowest index the line above
            // allows. Nothing here can reflect internally.
            vec3 r = refract(INCIDENT, n, 1.0 / ior);
            // One sample is the backdrop, unweighted: a single wavelength's
            // weight has channels at zero, and those would come out black.
            vec3 w = k == 1 ? vec3(1.0) : spectral_weight(nm);
            acc += w * backdrop_linear_at(slab_exit(ps, r.xy * (h0 / -r.z), s_rect, s_radii), depth_blur);
            wsum += w;
        }
        trans = acc / max(wsum, vec3(0.0001));
    }

    // The Laplacian of the height field is the thin-lens convergence term,
    // free from the taps the normal already cost.
    trans *= clamp(1.0 - u_lensing * lap * 6.0, 0.45, 2.2);

    // Smoked, not clear. The same tint from the outline in, on every profile:
    // it is the body's, for legibility, not the slab's thickness. Following
    // the height, the thin rim absorbed almost nothing and lit a pale band
    // around the droplet (linear radiometry).
    trans *= exp(-u_absorb);

    // Photochromic: dark glass folds the brights down so a white page cannot
    // wash out light text on it, light glass folds the darks up so a black
    // terminal cannot swallow dark text on it. See photochromic_tone.
    if (u_photochromic != 0.0) {
        trans = photochromic_tone(trans, u_photochromic);
    }

    // ---- reflected: light that never got in ----------------------------
    vec3 body = trans;
    // The slab's own tint. With the client's buffer at hand it lands where the client painted its
    // card and an unset half of it is the card's own; Poise's own cards have no buffer, so there
    // the whole shape is the card.
    float ca = 1.0;
    vec3 card_rgb = trans;
    if (u_has_surface_tex != 0) {
        vec2 suv = (p - u_surface_rect.xy) / max(u_surface_rect.zw, vec2(1.0));
        ca = 0.0;
        if (suv.x >= 0.0 && suv.y >= 0.0 && suv.x <= 1.0 && suv.y <= 1.0) {
            suv = u_surface_src_uv.xy + suv * u_surface_src_uv.zw;
            vec4 client = texture(u_surface_tex, vec2(suv.x, u_surface_y_inverted != 0 ? 1.0 - suv.y : suv.y));
            ca = clamp(client.a, 0.0, 1.0);
            card_rgb = srgb_to_linear(client.rgb / max(ca, 0.001));
        }
    } else if (u_fill_alpha < 0.0) {
        ca = 0.0;
    }
    if (ca > 0.001) {
        float fill_weight = smoothstep(u_mask_threshold - 0.12, u_mask_threshold + 0.12, ca);
        vec3 fc = u_has_fill_color != 0 ? u_fill_color : card_rgb;
        float fa = u_fill_alpha < 0.0 ? ca : u_fill_alpha;
        body = mix(trans, fc, clamp(fa, 0.0, 1.0) * fill_weight);
    }

    // A soft sheen over the whole body, lit from the light's side: a little
    // light added toward that corner and a little taken away toward the far one.
    // It gives the slab a front and a back without drawing an edge, and it is
    // the one thing a flat grey card over black has to show it is glass.
    {
        vec2 half_size = max(0.5 * (s_rect.zw - s_rect.xy), vec2(1.0));
        vec2 q = (p - 0.5 * (s_rect.xy + s_rect.zw)) / half_size;
        float g = dot(q, -normalize(LIGHT_DIR.xy));
        body += SHEEN_LIFT * (1.0 - smoothstep(-1.0, 0.7, g));
        body *= 1.0 - SHEEN_SHADE * smoothstep(-0.1, 1.0, g);
    }

    // The edge, lit from the light's side. A hairline and a short glow on the
    // side that faces the light, a short shade on the side that faces away,
    // and nothing between: the edge is a gradient round the card, not a band.
    // The shade is what shows a light card on a white page, where refraction
    // of white is white and a lit hairline has nothing to stand out against.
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

    // What the surface reflects depends on where the reflected ray goes. A
    // surface tilted past 45 degrees sends the vertical ray down and out,
    // toward the backdrop beside the card: that is the ground the card
    // stands on, and it is what the mask lets through. A flatter surface
    // sends it up into the room, which the compositor does not have, so the
    // mask closes there. It reads the ray (rv.z is cos(2 * tilt)), not the
    // height: the droplet is 55% of its full height within a pixel of the rim
    // at a tilt of 88 degrees, and a height mask cut the whole shoulder.
    vec3 rv = reflect(INCIDENT, n);
    float refl_mask = smoothstep(0.0, 0.5, -rv.z);

    // Fetched only where it has weight: on a surface that reflects upward the
    // mask is zero, which is most of a card, and there the mix below is body
    // exactly.
    vec3 glass = body;
    float refl_weight = clamp(fres * u_reflection * refl_mask, 0.0, 1.0);
    if (refl_weight > 0.0) {
        vec3 env = scattered_linear_at(p);
        float hit_dist = min(h0 / max(-rv.z, 0.05), max(u_bezel, 1.0) * 1.5);
        vec2 hit = p + rv.xy * hit_dist;
        env = mix(env, srgb_to_linear(mix(sharp_at(hit), scattered_at(hit), u_reflect_blur)), refl_mask);
        glass = mix(body, env, refl_weight);
    }

    // The floor, after the body, the fill and the reflection so none of them
    // can cancel it. See BODY_LIFT. The dark rim lift that used to sit here
    // (RIM_LIFT) drew a band of light round every dark card, whatever side it
    // faced; the edge above lights only the side that faces the light.
    glass += BODY_LIFT;

    // ---- finish --------------------------------------------------------
    vec3 l = normalize(LIGHT_DIR);
    if (u_specular > 0.0) {
        glass += pow(max(dot(n, normalize(l + VIEW)), 0.0), max(u_shine, 1.0)) * u_specular;
    }

    float a = u_effective_alpha * cov;
    // The feather: everything above - blur, refraction, tint, sheen, edge
    // light and specular - fades together, because the fade is on the one
    // alpha they all land through. A smoothstep in from the outline, so the
    // ramp has no visible start or end. Zero skips it, and the pixel is the
    // crisp edge's exactly.
    if (s_feather > 0.0) {
        a *= smoothstep(0.0, s_feather, -d);
    }

    // `glass` stays linear: the presentation pass encodes the whole frame.
    frag_color = vec4(glass * a, a);
}
"#;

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

/// Crisp bitmap glyph atlas fragment shader (outputs premultiplied linear `F16`).
pub const TEXT_GLYPH_FRAG_SHADER: &str = r#"#version 300 es
precision highp float;

in vec2 v_uv;

uniform sampler2D u_atlas;
uniform vec4 u_uv_rect; // (u0, v0, u_span, v_span)
uniform vec4 u_color;   // Linear RGBA (unpremultiplied)
uniform float u_opacity;

out vec4 frag_color;

void main() {
    vec2 uv = u_uv_rect.xy + v_uv * u_uv_rect.zw;
    float glyph_a = texture(u_atlas, uv).a;
    if (glyph_a <= 0.01) {
        discard;
    }
    float a = clamp(u_color.a * u_opacity * glyph_a, 0.0, 1.0);
    frag_color = vec4(u_color.rgb * a, a);
}
"#;

/// Final linear `F16` -> sRGB output presentation shader with gentle highlight roll-off.
pub const TONEMAP_PRESENT_FRAG_SHADER: &str = r#"#version 300 es
precision highp float;

in vec2 v_uv;

uniform sampler2D u_scene_tex;
uniform int u_flip_y;

out vec4 frag_color;

vec3 linear_to_srgb(vec3 c) {
    vec3 clamped = clamp(c, 0.0, 1.0);
    vec3 lo = clamped * 12.92;
    vec3 hi = 1.055 * pow(max(clamped, vec3(1e-6)), vec3(1.0 / 2.4)) - 0.055;
    return mix(lo, hi, step(vec3(0.0031308), clamped));
}

void main() {
    vec2 uv = u_flip_y != 0 ? vec2(v_uv.x, 1.0 - v_uv.y) : v_uv;
    vec4 lin = texture(u_scene_tex, uv);
    // Gentle soft shoulder above 1.0 so bright specular glass highlights stay smooth.
    vec3 mapped = lin.rgb / (1.0 + max(lin.rgb - vec3(0.92), vec3(0.0)) * 0.85);
    vec3 srgb = linear_to_srgb(mapped);
    frag_color = vec4(srgb, 1.0);
}
"#;
