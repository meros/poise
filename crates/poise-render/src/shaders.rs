//! GLES 3.00 ES shader sources for Poise's linear-light `F16` compositor pipeline.
//!
//! Includes:
//! - Unit-quad vertex shader mapping top-left logical/physical rects to GL NDC.
//! - $C^2$ superellipse squircle solid fill & Oklch border shader with 1px inner specular rim.
//! - Client surface texture shader (`TEXTURE_2D` + `TEXTURE_EXTERNAL_OES`) with sRGB->linear
//!   decoding, `wp-viewporter` source UV cropping, and $C^2$ squircle SDF clipping.
//! - Dual-Kawase downsample & upsample pyramid shaders operating in linear `F16` space.
//! - Authentic `liquid_glass` refraction / dispersion / bezel / frost / photochromic / specular /
//!   fill-key shader driven by `wlrfx-background-effect-shape-v1` v2 + `wp-alpha-modifier-v1`.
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

/// Client surface texture shader (`sampler2D`) with sRGB->linear decoding, `wp-viewporter`
/// source UV crop, and $C^2$ squircle SDF clipping.
pub const SURFACE_TEX_2D_FRAG_SHADER: &str = r#"#version 300 es
precision highp float;

in vec2 v_uv;
in vec2 v_local_px;
in vec2 v_screen_uv;

uniform sampler2D u_tex;
uniform vec4 u_src_uv;        // (u0, v0, u_span, v_span)
uniform int u_y_inverted;
uniform int u_opaque;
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
    float a = (u_opaque != 0) ? 1.0 : clamp(s.a, 0.0, 1.0);
    // Wayland buffers are premultiplied sRGB; unpremultiply before sRGB->linear decode.
    vec3 straight_srgb = (a > 0.001) ? clamp(s.rgb / a, 0.0, 1.0) : vec3(0.0);
    vec3 lin = srgb_to_linear(straight_srgb);
    float out_a = a * u_opacity * mask;
    frag_color = vec4(lin * out_a, out_a);
}
"#;

/// External OES DMA-BUF texture shader (`samplerExternalOES`, GLSL ES 3.00).
pub const SURFACE_TEX_EXT_FRAG_SHADER: &str = r#"#version 300 es
#extension GL_OES_EGL_image_external_essl3 : require
precision highp float;

in vec2 v_uv;
in vec2 v_local_px;
in vec2 v_screen_uv;

uniform samplerExternalOES u_tex;
uniform vec4 u_src_uv;
uniform int u_y_inverted;
uniform int u_opaque;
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
    float a = (u_opaque != 0) ? 1.0 : clamp(s.a, 0.0, 1.0);
    vec3 straight_srgb = (a > 0.001) ? clamp(s.rgb / a, 0.0, 1.0) : vec3(0.0);
    vec3 lin = srgb_to_linear(straight_srgb);
    float out_a = a * u_opacity * mask;
    frag_color = vec4(lin * out_a, out_a);
}
"#;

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

/// Simple backdrop blur composite shader (`BackdropBlur` nodes).
pub const BACKDROP_BLUR_FRAG_SHADER: &str = r#"#version 300 es
precision highp float;

in vec2 v_uv;
in vec2 v_local_px;
in vec2 v_screen_uv;

uniform sampler2D u_blur_tex;
uniform float u_opacity;

out vec4 frag_color;

void main() {
    vec3 blurred = texture(u_blur_tex, v_screen_uv).rgb;
    float a = clamp(u_opacity, 0.0, 1.0);
    frag_color = vec4(blurred * a, a);
}
"#;

/// Real `liquid_glass` GLES 3.00 ES fragment shader driven by:
/// - `wlrfx-background-effect-shape-v1` v2 (up to 16 per-corner rounded + feathered shapes)
/// - `wp-alpha-modifier-v1` (`u_effective_alpha`)
/// - Full `LayerEffects` material (IOR refraction, chromatic dispersion, `convex_squircle` &
///   `droplet` bezel height profiles, Dual-Kawase frost, Beer-Lambert absorption, photochromic
///   adaptive darkening, Fresnel reflection, directional specular & crisp inner bevel shine,
///   and explicit or surface fill-key tinting).
pub const LIQUID_GLASS_FRAG_SHADER: &str = r#"#version 300 es
precision highp float;

in vec2 v_uv;
in vec2 v_local_px;
in vec2 v_screen_uv;

uniform sampler2D u_backdrop_tex; // Sharp linear F16 backdrop rendered underneath
uniform sampler2D u_blur_tex;     // Dual-Kawase blurred linear F16 backdrop
uniform sampler2D u_surface_tex;  // Optional client surface texture for fill-key inheritance

uniform vec2 u_output_size;       // (W, H) in physical pixels
uniform vec4 u_surface_rect;      // (x, y, w, h) of owning layer surface in top-left pixels
uniform int u_has_surface_tex;
uniform int u_surface_y_inverted;

// wlrfx-background-effect-shape-v1 v2 (up to 16 shapes in top-left physical screen pixels)
uniform int u_shape_count;
uniform vec4 u_shape_rects[16];   // (x, y, w, h)
uniform vec4 u_shape_radii[16];   // (tl, tr, br, bl)
uniform float u_shape_feathers[16];

// Material parameters (swaypplet `LayerEffects`)
uniform int u_surface_kind;       // 0 = convex_squircle, 1 = droplet
uniform float u_refraction;       // IOR, e.g. 1.45 - 1.55
uniform float u_dispersion;       // chromatic split, e.g. 0.012
uniform float u_reflection;       // Fresnel rim reflection strength
uniform float u_reflect_blur;     // reflection blur mix
uniform float u_lensing;          // refraction lensing multiplier
uniform float u_frost;            // frost mix between sharp refracted & Kawase blurred
uniform float u_absorb;           // Beer-Lambert optical thickness absorption
uniform float u_photochromic;     // adaptive darkening over bright backdrops
uniform float u_specular;         // directional rim specular highlight
uniform float u_shine;            // crisp 1px inner bevel gleam
uniform float u_contact_angle;    // droplet contact angle in degrees
uniform float u_tail;             // droplet meniscus tail strength
uniform float u_tail_length;      // droplet meniscus tail length fraction
uniform float u_bezel;            // bezel width in physical pixels
uniform float u_thickness;        // virtual optical thickness in physical pixels
uniform float u_mask_threshold;   // alpha threshold when inheriting fill key
uniform vec3 u_fill_color;        // linear RGB fill tint
uniform float u_fill_alpha;       // < 0.0 inherits surface alpha/fill-key
uniform int u_has_fill_color;     // 1 if explicit hex color set, 0 if "none"
uniform float u_effective_alpha;  // wp_alpha_modifier_v1 * node opacity

out vec4 frag_color;

vec3 srgb_to_linear(vec3 c) {
    vec3 clamped = clamp(c, 0.0, 1.0);
    vec3 lo = clamped / 12.92;
    vec3 hi = pow(max((clamped + 0.055) / 1.055, vec3(1e-6)), vec3(2.4));
    return mix(lo, hi, step(vec3(0.04045), clamped));
}

// Signed distance to a rounded rectangle with 4 independent corner radii (tl, tr, br, bl)
// in top-left screen pixel coordinates.
float sd_rounded_box(vec2 p, vec4 rect, vec4 radii) {
    vec2 half_sz = rect.zw * 0.5;
    vec2 center = rect.xy + half_sz;
    vec2 rel = p - center;
    // Choose corner radius based on quadrant:
    // rel.x >= 0 -> right (tr if rel.y < 0 else br)
    // rel.x < 0  -> left  (tl if rel.y < 0 else bl)
    float r_right = (rel.y < 0.0) ? radii.y : radii.z;
    float r_left  = (rel.y < 0.0) ? radii.x : radii.w;
    float r = (rel.x >= 0.0) ? r_right : r_left;
    r = clamp(r, 0.0, min(half_sz.x, half_sz.y));

    vec2 q = abs(rel) - half_sz + vec2(r);
    return min(max(q.x, q.y), 0.0) + length(max(q, 0.0)) - r;
}

// Evaluate union SDF across all active wlrfx shapes, returning (min_dist, active_feather).
vec2 eval_shapes(vec2 p) {
    float best_d = 1e6;
    float best_feather = 0.0;
    for (int i = 0; i < 16; ++i) {
        if (i >= u_shape_count) {
            break;
        }
        float d = sd_rounded_box(p, u_shape_rects[i], u_shape_radii[i]);
        if (d < best_d) {
            best_d = d;
            best_feather = u_shape_feathers[i];
        }
    }
    return vec2(best_d, best_feather);
}

// Bezel height profile h(t) for normalized depth t = clamp(-d / bezel, 0, 1).
// Returns vec2(height, dh_dt).
vec2 eval_bezel_profile(float t) {
    float tc = clamp(t, 0.0, 1.0);
    if (u_surface_kind == 1) {
        // Droplet profile: steep contact-angle meniscus transitioning into gentle convex dome
        // with optional smooth inner tail.
        float angle_rad = radians(clamp(u_contact_angle, 15.0, 89.0));
        float steep = clamp(tan(angle_rad) * 0.22, 0.5, 4.0);
        float dome_t = 1.0 - tc;
        float base_h = pow(max(1.0 - pow(max(dome_t, 1e-6), 2.2), 1e-6), 0.45);
        float tail_zone = smoothstep(0.0, max(u_tail_length, 0.05), tc);
        float h = mix(base_h, 1.0 - u_tail * (1.0 - tail_zone) * (1.0 - tc), 0.35);

        float eps = 0.015;
        float t1 = clamp(tc + eps, 0.0, 1.0);
        float d1 = 1.0 - t1;
        float h1_base = pow(max(1.0 - pow(max(d1, 1e-6), 2.2), 1e-6), 0.45);
        float tz1 = smoothstep(0.0, max(u_tail_length, 0.05), t1);
        float h1 = mix(h1_base, 1.0 - u_tail * (1.0 - tz1) * (1.0 - t1), 0.35);

        float slope = clamp(((h1 - h) / eps) * steep, 0.0, 8.0);
        return vec2(h, slope);
    } else {
        // Convex squircle profile (Apple Liquid Glass): h(t) = (1 - (1 - t)^4)^(1/4)
        float u = 1.0 - tc;
        float u3 = u * u * u;
        float u4 = u3 * u;
        float inner = max(1.0 - u4, 1e-5);
        float h = pow(inner, 0.25);
        // Analytic derivative: dh/dt = u^3 / (1 - u^4)^(3/4)
        float dh = clamp(u3 / pow(inner, 0.75), 0.0, 6.0);
        return vec2(h, dh);
    }
}

vec3 sample_scene_mixed(vec2 uv, float frost_mix) {
    vec2 cuv = clamp(uv, vec2(0.001), vec2(0.999));
    vec3 sharp = texture(u_backdrop_tex, cuv).rgb;
    vec3 blurred = texture(u_blur_tex, cuv).rgb;
    return mix(sharp, blurred, clamp(frost_mix, 0.0, 1.0));
}

void main() {
    if (u_shape_count <= 0 || u_effective_alpha <= 0.001) {
        discard;
    }

    // Current pixel in top-left physical screen coordinates.
    vec2 px = vec2(gl_FragCoord.x, u_output_size.y - gl_FragCoord.y);
    vec2 sd_info = eval_shapes(px);
    float dist = sd_info.x;
    float feather = sd_info.y;

    // Anti-aliased outer outline mask: never leaks outside dist > 0.
    float edge_mask = smoothstep(0.75, -0.75, dist);
    if (edge_mask <= 0.0005) {
        discard;
    }

    // wlrfx v2 feathered shape falloff: fades all glass effects smoothly to 0 at outline.
    float feather_mask = 1.0;
    if (feather > 0.001) {
        float ft = clamp(-dist / feather, 0.0, 1.0);
        feather_mask = smoothstep(0.0, 1.0, ft);
    }
    float strength = clamp(u_effective_alpha * feather_mask * edge_mask, 0.0, 1.0);
    if (strength <= 0.0005) {
        discard;
    }

    // Outward 2D normal via central differences in screen pixels.
    float eps = 1.0;
    float gx = eval_shapes(px + vec2(eps, 0.0)).x - eval_shapes(px - vec2(eps, 0.0)).x;
    float gy = eval_shapes(px + vec2(0.0, eps)).x - eval_shapes(px - vec2(0.0, eps)).x;
    vec2 grad = vec2(gx, gy);
    float grad_len = length(grad);
    vec2 n2 = (grad_len > 1e-4) ? (grad / grad_len) : vec2(0.0, -1.0);

    // Evaluate bezel height profile and slope along normalized inward depth.
    float bezel_px = max(u_bezel, 1.0);
    float depth_t = clamp(-dist / bezel_px, 0.0, 1.0);
    vec2 profile = eval_bezel_profile(depth_t);
    float height = profile.x;
    float slope = profile.y * (1.0 - smoothstep(0.85, 1.0, depth_t));

    // Construct 3D glass surface normal (z points toward viewer).
    // Note: n2 is in top-left screen coords (y down); keep screen-space direction consistent.
    vec3 N = normalize(vec3(n2 * slope * 0.42, 1.0));
    vec3 V = vec3(0.0, 0.0, 1.0);

    // Snell's law refraction displacement + chromatic dispersion across R/G/B.
    float ior = max(u_refraction, 1.0);
    float disp = max(u_dispersion, 0.0);
    float disp_scale = u_thickness * max(u_lensing, 0.0) * strength;

    vec3 ray_r = refract(-V, N, 1.0 / max(ior - disp * 2.5, 1.001));
    vec3 ray_g = refract(-V, N, 1.0 / ior);
    vec3 ray_b = refract(-V, N, 1.0 / (ior + disp * 2.5));

    // Convert screen-pixel offset (y down) to FBO UV offset (y up).
    vec2 inv_size = 1.0 / max(u_output_size, vec2(1.0));
    vec2 off_r = vec2(ray_r.x, -ray_r.y) * disp_scale * inv_size;
    vec2 off_g = vec2(ray_g.x, -ray_g.y) * disp_scale * inv_size;
    vec2 off_b = vec2(ray_b.x, -ray_b.y) * disp_scale * inv_size;

    // Frost blends between crisp refracted optics near the bezel and Dual-Kawase blur in interior.
    float frost_eff = clamp(u_frost * u_effective_alpha * feather_mask, 0.0, 1.0);
    float bezel_clarity = mix(frost_eff, frost_eff * 0.45, smoothstep(0.75, 0.0, depth_t));

    vec3 base_uv_rgb;
    base_uv_rgb.r = sample_scene_mixed(v_screen_uv + off_r, bezel_clarity).r;
    base_uv_rgb.g = sample_scene_mixed(v_screen_uv + off_g, bezel_clarity).g;
    base_uv_rgb.b = sample_scene_mixed(v_screen_uv + off_b, bezel_clarity).b;

    // Beer-Lambert absorption proportional to glass optical path length.
    float optical_path = (0.35 + 0.65 * height) * max(u_absorb, 0.0) * strength;
    vec3 glass = base_uv_rgb * exp(-optical_path);

    // Photochromic adaptive darkening over bright backdrops (keeps white UI text legible).
    vec3 bg_blur_here = texture(u_blur_tex, v_screen_uv).rgb;
    float bg_luma = dot(bg_blur_here, vec3(0.2126, 0.7152, 0.0722));
    if (u_photochromic > 0.001) {
        float darken = clamp(u_photochromic * smoothstep(0.22, 0.85, bg_luma) * strength, 0.0, 0.72);
        glass *= (1.0 - darken);
    }

    // Fill color / fill-key tinting (explicit `liquid_glass_fill_color` or inherited from surface).
    vec3 tint_rgb = u_fill_color;
    float tint_alpha = u_fill_alpha;
    if ((u_has_fill_color == 0 || tint_alpha < 0.0) && u_has_surface_tex != 0) {
        vec2 surf_uv = (px - u_surface_rect.xy) / max(u_surface_rect.zw, vec2(1.0));
        if (surf_uv.x >= 0.0 && surf_uv.x <= 1.0 && surf_uv.y >= 0.0 && surf_uv.y <= 1.0) {
            vec2 sample_uv = vec2(surf_uv.x, (u_surface_y_inverted != 0) ? (1.0 - surf_uv.y) : surf_uv.y);
            vec4 surf_px = texture(u_surface_tex, sample_uv);
            float sa = clamp(surf_px.a, 0.0, 1.0);
            if (u_has_fill_color == 0 && sa > u_mask_threshold) {
                tint_rgb = srgb_to_linear(clamp(surf_px.rgb / max(sa, 1e-4), 0.0, 1.0));
            }
            if (tint_alpha < 0.0) {
                tint_alpha = (sa > u_mask_threshold) ? (sa * 0.45) : 0.0;
            }
        }
    }
    if (tint_alpha > 0.001) {
        float ta = clamp(tint_alpha * strength, 0.0, 0.92);
        glass = mix(glass, tint_rgb, ta);
    }

    // Schlick Fresnel reflection along curved bezel + directional specular + crisp 1px shine rim.
    float ndotv = clamp(dot(N, V), 0.0, 1.0);
    float fresnel = pow(max(1.0 - ndotv, 0.0), 3.2);
    vec2 refl_uv = clamp(v_screen_uv - vec2(n2.x, -n2.y) * 0.025 * (1.0 - depth_t), vec2(0.001), vec2(0.999));
    vec3 refl_env = mix(
        texture(u_backdrop_tex, refl_uv).rgb,
        texture(u_blur_tex, refl_uv).rgb,
        clamp(u_reflect_blur, 0.0, 1.0)
    );
    glass += (refl_env * 0.55 + vec3(0.28)) * fresnel * max(u_reflection, 0.0) * strength;

    // Top-left directional key light specular + bottom-right subtle counter-rim.
    vec3 L1 = normalize(vec3(-0.55, -0.72, 0.42));
    vec3 H1 = normalize(L1 + V);
    float spec1 = pow(max(dot(N, H1), 0.0), 28.0);
    vec3 L2 = normalize(vec3(0.45, 0.65, 0.60));
    vec3 H2 = normalize(L2 + V);
    float spec2 = pow(max(dot(N, H2), 0.0), 40.0) * 0.35;
    float bezel_band = smoothstep(0.95, 0.05, depth_t);
    glass += vec3(1.0) * (spec1 + spec2) * max(u_specular, 0.0) * bezel_band * strength;

    // Crisp 1.5px HiDPI inner rim gleam (`liquid_glass_shine`).
    float rim_edge = smoothstep(-2.4, -0.5, dist) * smoothstep(0.45, -0.35, dist);
    float rim_dir = 0.55 + 0.45 * clamp(dot(n2, normalize(vec2(-0.6, -0.8))), -1.0, 1.0);
    glass += vec3(1.0) * rim_edge * rim_dir * max(u_shine, 0.0) * 0.65 * strength;

    // Blend cleanly against unblurred sharp backdrop at outer/feathered boundary.
    vec3 sharp_here = texture(u_backdrop_tex, v_screen_uv).rgb;
    vec3 final_rgb = mix(sharp_here, glass, strength);
    frag_color = vec4(final_rgb * edge_mask, edge_mask);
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
