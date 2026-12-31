use poise_scene::BufferHandle;
use poise_types::OutputTransform;

/// A buffer of the first generation.
pub fn buffer(id: u64, w: u32, h: u32, opaque: bool) -> BufferHandle {
    BufferHandle {
        id,
        width: w,
        height: h,
        opaque,
        generation: 1,
        turn: OutputTransform::Normal,
    }
}
