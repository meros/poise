//! The picture in a dmabuf, for GL: nothing is copied.

use std::os::fd::AsRawFd;
use std::sync::Arc;

use poise_buffer::{Dmabuf, Modifier};
use poise_math::{YuvCoding, YuvMatrix, YuvRange};

use super::display::Display;
use super::ffi;
use crate::backend::RenderError;

/// An `EGLImage`. A texture that shows it keeps what it needs of it.
pub struct Image {
    pub handle: ffi::types::EGLImage,
    display: Arc<Display>,
}

// SAFETY: EGL locks its display for each call, whichever thread it comes from.
unsafe impl Send for Image {}
// SAFETY: as above.
unsafe impl Sync for Image {}

impl Drop for Image {
    fn drop(&mut self) {
        // SAFETY: made on this display, and destroyed once.
        unsafe { (self.display.egl.api).DestroyImageKHR(self.display.handle, self.handle) };
    }
}

/// The names of a plane's descriptor, offset, stride and both halves of its modifier.
const PLANES: [[u32; 5]; 4] = [
    [
        ffi::DMA_BUF_PLANE0_FD_EXT,
        ffi::DMA_BUF_PLANE0_OFFSET_EXT,
        ffi::DMA_BUF_PLANE0_PITCH_EXT,
        ffi::DMA_BUF_PLANE0_MODIFIER_LO_EXT,
        ffi::DMA_BUF_PLANE0_MODIFIER_HI_EXT,
    ],
    [
        ffi::DMA_BUF_PLANE1_FD_EXT,
        ffi::DMA_BUF_PLANE1_OFFSET_EXT,
        ffi::DMA_BUF_PLANE1_PITCH_EXT,
        ffi::DMA_BUF_PLANE1_MODIFIER_LO_EXT,
        ffi::DMA_BUF_PLANE1_MODIFIER_HI_EXT,
    ],
    [
        ffi::DMA_BUF_PLANE2_FD_EXT,
        ffi::DMA_BUF_PLANE2_OFFSET_EXT,
        ffi::DMA_BUF_PLANE2_PITCH_EXT,
        ffi::DMA_BUF_PLANE2_MODIFIER_LO_EXT,
        ffi::DMA_BUF_PLANE2_MODIFIER_HI_EXT,
    ],
    [
        ffi::DMA_BUF_PLANE3_FD_EXT,
        ffi::DMA_BUF_PLANE3_OFFSET_EXT,
        ffi::DMA_BUF_PLANE3_PITCH_EXT,
        ffi::DMA_BUF_PLANE3_MODIFIER_LO_EXT,
        ffi::DMA_BUF_PLANE3_MODIFIER_HI_EXT,
    ],
];

impl Image {
    /// `coding`: how a video is read, which an image has from when it is made.
    pub fn of(
        display: &Arc<Display>,
        dmabuf: &Dmabuf,
        coding: Option<YuvCoding>,
    ) -> Result<Self, RenderError> {
        const WHAT_FOR: &str = "showing a buffer of an app without a copy";
        let extensions = &display.extensions;
        extensions.need("EGL_KHR_image_base", WHAT_FOR)?;
        extensions.need("EGL_EXT_image_dma_buf_import", WHAT_FOR)?;
        let layouts = "EGL_EXT_image_dma_buf_import_modifiers";
        if dmabuf.has_modifier() {
            extensions.need(layouts, "a buffer with a layout of its own")?;
        }
        let format = dmabuf.format();
        let (width, height) = dmabuf.size();
        let mut attributes = vec![
            [ffi::WIDTH, width],
            [ffi::HEIGHT, height],
            [ffi::LINUX_DRM_FOURCC_EXT, format.code as u32],
        ];
        if let Some(coding) = coding {
            let matrix = match coding.matrix {
                YuvMatrix::Bt601 => ffi::ITU_REC601_EXT,
                YuvMatrix::Bt709 => ffi::ITU_REC709_EXT,
                YuvMatrix::Bt2020 => ffi::ITU_REC2020_EXT,
            };
            let range = match coding.range {
                YuvRange::Narrow => ffi::YUV_NARROW_RANGE_EXT,
                YuvRange::Full => ffi::YUV_FULL_RANGE_EXT,
            };
            attributes.push([ffi::YUV_COLOR_SPACE_HINT_EXT, matrix]);
            attributes.push([ffi::SAMPLE_RANGE_HINT_EXT, range]);
        }
        // Linear too: without its modifier the driver may take it for one of its own layouts.
        let named = format.modifier != Modifier::Invalid && extensions.has(layouts);
        let modifier: u64 = format.modifier.into();
        for ([file, offset, stride, low, high], plane) in PLANES.iter().zip(dmabuf.planes()) {
            attributes.push([*file, plane.fd.as_raw_fd() as u32]);
            attributes.push([*offset, plane.offset]);
            attributes.push([*stride, plane.stride]);
            if named {
                attributes.push([*low, modifier as u32]);
                attributes.push([*high, (modifier >> 32) as u32]);
            }
        }
        attributes.push([ffi::NONE; 2]);
        let egl = display.egl;
        // SAFETY: a list of names and values that ends with `NONE`; the descriptors are open.
        let handle = unsafe {
            (egl.api).CreateImageKHR(
                display.handle,
                ffi::NO_CONTEXT,
                ffi::LINUX_DMA_BUF_EXT,
                std::ptr::null(),
                attributes.as_ptr().cast(),
            )
        };
        let handle = egl.given(handle).map_err(|e| {
            let (code, modifier) = (format.code, format.modifier);
            RenderError::Backend(format!(
                "the graphics driver refuses a buffer of {width}x{height} {code} {modifier:?}: {e}"
            ))
        })?;
        Ok(Self {
            handle,
            display: display.clone(),
        })
    }
}
