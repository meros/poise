//! Pixels in the memory of a graphics card: which formats there are, the buffers, and who made them.
//! Nothing here opens a card, or knows a screen, an app or who draws.
//!
//! - [`format`]: what a format holds, and sets of formats
//! - [`layouts`]: the format of a screen's buffers, and the layouts it is tried with
//! - [`card`]: an open card
//! - [`dmabuf`]: a buffer that goes between programs, cards and renderers
//! - [`gbm`]: makes buffers on a card
//! - [`swapchain`]: the buffers that a screen is drawn into in turn
//!
//! Parts are made from [Smithay](https://github.com/Smithay/smithay)'s code; those files say so.

pub mod card;
pub mod dmabuf;
pub mod format;
pub mod gbm;
pub mod layouts;
pub mod swapchain;

pub use card::{CardFile, WeakCardFile};
pub use dmabuf::{Dmabuf, WeakDmabuf};
pub use drm::node::{DrmNode, NodeType};
pub use drm_fourcc::{DrmFormat as Format, DrmFourcc as Fourcc, DrmModifier as Modifier};
pub use format::FormatSet;
pub use gbm::{GbmAllocator, GbmBuffer, GbmBufferFlags, GbmDevice};
pub use layouts::Layouts;
pub use swapchain::{Allocator, Slot, Swapchain};
