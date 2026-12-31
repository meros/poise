//! Clients' video buffers as textures.
//!
//! Smithay cannot say how a video buffer is coded, and an `EGLImage` has that from when it is made. So
//! those are made here, one for each dmabuf and coding, and kept until the dmabuf is gone: a video
//! commits its few buffers in turn.

use std::collections::HashMap;
use std::os::fd::AsRawFd;
use std::sync::Arc;

use poise_buffer::{Dmabuf, WeakDmabuf};
use poise_math::{YuvCoding, YuvMatrix, YuvRange};
use smithay::backend::egl::display::EGLDisplayHandle;
use smithay::backend::egl::ffi::egl;
use smithay::backend::egl::ffi::egl::types::EGLImage;
use smithay::backend::renderer::gles::GlesTexture;

use super::{GlDevice, GlTexture, ImportedTexture, ffi};
use crate::backend::RenderError;

/// The `EGLImage` behind a texture.
#[derive(Debug)]
struct VideoImage {
    display: Arc<EGLDisplayHandle>,
    image: EGLImage,
}

impl Drop for VideoImage {
    fn drop(&mut self) {
        // SAFETY: made on this display, which the handle keeps. A texture that still shows it keeps
        // what it needs.
        unsafe { egl::DestroyImageKHR(**self.display, self.image) };
    }
}

/// The video textures of a device.
#[derive(Default)]
pub(super) struct VideoTextures(HashMap<(WeakDmabuf, YuvCoding), (VideoImage, ImportedTexture)>);

impl VideoTextures {
    pub fn forget_gone(&mut self) {
        self.0.retain(|(dmabuf, _), _| !dmabuf.is_gone());
    }
}

impl GlDevice {
    pub(super) fn import_video(
        &mut self,
        dmabuf: &Dmabuf,
        coding: YuvCoding,
        opaque: bool,
    ) -> Result<ImportedTexture, RenderError> {
        self.videos.forget_gone();
        let key = (dmabuf.weak(), coding);
        if let Some((image, texture)) = self.videos.0.get(&key) {
            let (image, texture) = (image.image, texture.clone());
            self.give_image(image, Some(texture.texture.id()))?;
            return Ok(ImportedTexture { opaque, ..texture });
        }
        let display = self.gl.egl_context().display().get_display_handle();
        let image = make_image(display, dmabuf, coding)?;
        let id = self.give_image(image.image, None)?;
        let (width, height) = dmabuf.size();
        let size = (width as i32, height as i32).into();
        // SAFETY: made in this context, and nothing else has the name of it.
        let texture = unsafe { GlesTexture::from_raw(&self.gl, None, true, id, size) };
        let mut texture = ImportedTexture::from_dmabuf(GlTexture(texture), true, opaque);
        texture.y_inverted = dmabuf.y_inverted();
        self.videos.0.insert(key, (image, texture.clone()));
        Ok(texture)
    }

    /// Gives `image` to a texture, a new one for `None`. A texture gets its image again for each
    /// import, as Smithay does it with RGB: the client has drawn into the buffer since.
    fn give_image(&mut self, image: EGLImage, texture: Option<u32>) -> Result<u32, RenderError> {
        const TARGET: u32 = ffi::TEXTURE_EXTERNAL_OES;
        // SAFETY: the context is current, and the caller keeps the image alive.
        self.with_gl(|gl| unsafe {
            let id = texture.unwrap_or_else(|| {
                let mut id = 0;
                gl.GenTextures(1, &raw mut id);
                id
            });
            gl.BindTexture(TARGET, id);
            gl.EGLImageTargetTexture2DOES(TARGET, image);
            gl.BindTexture(TARGET, 0);
            id
        })
    }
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
    let (width, height) = dmabuf.size();
    let mut attributes: Vec<u32> = vec![
        egl::WIDTH,
        width,
        egl::HEIGHT,
        height,
        egl::LINUX_DRM_FOURCC_EXT,
        format.code as u32,
        egl::YUV_COLOR_SPACE_HINT_EXT,
        matrix,
        egl::SAMPLE_RANGE_HINT_EXT,
        range,
    ];
    let modifier: u64 = format.modifier.into();
    for ([fd_name, offset_name, stride_name, low, high], plane) in
        PLANES.into_iter().zip(dmabuf.planes())
    {
        let fd = plane.fd.as_raw_fd() as u32;
        attributes.extend([fd_name, fd]);
        attributes.extend([offset_name, plane.offset, stride_name, plane.stride]);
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
