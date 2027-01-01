//! Windows, menus and panels: what apps ask for them, and what they are told.

mod configures;
mod layer;
mod positioner;
mod toplevel;

pub(crate) use layer::Layer;
pub use layer::LayerWish;
pub use positioner::{Adjust, Place, Positioner, Side};
pub use toplevel::{
    Answers, Sides, TitleBar, TitleBarWish, ToplevelAct, ToplevelState, ToplevelWish,
};
