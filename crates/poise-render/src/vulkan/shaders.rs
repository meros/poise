//! The GLES shader sources as SPIR-V, with a typed uniform block for each stage (`build.rs`).

/// A `std140` uniform block.
pub(super) trait Block {
    const SIZE: usize;
    /// Writes the block to the start of `out`, which holds at least [`Self::SIZE`] bytes.
    fn write(&self, out: &mut [u8]);
}

/// A stage without uniforms.
pub(super) struct NoParams;

impl Block for NoParams {
    const SIZE: usize = 0;
    fn write(&self, _out: &mut [u8]) {}
}

pub(super) trait Scalar: Copy {
    fn bytes(self) -> [u8; 4];
}

impl Scalar for f32 {
    fn bytes(self) -> [u8; 4] {
        self.to_ne_bytes()
    }
}

impl Scalar for i32 {
    fn bytes(self) -> [u8; 4] {
        self.to_ne_bytes()
    }
}

pub(super) fn put<T: Scalar>(out: &mut [u8], offset: usize, values: &[T]) {
    for (slot, v) in out[offset..].chunks_exact_mut(4).zip(values) {
        slot.copy_from_slice(&v.bytes());
    }
}

include!(concat!(env!("OUT_DIR"), "/vk_shaders.rs"));
