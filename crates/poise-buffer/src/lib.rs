//! Pixels in the memory of a graphics card: which formats there are, the buffers, and who made them.
//! Nothing here opens a card, or knows a screen, an app or who draws.
//!
//! - [`format`]: what a format holds, and sets of formats
//! - [`layouts`]: the format of a screen's buffers, and the layouts it is tried with
//! - [`card`]: an open card
//! - [`dmabuf`]: a buffer that goes between programs, cards and renderers
//! - [`allocator`]: who makes buffers
//! - [`dumb`]: makes them on a card for a renderer on the processor
//! - [`gbm`]: makes them on a card, and `fake`, behind the feature of that name, in memory for tests
//! - [`swapchain`]: the buffers that a screen is drawn into in turn
//! - [`fence`]: when a card is done with a piece of work
//! - [`timeline`]: the same for an app and us, in a row of numbers
//!
//! Parts are made from [Smithay](https://github.com/Smithay/smithay)'s code; those files say so.

pub mod allocator;
pub mod card;
pub mod dmabuf;
pub mod dumb;
#[cfg(any(test, feature = "fake"))]
pub mod fake;
pub mod fence;
pub mod format;
pub mod gbm;
pub mod layouts;
pub mod swapchain;
pub mod timeline;

pub use allocator::{Allocator, CardAllocator, CardBuffer};
pub use card::{CardFile, WeakCardFile};
pub use dmabuf::{Dmabuf, WeakDmabuf};
pub use drm::node::{DrmNode, NodeType};
pub use drm_fourcc::{DrmFormat as Format, DrmFourcc as Fourcc, DrmModifier as Modifier};
pub use dumb::DumbAllocator;
pub use fence::Fence;
pub use format::FormatSet;
pub use gbm::{GbmAllocator, GbmBuffer, GbmBufferFlags, GbmDevice};
pub use layouts::Layouts;
pub use swapchain::{Slot, Swapchain};
pub use timeline::{Timeline, TimelinePoint};
