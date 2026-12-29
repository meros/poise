//! Clients' dmabufs as textures.
//!
//! RGB goes through Smithay, which keeps a texture for each dmabuf. Smithay cannot say how a video
//! buffer is coded, and an `EGLImage` has that from when it is made. So those are made here, one for
//! each dmabuf and coding, and kept until the dmabuf is gone: a video commits its few buffers in turn.

use std::collections::HashMap;
use std::os::fd::AsRawFd;
use std::sync::{Arc, Mutex, PoisonError};

use poise_math::{YuvCoding, YuvMatrix, YuvRange, is_yuv_format};
use smithay::backend::allocator::Buffer as _;
use smithay::backend::allocator::dmabuf::{Dmabuf, WeakDmabuf};
use smithay::backend::egl::display::EGLDisplayHandle;
use smithay::backend::egl::ffi::egl;
use smithay::backend::egl::ffi::egl::types::EGLImage;
use smithay::backend::renderer::ImportDma;
use smithay::backend::renderer::gles::{GlesRenderer, GlesTexture, ffi};

use super::ImportedTexture;
use crate::backend::RenderError;

/// The `EGLImage` behind a texture.
#[derive(Debug)]
struct VideoImage {
    display: Arc<EGLDisplayHandle>,
    image: EGLImage,
}

// SAFETY: the display has a lock of its own, and an image belongs to no thread.
unsafe impl Send for VideoImage {}
// SAFETY: as above.
unsafe impl Sync for VideoImage {}

impl Drop for VideoImage {
    fn drop(&mut self) {
        // SAFETY: made on this display, which the handle keeps. A texture that still shows it keeps
        // what it needs.
        unsafe { egl::DestroyImageKHR(**self.display, self.image) };
    }
}

/// The video textures of a renderer, in the user data of its context.
#[derive(Default, Clone)]
struct VideoTextures(Arc<Mutex<Kept>>);

type Kept = HashMap<(WeakDmabuf, YuvCoding), (VideoImage, ImportedTexture)>;

/// The texture of a client's `dmabuf`, which copies nothing. RGB has no use for `coding`.
pub fn import_dmabuf(
    renderer: &mut GlesRenderer,
    dmabuf: &Dmabuf,
    coding: YuvCoding,
    opaque: bool,
) -> Result<ImportedTexture, RenderError> {
    if is_yuv_format(dmabuf.format().code as u32) {
        return import_video(renderer, dmabuf, coding, opaque);
    }
    let context = renderer.egl_context();
    let is_external = !context.dmabuf_render_formats().contains(&dmabuf.format());
    let texture = renderer
        .import_dmabuf(dmabuf, None)
        .map_err(|e| RenderError::Backend(format!("import of a dmabuf: {e}")))?;
    Ok(ImportedTexture::from_dmabuf(texture, is_external, opaque))
}

fn import_video(
    renderer: &mut GlesRenderer,
    dmabuf: &Dmabuf,
    coding: YuvCoding,
    opaque: bool,
) -> Result<ImportedTexture, RenderError> {
    let user_data = renderer.egl_context().user_data();
    user_data.insert_if_missing_threadsafe(VideoTextures::default);
    let textures = user_data
        .get::<VideoTextures>()
        .cloned()
        .unwrap_or_default();
    let mut kept = textures.0.lock().unwrap_or_else(PoisonError::into_inner);
    kept.retain(|(dmabuf, _), _| !dmabuf.is_gone());
    let key = (dmabuf.weak(), coding);
    if let Some((image, texture)) = kept.get(&key) {
        bind(renderer, image, Some(texture.texture.tex_id()))?;
        let mut texture = texture.clone();
        texture.opaque = opaque;
        return Ok(texture);
    }
    let display = renderer.egl_context().display().get_display_handle();
    let image = make_image(display, dmabuf, coding)?;
    let id = bind(renderer, &image, None)?;
    // SAFETY: made on this renderer, which nothing else has the name of.
    let texture = unsafe { GlesTexture::from_raw(renderer, None, true, id, dmabuf.size()) };
    let mut texture = ImportedTexture::from_dmabuf(texture, true, opaque);
    texture.y_inverted = dmabuf.y_inverted();
    kept.insert(key, (image, texture.clone()));
    Ok(texture)
}

/// Gives `image` to a texture, a new one for `None`. A texture gets its image again for each import,
/// as Smithay does it with RGB: the client has drawn into the buffer since.
fn bind(
    renderer: &mut GlesRenderer,
    image: &VideoImage,
    texture: Option<u32>,
) -> Result<u32, RenderError> {
    const TARGET: u32 = ffi::TEXTURE_EXTERNAL_OES;
    renderer
        // SAFETY: the context is current, and `image` is alive.
        .with_context(|gl| unsafe {
            let id = texture.unwrap_or_else(|| {
                let mut id = 0;
                gl.GenTextures(1, &raw mut id);
                id
            });
            gl.BindTexture(TARGET, id);
            gl.EGLImageTargetTexture2DOES(TARGET, image.image);
            gl.BindTexture(TARGET, 0);
            id
        })
        .map_err(|e| RenderError::Backend(format!("texture of a video buffer: {e}")))
}

/// Asks the driver for an image that is read as `coding` says.
fn make_image(
    display: Arc<EGLDisplayHandle>,
    dmabuf: &Dmabuf,
    coding: YuvCoding,
) -> Result<VideoImage, RenderError> {
    /// Descriptor, offset, stride and both halves of the modifier.
    const PLANES: [[u32; 5]; 4] = [
        [
            egl::DMA_BUF_PLANE0_FD_EXT,
            egl::DMA_BUF_PLANE0_OFFSET_EXT,
            egl::DMA_BUF_PLANE0_PITCH_EXT,
            egl::DMA_BUF_PLANE0_MODIFIER_LO_EXT,
            egl::DMA_BUF_PLANE0_MODIFIER_HI_EXT,
        ],
        [
            egl::DMA_BUF_PLANE1_FD_EXT,
            egl::DMA_BUF_PLANE1_OFFSET_EXT,
            egl::DMA_BUF_PLANE1_PITCH_EXT,
            egl::DMA_BUF_PLANE1_MODIFIER_LO_EXT,
            egl::DMA_BUF_PLANE1_MODIFIER_HI_EXT,
        ],
        [
            egl::DMA_BUF_PLANE2_FD_EXT,
            egl::DMA_BUF_PLANE2_OFFSET_EXT,
            egl::DMA_BUF_PLANE2_PITCH_EXT,
            egl::DMA_BUF_PLANE2_MODIFIER_LO_EXT,
            egl::DMA_BUF_PLANE2_MODIFIER_HI_EXT,
        ],
        [
            egl::DMA_BUF_PLANE3_FD_EXT,
            egl::DMA_BUF_PLANE3_OFFSET_EXT,
            egl::DMA_BUF_PLANE3_PITCH_EXT,
            egl::DMA_BUF_PLANE3_MODIFIER_LO_EXT,
            egl::DMA_BUF_PLANE3_MODIFIER_HI_EXT,
        ],
    ];
    let matrix = match coding.matrix {
        YuvMatrix::Bt601 => egl::ITU_REC601_EXT,
        YuvMatrix::Bt709 => egl::ITU_REC709_EXT,
        YuvMatrix::Bt2020 => egl::ITU_REC2020_EXT,
    };
    let range = match coding.range {
        YuvRange::Narrow => egl::YUV_NARROW_RANGE_EXT,
        YuvRange::Full => egl::YUV_FULL_RANGE_EXT,
    };
    let format = dmabuf.format();
    let mut attributes: Vec<u32> = vec![
        egl::WIDTH,
        dmabuf.width(),
        egl::HEIGHT,
        dmabuf.height(),
        egl::LINUX_DRM_FOURCC_EXT,
        format.code as u32,
        egl::YUV_COLOR_SPACE_HINT_EXT,
        matrix,
        egl::SAMPLE_RANGE_HINT_EXT,
        range,
    ];
    let modifier: u64 = format.modifier.into();
    let planes = dmabuf.handles().zip(dmabuf.offsets().zip(dmabuf.strides()));
    for ([fd_name, offset_name, stride_name, low, high], (fd, (offset, stride))) in
        PLANES.into_iter().zip(planes)
    {
        let fd = fd.as_raw_fd().cast_unsigned();
        attributes.extend([fd_name, fd, offset_name, offset, stride_name, stride]);
        if dmabuf.has_modifier() {
            attributes.extend([low, modifier as u32, high, (modifier >> 32) as u32]);
        }
    }
    attributes.push(egl::NONE);
    // SAFETY: a list of names and values that ends with `NONE`; the descriptors are open.
    let image = unsafe {
        egl::CreateImageKHR(
            **display,
            egl::NO_CONTEXT,
            egl::LINUX_DMA_BUF_EXT,
            std::ptr::null(),
            attributes.as_ptr().cast(),
        )
    };
    if image == egl::NO_IMAGE_KHR {
        return Err(RenderError::Backend(format!(
            "the driver does not take a video buffer {format:?}"
        )));
    }
    Ok(VideoImage { display, image })
}
