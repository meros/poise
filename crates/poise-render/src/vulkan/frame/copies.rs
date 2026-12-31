//! Copies from one picture to another, outside of a frame's passes.

use poise_math::{
    ColorDescription, ColorPrimaries, Mat3, Mat4, Rect, RenderingIntent, SurfaceColorTransform,
    TransferFunction,
};
use poise_types::OutputTransform;

use super::{Colors, quad_params};
use crate::backend::RenderError;
use crate::vulkan::Texture;
use crate::vulkan::device::{Device, Image, ImageState};
use crate::vulkan::pipelines::{Pipelines, Program};
use crate::vulkan::recorder::{Load, Recorder, Vertices};
use crate::vulkan::shaders::{self, Block, NoParams};

/// Copies `texture` to `dst` as RGB, still in the client's encoding.
pub(in crate::vulkan) fn copy_rgb(
    dev: &Device,
    pipelines: &Pipelines,
    rec: &mut Recorder,
    texture: &Texture,
    dst: &Image,
) -> Result<(), RenderError> {
    let same = SurfaceColorTransform {
        src_transfer: TransferFunction::ExtendedLinear,
        gamut_matrix: Mat3::IDENTITY,
        decode_scale: 1.0,
        src_peak_ref: 1.0,
        undo_display_curve: false,
    };
    // A video has no alpha to keep.
    let opaque = texture.opaque || texture.image.chroma.is_some();
    fill_with_texture(
        dev, pipelines, rec, texture, opaque, None, &same, false, dst,
    )
}

/// Decodes `texture` into the linear target `dst`, which it fills. With `halve`, `dst` is half as
/// wide and high, and each of its pixels is the light of the four under it.
#[allow(clippy::too_many_arguments)]
pub(in crate::vulkan) fn decode_texture(
    dev: &Device,
    pipelines: &Pipelines,
    rec: &mut Recorder,
    texture: &Texture,
    opaque: bool,
    src: Option<Rect>,
    working: &ColorPrimaries,
    halve: bool,
    dst: &Image,
) -> Result<(), RenderError> {
    let color = SurfaceColorTransform::new(
        &ColorDescription::srgb(),
        working,
        RenderingIntent::Perceptual,
    );
    let foreign = texture.image.state.get() == ImageState::Foreign;
    if foreign {
        rec.use_image(dev, &texture.image, ImageState::Sampled);
    }
    let done = fill_with_texture(
        dev, pipelines, rec, texture, opaque, src, &color, halve, dst,
    );
    if foreign && done.is_ok() {
        rec.use_image(dev, &texture.image, ImageState::Foreign);
    } else if foreign {
        // None of this recording will run.
        texture.image.state.set(ImageState::Foreign);
    }
    done
}

#[allow(clippy::too_many_arguments)]
fn fill_with_texture(
    dev: &Device,
    pipelines: &Pipelines,
    rec: &mut Recorder,
    texture: &Texture,
    opaque: bool,
    src: Option<Rect>,
    color: &SurfaceColorTransform,
    halve: bool,
    dst: &Image,
) -> Result<(), RenderError> {
    let size = [dst.width as f32, dst.height as f32];
    // As it is stored: it is turned when it is drawn.
    let src = texture.sampling(src, OutputTransform::Normal, texture.y_inverted);
    rec.open(dev, dst, Load::Clear([0.0; 4]), None);
    rec.draw(
        dev,
        pipelines,
        Program::Surface,
        &quad_params(&Mat4::IDENTITY, (size[0], size[1]), size),
        &shaders::surface::Params {
            u_src_uv: src.uv,
            u_swapped: src.swapped,
            u_opaque: i32::from(opaque),
            u_srgb_blend: 0,
            u_shape: [0.0, 0.0, size[0], size[1]],
            u_corner_radii: [0.0; 4],
            u_squircle_exp: 2.0,
            u_opacity: 1.0,
            u_src_tf: color.src_transfer.shader_code() as i32,
            u_power_exp: color.src_transfer.power_exponent(),
            u_decode_scale: color.decode_scale,
            u_undo_display_curve: 0,
            u_gamut_mat: color.gamut_matrix.to_cols_array(),
            u_fill_key: [0.0; 4],
            u_fill_key_tolerance: 0.0,
            u_fill_key_ramp: 0.0,
            u_halve: if halve {
                size.map(|side| 0.25 / side)
            } else {
                [0.0; 2]
            },
        },
        &[&texture.image],
        Vertices::Quad,
    )?;
    rec.close(dev);
    rec.use_image(dev, dst, ImageState::Sampled);
    Ok(())
}

/// Runs `program` over all of `dst`.
pub(in crate::vulkan) fn fill_from<F: Block>(
    dev: &Device,
    pipelines: &Pipelines,
    rec: &mut Recorder,
    program: Program,
    frag: &F,
    src: &Image,
    dst: &Image,
) -> Result<(), RenderError> {
    rec.use_image(dev, src, ImageState::Sampled);
    rec.open(dev, dst, Load::Clear([0.0; 4]), None);
    rec.draw(
        dev,
        pipelines,
        program,
        &NoParams,
        frag,
        &[src],
        Vertices::Quad,
    )?;
    rec.close(dev);
    rec.use_image(dev, dst, ImageState::Sampled);
    Ok(())
}

pub(super) fn srgb_to(colors: &Colors) -> SurfaceColorTransform {
    SurfaceColorTransform::new(
        &ColorDescription::srgb(),
        &colors.space.primaries,
        RenderingIntent::Perceptual,
    )
}
