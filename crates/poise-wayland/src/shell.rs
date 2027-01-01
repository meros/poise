//! Windows, menus and panels: what apps ask for them, and what they are told.

mod configures;
mod decoration;
mod dialog;
mod layer;
mod popup;
mod positioner;
mod toplevel;
mod xdg;

pub(crate) use configures::Configures;
pub use layer::LayerWish;
pub(crate) use layer::{Layer, LayerSaid};
pub(crate) use popup::Popup;
pub use positioner::{Adjust, Place, Positioner, Side};
pub(crate) use toplevel::Toplevel;
pub use toplevel::{
    Answers, Sides, TitleBar, TitleBarWish, ToplevelAct, ToplevelState, ToplevelWish,
};
pub(crate) use xdg::{ShellSaid, Shells};
