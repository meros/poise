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

/// The names that the protocol gives its objects.
pub(crate) mod wire {
    pub use wayland_protocols::xdg::decoration::zv1::server::{
        zxdg_decoration_manager_v1::{self, ZxdgDecorationManagerV1},
        zxdg_toplevel_decoration_v1::{self, ZxdgToplevelDecorationV1},
    };
    pub use wayland_protocols::xdg::dialog::v1::server::{
        xdg_dialog_v1::{self, XdgDialogV1},
        xdg_wm_dialog_v1::{self, XdgWmDialogV1},
    };
    pub use wayland_protocols::xdg::shell::server::{
        xdg_popup::{self, XdgPopup},
        xdg_positioner::{self, XdgPositioner},
        xdg_surface::{self, XdgSurface},
        xdg_toplevel::{self, XdgToplevel},
        xdg_wm_base::{self, XdgWmBase},
    };
    pub use wayland_protocols_wlr::layer_shell::v1::server::{
        zwlr_layer_shell_v1::{self, ZwlrLayerShellV1},
        zwlr_layer_surface_v1::{self, ZwlrLayerSurfaceV1},
    };
}
