//! What the engine tells the shell, inline in the protocol handler that saw it, after
//! [`crate::World`] already shows the change.
//!
//! Only the events that Poise has today are here: windows, client requests and outputs. Keys,
//! pointer, devices, timers and frames come with `trait Shell` (step 8).

use poise_math::Point;
use poise_types::{OutputId, WindowId};

use crate::{Edges, OutputInfo, WindowChanges, WindowInfo};

#[derive(Debug, Clone, PartialEq)]
pub enum Event {
    /// At the window's initial commit, so its title, app id and parent are known. The window has
    /// its id already.
    WindowOpened {
        window: WindowId,
    },
    WindowChanged {
        window: WindowId,
        changes: WindowChanges,
    },
    /// `World` no longer has the window; this is its last state.
    WindowClosed {
        window: WindowId,
        last: Box<WindowInfo>,
    },
    /// The client asked for something. The shell decides; the engine answers the client with a
    /// configure either way.
    Request {
        window: WindowId,
        request: Request,
    },
    OutputAdded {
        output: OutputId,
    },
    OutputChanged {
        output: OutputId,
    },
    OutputRemoved {
        output: OutputId,
        last: Box<OutputInfo>,
    },
}

#[derive(Debug, Clone, Copy, PartialEq)]
pub enum Request {
    /// `output` is the one the client named, if any. `before_open`: the client asked before its
    /// initial commit, and the request arrives right after [`Event::WindowOpened`].
    Fullscreen {
        output: Option<OutputId>,
        before_open: bool,
    },
    Unfullscreen,
    Maximise,
    Unmaximise,
    Minimise,
    /// An interactive move or resize with the pointer (`edges` are the ones that move).
    Move,
    Resize {
        edges: Edges,
    },
    Activate,
    WindowMenu {
        at: Point,
    },
}
