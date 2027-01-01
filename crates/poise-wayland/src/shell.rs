//! Windows, menus and panels: what apps ask for them, and what they are told.

mod configures;
mod layer;
mod positioner;

pub use layer::LayerWish;
pub(crate) use layer::{Layer, LayerSaid};
pub use positioner::{Adjust, Place, Positioner, Side};
