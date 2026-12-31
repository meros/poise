//! GLES3 shader program descriptors, uniform lookups, shader compiler/linker helpers,
//! and GL state capture/restore guard.

use std::ffi::CString;
use std::ptr;

use poise_math::Srgba;
use poise_types::parse_hex_rgb;
use smithay::backend::renderer::gles::ffi;
use smithay::backend::renderer::gles::ffi::types::{GLenum, GLint, GLuint};

use crate::backend::RenderError;

pub(super) struct SolidProgram {
    pub id: GLuint,
    pub u_transform: GLint,
    pub u_quad_size: GLint,
    pub u_output_size: GLint,
    pub u_color: GLint,
    pub u_rect_size: GLint,
    pub u_corner_radius: GLint,
    pub u_squircle_exp: GLint,
    pub u_past: GLint,
    pub u_opacity: GLint,
    pub u_rim_highlight: GLint,
    pub u_border_thickness: GLint,
    pub u_rect_offset: GLint,
    pub u_sharp: GLint,
}

/// [`SolidProgram`] for a ring with heavier sides.
pub(super) struct SolidHeavyProgram {
    pub solid: SolidProgram,
    pub u_heavy: GLint,
    pub u_heavy_color: GLint,
}

pub(super) struct SurfaceTexProgram {
    pub id: GLuint,
    pub u_transform: GLint,
    pub u_quad_size: GLint,
    pub u_output_size: GLint,
    pub u_tex: GLint,
    pub u_src_uv: GLint,
    pub u_y_inverted: GLint,
    pub u_opaque: GLint,
    pub u_srgb_blend: GLint,
    pub u_shape: GLint,
    pub u_corner_radii: GLint,
    pub u_squircle_exp: GLint,
    pub u_opacity: GLint,
    pub u_src_tf: GLint,
    pub u_power_exp: GLint,
    pub u_decode_scale: GLint,
    pub u_undo_display_curve: GLint,
    pub u_gamut_mat: GLint,
    pub u_fill_key: GLint,
    pub u_fill_key_tolerance: GLint,
    pub u_fill_key_ramp: GLint,
    pub u_halve: GLint,
}

pub(super) struct KawaseProgram {
    pub id: GLuint,
    pub u_tex: GLint,
    pub u_uv_window: GLint,
    pub u_halfpixel: GLint,
    pub u_offset: GLint,
    pub u_uv_min: GLint,
    pub u_uv_max: GLint,
}

pub(super) struct LanczosProgram {
    pub id: GLuint,
    pub u_tex: GLint,
    pub u_texel_step: GLint,
    pub u_middle: GLint,
    pub u_taps: GLint,
}

pub(super) struct BackdropBlurProgram {
    pub id: GLuint,
    pub u_transform: GLint,
    pub u_quad_size: GLint,
    pub u_output_size: GLint,
    pub u_blur_tex: GLint,
    pub u_opacity: GLint,
    pub u_rect_size: GLint,
    pub u_corner_radius: GLint,
    pub u_squircle_exp: GLint,
    pub u_past: GLint,
    pub u_effects: GLint,
    pub u_blur_uv: GLint,
}

pub(super) struct ShadowProgram {
    pub id: GLuint,
    pub u_transform: GLint,
    pub u_quad_size: GLint,
    pub u_output_size: GLint,
    pub u_color: GLint,
    pub u_window_size: GLint,
    pub u_offset: GLint,
    pub u_blur_radius: GLint,
    pub u_corner_radius: GLint,
    pub u_squircle_exp: GLint,
}

pub(super) struct LiquidGlassProgram {
    pub id: GLuint,
    pub u_transform: GLint,
    pub u_quad_size: GLint,
    pub u_output_size: GLint,
    pub u_sample_box: GLint,
    pub u_sharp_uv: GLint,
    pub u_frost_uv: GLint,
    pub u_backdrop_tex: GLint,
    pub u_frost_tex: GLint,
    pub u_frost_wide_tex: GLint,
    pub u_surface_src_uv: GLint,
    pub u_plain_blur: GLint,
    pub u_has_frost: GLint,
    pub u_frost_reach: GLint,
    pub u_samples: GLint,
    pub u_surface_tex: GLint,
    pub u_surface_rect: GLint,
    pub u_has_surface_tex: GLint,
    pub u_surface_y_inverted: GLint,
    pub u_shape_count: GLint,
    pub u_shape_rects: GLint,
    pub u_shape_radii: GLint,
    pub u_shape_feathers: GLint,
    pub u_surface_kind: GLint,
    pub u_refraction: GLint,
    pub u_spectrum: GLint,
    pub u_reflection: GLint,
    pub u_reflect_blur: GLint,
    pub u_lensing: GLint,
    pub u_frost: GLint,
    pub u_absorb: GLint,
    pub u_photochromic: GLint,
    pub u_specular: GLint,
    pub u_shine: GLint,
    pub u_contact_angle: GLint,
    pub u_tail: GLint,
    pub u_tail_length: GLint,
    pub u_bezel: GLint,
    pub u_thickness: GLint,
    pub u_mask_threshold: GLint,
    pub u_fill_color: GLint,
    pub u_fill_alpha: GLint,
    pub u_has_fill_color: GLint,
    pub u_effective_alpha: GLint,
}

pub(super) struct EncodeProgram {
    pub id: GLuint,
    pub u_tex: GLint,
    pub u_uv_window: GLint,
}

pub(super) struct PresentProgram {
    pub id: GLuint,
    pub u_scene_tex: GLint,
    pub u_flip_y: GLint,
    pub u_dst_tf: GLint,
    pub u_power_exp: GLint,
    pub u_is_sdr: GLint,
    pub u_src_peak_ref: GLint,
    pub u_dst_peak_ref: GLint,
    pub u_encode_scale: GLint,
    pub u_gamut_mat: GLint,
    pub u_display_curve: GLint,
    pub u_ramp_size: GLint,
    pub u_ramp_tex: GLint,
    pub u_quant_steps: GLint,
}

pub(super) struct TextProgram {
    pub id: GLuint,
    pub u_transform: GLint,
    pub u_output_size: GLint,
    pub u_atlas: GLint,
    pub u_color: GLint,
    pub u_opacity: GLint,
}

pub(super) struct CrossfadeProgram {
    pub id: GLuint,
    pub u_transform: GLint,
    pub u_quad_size: GLint,
    pub u_output_size: GLint,
    pub u_tex_old: GLint,
    pub u_old_src_uv: GLint,
    pub u_old_y_inverted: GLint,
    pub u_old_opaque: GLint,
    pub u_old_size_px: GLint,
    pub u_old_texels: GLint,
    pub u_tex_new: GLint,
    pub u_new_src_uv: GLint,
    pub u_new_y_inverted: GLint,
    pub u_new_opaque: GLint,
    pub u_new_size_px: GLint,
    pub u_new_texels: GLint,
    pub u_blend: GLint,
    pub u_srgb_blend: GLint,
    pub u_rect_size: GLint,
    pub u_corner_radius: GLint,
    pub u_squircle_exp: GLint,
    pub u_past: GLint,
    pub u_opacity: GLint,
    pub u_src_tf: GLint,
    pub u_power_exp: GLint,
    pub u_decode_scale: GLint,
    pub u_undo_display_curve: GLint,
    pub u_gamut_mat: GLint,
}

pub(super) fn build_solid_program(gl: &ffi::Gles2, id: GLuint) -> SolidProgram {
    SolidProgram {
        id,
        u_transform: uniform_loc(gl, id, "u_transform"),
        u_quad_size: uniform_loc(gl, id, "u_quad_size"),
        u_output_size: uniform_loc(gl, id, "u_output_size"),
        u_color: uniform_loc(gl, id, "u_color"),
        u_rect_size: uniform_loc(gl, id, "u_rect_size"),
        u_corner_radius: uniform_loc(gl, id, "u_corner_radius"),
        u_squircle_exp: uniform_loc(gl, id, "u_squircle_exp"),
        u_past: uniform_loc(gl, id, "u_past"),
        u_opacity: uniform_loc(gl, id, "u_opacity"),
        u_rim_highlight: uniform_loc(gl, id, "u_rim_highlight"),
        u_border_thickness: uniform_loc(gl, id, "u_border_thickness"),
        u_rect_offset: uniform_loc(gl, id, "u_rect_offset"),
        u_sharp: uniform_loc(gl, id, "u_sharp"),
    }
}

pub(super) fn build_solid_heavy_program(gl: &ffi::Gles2, id: GLuint) -> SolidHeavyProgram {
    SolidHeavyProgram {
        solid: build_solid_program(gl, id),
        u_heavy: uniform_loc(gl, id, "u_heavy"),
        u_heavy_color: uniform_loc(gl, id, "u_heavy_color"),
    }
}

pub(super) fn build_surface_tex_program(gl: &ffi::Gles2, id: GLuint) -> SurfaceTexProgram {
    SurfaceTexProgram {
        id,
        u_transform: uniform_loc(gl, id, "u_transform"),
        u_quad_size: uniform_loc(gl, id, "u_quad_size"),
        u_output_size: uniform_loc(gl, id, "u_output_size"),
        u_tex: uniform_loc(gl, id, "u_tex"),
        u_src_uv: uniform_loc(gl, id, "u_src_uv"),
        u_y_inverted: uniform_loc(gl, id, "u_y_inverted"),
        u_opaque: uniform_loc(gl, id, "u_opaque"),
        u_srgb_blend: uniform_loc(gl, id, "u_srgb_blend"),
        u_shape: uniform_loc(gl, id, "u_shape"),
        u_corner_radii: uniform_loc(gl, id, "u_corner_radii"),
        u_squircle_exp: uniform_loc(gl, id, "u_squircle_exp"),
        u_opacity: uniform_loc(gl, id, "u_opacity"),
        u_src_tf: uniform_loc(gl, id, "u_src_tf"),
        u_power_exp: uniform_loc(gl, id, "u_power_exp"),
        u_decode_scale: uniform_loc(gl, id, "u_decode_scale"),
        u_undo_display_curve: uniform_loc(gl, id, "u_undo_display_curve"),
        u_gamut_mat: uniform_loc(gl, id, "u_gamut_mat"),
        u_fill_key: uniform_loc(gl, id, "u_fill_key"),
        u_fill_key_tolerance: uniform_loc(gl, id, "u_fill_key_tolerance"),
        u_fill_key_ramp: uniform_loc(gl, id, "u_fill_key_ramp"),
        u_halve: uniform_loc(gl, id, "u_halve"),
    }
}

pub(super) fn build_crossfade_program(gl: &ffi::Gles2, id: GLuint) -> CrossfadeProgram {
    CrossfadeProgram {
        id,
        u_transform: uniform_loc(gl, id, "u_transform"),
        u_quad_size: uniform_loc(gl, id, "u_quad_size"),
        u_output_size: uniform_loc(gl, id, "u_output_size"),
        u_tex_old: uniform_loc(gl, id, "u_tex_old"),
        u_old_src_uv: uniform_loc(gl, id, "u_old_src_uv"),
        u_old_y_inverted: uniform_loc(gl, id, "u_old_y_inverted"),
        u_old_opaque: uniform_loc(gl, id, "u_old_opaque"),
        u_old_size_px: uniform_loc(gl, id, "u_old_size_px"),
        u_old_texels: uniform_loc(gl, id, "u_old_texels"),
        u_tex_new: uniform_loc(gl, id, "u_tex_new"),
        u_new_src_uv: uniform_loc(gl, id, "u_new_src_uv"),
        u_new_y_inverted: uniform_loc(gl, id, "u_new_y_inverted"),
        u_new_opaque: uniform_loc(gl, id, "u_new_opaque"),
        u_new_size_px: uniform_loc(gl, id, "u_new_size_px"),
        u_new_texels: uniform_loc(gl, id, "u_new_texels"),
        u_blend: uniform_loc(gl, id, "u_blend"),
        u_srgb_blend: uniform_loc(gl, id, "u_srgb_blend"),
        u_rect_size: uniform_loc(gl, id, "u_rect_size"),
        u_corner_radius: uniform_loc(gl, id, "u_corner_radius"),
        u_squircle_exp: uniform_loc(gl, id, "u_squircle_exp"),
        u_past: uniform_loc(gl, id, "u_past"),
        u_opacity: uniform_loc(gl, id, "u_opacity"),
        u_src_tf: uniform_loc(gl, id, "u_src_tf"),
        u_power_exp: uniform_loc(gl, id, "u_power_exp"),
        u_decode_scale: uniform_loc(gl, id, "u_decode_scale"),
        u_undo_display_curve: uniform_loc(gl, id, "u_undo_display_curve"),
        u_gamut_mat: uniform_loc(gl, id, "u_gamut_mat"),
    }
}

pub(super) fn build_liquid_glass_program(gl: &ffi::Gles2, id: GLuint) -> LiquidGlassProgram {
    LiquidGlassProgram {
        id,
        u_transform: uniform_loc(gl, id, "u_transform"),
        u_quad_size: uniform_loc(gl, id, "u_quad_size"),
        u_output_size: uniform_loc(gl, id, "u_output_size"),
        u_sample_box: uniform_loc(gl, id, "u_sample_box"),
        u_sharp_uv: uniform_loc(gl, id, "u_sharp_uv"),
        u_frost_uv: uniform_loc(gl, id, "u_frost_uv"),
        u_backdrop_tex: uniform_loc(gl, id, "u_backdrop_tex"),
        u_frost_tex: uniform_loc(gl, id, "u_frost_tex"),
        u_frost_wide_tex: uniform_loc(gl, id, "u_frost_wide_tex"),
        u_surface_src_uv: uniform_loc(gl, id, "u_surface_src_uv"),
        u_plain_blur: uniform_loc(gl, id, "u_plain_blur"),
        u_has_frost: uniform_loc(gl, id, "u_has_frost"),
        u_frost_reach: uniform_loc(gl, id, "u_frost_reach"),
        u_samples: uniform_loc(gl, id, "u_samples"),
        u_surface_tex: uniform_loc(gl, id, "u_surface_tex"),
        u_surface_rect: uniform_loc(gl, id, "u_surface_rect"),
        u_has_surface_tex: uniform_loc(gl, id, "u_has_surface_tex"),
        u_surface_y_inverted: uniform_loc(gl, id, "u_surface_y_inverted"),
        u_shape_count: uniform_loc(gl, id, "u_shape_count"),
        u_shape_rects: uniform_loc(gl, id, "u_shape_rects[0]"),
        u_shape_radii: uniform_loc(gl, id, "u_shape_radii[0]"),
        u_shape_feathers: uniform_loc(gl, id, "u_shape_feathers[0]"),
        u_surface_kind: uniform_loc(gl, id, "u_surface_kind"),
        u_refraction: uniform_loc(gl, id, "u_refraction"),
        u_spectrum: uniform_loc(gl, id, "u_spectrum[0]"),
        u_reflection: uniform_loc(gl, id, "u_reflection"),
        u_reflect_blur: uniform_loc(gl, id, "u_reflect_blur"),
        u_lensing: uniform_loc(gl, id, "u_lensing"),
        u_frost: uniform_loc(gl, id, "u_frost"),
        u_absorb: uniform_loc(gl, id, "u_absorb"),
        u_photochromic: uniform_loc(gl, id, "u_photochromic"),
        u_specular: uniform_loc(gl, id, "u_specular"),
        u_shine: uniform_loc(gl, id, "u_shine"),
        u_contact_angle: uniform_loc(gl, id, "u_contact_angle"),
        u_tail: uniform_loc(gl, id, "u_tail"),
        u_tail_length: uniform_loc(gl, id, "u_tail_length"),
        u_bezel: uniform_loc(gl, id, "u_bezel"),
        u_thickness: uniform_loc(gl, id, "u_thickness"),
        u_mask_threshold: uniform_loc(gl, id, "u_mask_threshold"),
        u_fill_color: uniform_loc(gl, id, "u_fill_color"),
        u_fill_alpha: uniform_loc(gl, id, "u_fill_alpha"),
        u_has_fill_color: uniform_loc(gl, id, "u_has_fill_color"),
        u_effective_alpha: uniform_loc(gl, id, "u_effective_alpha"),
    }
}

pub(super) fn compile_shader(
    gl: &ffi::Gles2,
    stage: GLenum,
    src: &str,
) -> Result<GLuint, RenderError> {
    let c_src = CString::new(src).map_err(|_| RenderError::Backend("nul in shader".into()))?;
    unsafe {
        let shader = gl.CreateShader(stage);
        let ptr = c_src.as_ptr();
        gl.ShaderSource(shader, 1, &ptr, ptr::null());
        gl.CompileShader(shader);
        let mut ok: GLint = 0;
        gl.GetShaderiv(shader, ffi::COMPILE_STATUS, &mut ok);
        if ok == 0 {
            let mut len: GLint = 0;
            gl.GetShaderiv(shader, ffi::INFO_LOG_LENGTH, &mut len);
            let mut buf = vec![0u8; (len.max(1)) as usize];
            gl.GetShaderInfoLog(shader, len, ptr::null_mut(), buf.as_mut_ptr().cast());
            gl.DeleteShader(shader);
            let log = String::from_utf8_lossy(&buf);
            return Err(RenderError::Backend(format!(
                "GLSL compile failed: {}",
                log.trim_end_matches('\0')
            )));
        }
        Ok(shader)
    }
}

pub(super) fn link_program(
    gl: &ffi::Gles2,
    vert_src: &str,
    frag_src: &str,
) -> Result<GLuint, RenderError> {
    let vs = compile_shader(gl, ffi::VERTEX_SHADER, vert_src)?;
    let fs = match compile_shader(gl, ffi::FRAGMENT_SHADER, frag_src) {
        Ok(s) => s,
        Err(err) => {
            unsafe { gl.DeleteShader(vs) };
            return Err(err);
        }
    };
    unsafe {
        let prog = gl.CreateProgram();
        gl.AttachShader(prog, vs);
        gl.AttachShader(prog, fs);
        gl.LinkProgram(prog);
        gl.DeleteShader(vs);
        gl.DeleteShader(fs);
        let mut ok: GLint = 0;
        gl.GetProgramiv(prog, ffi::LINK_STATUS, &mut ok);
        if ok == 0 {
            let mut len: GLint = 0;
            gl.GetProgramiv(prog, ffi::INFO_LOG_LENGTH, &mut len);
            let mut buf = vec![0u8; (len.max(1)) as usize];
            gl.GetProgramInfoLog(prog, len, ptr::null_mut(), buf.as_mut_ptr().cast());
            gl.DeleteProgram(prog);
            let log = String::from_utf8_lossy(&buf);
            return Err(RenderError::Backend(format!(
                "GLSL link failed: {}",
                log.trim_end_matches('\0')
            )));
        }
        Ok(prog)
    }
}

pub(super) fn uniform_loc(gl: &ffi::Gles2, prog: GLuint, name: &str) -> GLint {
    let Ok(cname) = CString::new(name) else {
        return -1;
    };
    unsafe { gl.GetUniformLocation(prog, cname.as_ptr()) }
}

pub(super) fn parse_hex_linear_rgb(spec: &str) -> (bool, [f32; 3]) {
    let Some([r, g, b]) = parse_hex_rgb(spec.trim()) else {
        return (false, [0.0; 3]);
    };
    let lin = Srgba::from_u8(r, g, b, 255).to_linear();
    (true, [lin.r, lin.g, lin.b])
}

pub(super) struct SavedGlState {
    pub framebuffer: GLint,
    program: GLint,
    vao: GLint,
    active_tex: GLint,
    viewport: [GLint; 4],
    scissor_box: [GLint; 4],
    blend_enabled: bool,
    scissor_enabled: bool,
    blend_src_rgb: GLint,
    blend_dst_rgb: GLint,
    blend_src_alpha: GLint,
    blend_dst_alpha: GLint,
}

impl SavedGlState {
    pub(super) unsafe fn capture(gl: &ffi::Gles2) -> Self {
        let mut framebuffer = 0;
        let mut program = 0;
        let mut vao = 0;
        let mut active_tex = 0;
        let mut viewport = [0; 4];
        let mut scissor_box = [0; 4];
        let mut blend_src_rgb = 0;
        let mut blend_dst_rgb = 0;
        let mut blend_src_alpha = 0;
        let mut blend_dst_alpha = 0;
        unsafe {
            gl.GetIntegerv(ffi::FRAMEBUFFER_BINDING, &mut framebuffer);
            gl.GetIntegerv(ffi::CURRENT_PROGRAM, &mut program);
            gl.GetIntegerv(ffi::VERTEX_ARRAY_BINDING, &mut vao);
            gl.GetIntegerv(ffi::ACTIVE_TEXTURE, &mut active_tex);
            gl.GetIntegerv(ffi::VIEWPORT, viewport.as_mut_ptr());
            gl.GetIntegerv(ffi::SCISSOR_BOX, scissor_box.as_mut_ptr());
            gl.GetIntegerv(ffi::BLEND_SRC_RGB, &mut blend_src_rgb);
            gl.GetIntegerv(ffi::BLEND_DST_RGB, &mut blend_dst_rgb);
            gl.GetIntegerv(ffi::BLEND_SRC_ALPHA, &mut blend_src_alpha);
            gl.GetIntegerv(ffi::BLEND_DST_ALPHA, &mut blend_dst_alpha);
            let blend_enabled = gl.IsEnabled(ffi::BLEND) != 0;
            let scissor_enabled = gl.IsEnabled(ffi::SCISSOR_TEST) != 0;
            Self {
                framebuffer,
                program,
                vao,
                active_tex,
                viewport,
                scissor_box,
                blend_enabled,
                scissor_enabled,
                blend_src_rgb,
                blend_dst_rgb,
                blend_src_alpha,
                blend_dst_alpha,
            }
        }
    }

    pub(super) unsafe fn restore(&self, gl: &ffi::Gles2) {
        unsafe {
            gl.BindFramebuffer(ffi::FRAMEBUFFER, self.framebuffer as GLuint);
            gl.Viewport(
                self.viewport[0],
                self.viewport[1],
                self.viewport[2],
                self.viewport[3],
            );
            gl.Scissor(
                self.scissor_box[0],
                self.scissor_box[1],
                self.scissor_box[2],
                self.scissor_box[3],
            );
            gl.UseProgram(self.program as GLuint);
            gl.BindVertexArray(self.vao as GLuint);
            gl.ActiveTexture(self.active_tex as GLenum);
            if self.blend_enabled {
                gl.Enable(ffi::BLEND);
            } else {
                gl.Disable(ffi::BLEND);
            }
            if self.scissor_enabled {
                gl.Enable(ffi::SCISSOR_TEST);
            } else {
                gl.Disable(ffi::SCISSOR_TEST);
            }
            gl.BlendFuncSeparate(
                self.blend_src_rgb as GLenum,
                self.blend_dst_rgb as GLenum,
                self.blend_src_alpha as GLenum,
                self.blend_dst_alpha as GLenum,
            );
        }
    }
}
