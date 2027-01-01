//! What people do with keyboards, mice, touchpads, touchscreens and pens, as plain values. Whoever
//! reads devices makes these: libinput's reader, the nested window, the test harness. The engine
//! takes them (`PoiseState::take_input`).
//!
//! An event says what a device did and when, and nothing about windows: no surface, no focus. Only
//! a device that comes allocates.

mod settings;

use std::sync::atomic::{AtomicU32, Ordering};
use std::time::Duration;

use poise_math::Point;
use serde::{Deserialize, Serialize};

pub use settings::{
    AccelProfile, ButtonMap, ClickMethod, DeviceArea, DeviceSettings, DragLock, KeymapSettings,
    ScrollMethod, SendEvents,
};

/// Names a device while it is there. One that comes back is a new one.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
pub struct DeviceId(u32);

impl DeviceId {
    /// One that no device had before.
    #[must_use]
    pub fn unique() -> Self {
        static NEXT: AtomicU32 = AtomicU32::new(0);
        Self(NEXT.fetch_add(1, Ordering::Relaxed))
    }
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct InputEvent {
    pub device: DeviceId,
    /// On the kernel's monotonic clock.
    pub time: Duration,
    pub input: Input,
}

impl InputEvent {
    /// The time in the milliseconds of Wayland, which wrap around.
    #[must_use]
    pub const fn time_ms(&self) -> u32 {
        self.time.as_millis() as u32
    }
}

/// What a device did. Places on a device go from 0 to 1, from its left and its top.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub enum Input {
    /// The device is there. Nothing comes from it before this, nor after [`Input::Removed`].
    Added(Box<Device>),
    Removed,
    /// `code` is the kernel's (`KEY_*`). A held key is not repeated.
    Key {
        code: u32,
        pressed: bool,
    },
    /// How far the pointer moves, in pixels, with and without acceleration.
    Motion {
        by: (f64, f64),
        unaccelerated: (f64, f64),
    },
    MotionAbsolute {
        at: (f64, f64),
    },
    /// `code` is the kernel's (`BTN_*`).
    Button {
        code: u32,
        pressed: bool,
    },
    Scroll(Scroll),
    Gesture(GestureKind, GesturePhase),
    Touch(Touch),
    Pen(Pen),
    Switch {
        switch: Switch,
        on: bool,
    },
}

/// A device that came.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct Device {
    pub name: String,
    pub vendor: u32,
    pub product: u32,
    /// All that it is: a keyboard with a touchpad has both.
    pub types: Vec<DeviceType>,
    /// Part of the computer, not plugged in.
    pub builtin: bool,
    /// Its width and height in millimetres, when it tells.
    pub size_mm: Option<(f64, f64)>,
    /// It has settings of its own: who reads it sets them and says which it took.
    pub configurable: bool,
}

/// What sway tells devices apart by.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub enum DeviceType {
    Keyboard,
    Pointer,
    Touchpad,
    Touch,
    TabletTool,
    TabletPad,
    Switch,
}

impl DeviceType {
    pub const ALL: [Self; 7] = [
        Self::Keyboard,
        Self::Pointer,
        Self::Touchpad,
        Self::Touch,
        Self::TabletTool,
        Self::TabletPad,
        Self::Switch,
    ];

    /// Its name in the config, as in `input type:touchpad`.
    #[must_use]
    pub const fn name(self) -> &'static str {
        match self {
            Self::Keyboard => "keyboard",
            Self::Pointer => "pointer",
            Self::Touchpad => "touchpad",
            Self::Touch => "touch",
            Self::TabletTool => "tablet_tool",
            Self::TabletPad => "tablet_pad",
            Self::Switch => "switch",
        }
    }
}

/// A turn of a wheel, or a move of fingers on a touchpad. `None` for a direction that it has
/// nothing to say about.
#[derive(Debug, Clone, Copy, Default, PartialEq, Serialize, Deserialize)]
pub struct Scroll {
    pub source: ScrollSource,
    /// To the right.
    pub horizontal: Option<ScrollBy>,
    /// Down.
    pub vertical: Option<ScrollBy>,
}

#[derive(Debug, Clone, Copy, Default, PartialEq, Serialize, Deserialize)]
pub struct ScrollBy {
    /// In pixels. 0 from fingers: they were lifted.
    pub distance: f64,
    /// Of a wheel, in 120ths of a step: fine wheels send less than a step at a time.
    pub v120: Option<f64>,
}

impl Scroll {
    /// The same with both forms `factor` times as far.
    #[must_use]
    pub fn scaled(self, factor: f64) -> Self {
        let scale = |by: ScrollBy| ScrollBy {
            distance: by.distance * factor,
            v120: by.v120.map(|v| v * factor),
        };
        Self {
            source: self.source,
            horizontal: self.horizontal.map(scale),
            vertical: self.vertical.map(scale),
        }
    }
}

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
pub enum ScrollSource {
    #[default]
    Wheel,
    Finger,
    Continuous,
    WheelTilt,
}

/// What the fingers do on a touchpad.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub enum GestureKind {
    Swipe,
    Pinch,
    Hold,
}

#[derive(Debug, Clone, Copy, PartialEq, Serialize, Deserialize)]
pub enum GesturePhase {
    Begin {
        fingers: u32,
    },
    /// Not for a hold.
    Update {
        /// How far the fingers moved since the last event, in pixels.
        delta: Point,
        /// The distance between the fingers, 1 at the begin.
        scale: f64,
        /// Degrees clockwise since the last event.
        rotation: f64,
    },
    End {
        cancelled: bool,
    },
}

/// Fingers on a touchscreen. A `slot` is one finger from down to up.
#[derive(Debug, Clone, Copy, PartialEq, Serialize, Deserialize)]
pub enum Touch {
    Down {
        slot: i32,
        at: (f64, f64),
    },
    Motion {
        slot: i32,
        at: (f64, f64),
    },
    Up {
        slot: i32,
    },
    /// It was no finger: a palm, or a pen came near.
    Cancel {
        slot: i32,
    },
    /// The events since the last frame belong together.
    Frame,
}

/// Something that a pen did, and how it is now.
#[derive(Debug, Clone, Copy, PartialEq, Serialize, Deserialize)]
pub struct Pen {
    pub tool: PenTool,
    pub action: PenAction,
    pub at: (f64, f64),
    /// How far it moved in pixels, for a tablet's mouse.
    pub by: (f64, f64),
    pub axes: PenAxes,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub enum PenAction {
    /// Near the surface.
    Near,
    /// Away from it.
    Away,
    /// Only its place or its axes changed.
    Move,
    /// The tip, or the eraser.
    TipDown,
    TipUp,
    /// A button on its side, by the kernel's code.
    Button {
        code: u32,
        pressed: bool,
    },
}

/// What changed about a pen beside its place.
#[derive(Debug, Clone, Copy, Default, PartialEq, Serialize, Deserialize)]
pub struct PenAxes {
    /// From 0 to 1, as the distance.
    pub pressure: Option<f64>,
    pub distance: Option<f64>,
    /// From upright, in degrees: to the right, and towards the user.
    pub tilt: Option<(f64, f64)>,
    /// In degrees clockwise.
    pub rotation: Option<f64>,
    /// From -1 to 1.
    pub slider: Option<f64>,
    /// Degrees and clicks.
    pub wheel: Option<(f64, i32)>,
}

/// One pen, or one end of it.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub struct PenTool {
    pub kind: PenKind,
    /// 0 when it has none.
    pub serial: u64,
    /// Wacom's number for the model.
    pub wacom_id: u64,
    /// The axes that it has.
    pub pressure: bool,
    pub distance: bool,
    pub tilt: bool,
    pub rotation: bool,
    pub slider: bool,
    pub wheel: bool,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub enum PenKind {
    Pen,
    Eraser,
    Brush,
    Pencil,
    Airbrush,
    /// A mouse on the tablet: its place is relative.
    Mouse,
    /// A mouse with a lens.
    Lens,
    Totem,
    Unknown,
}

/// A hardware switch.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub enum Switch {
    Lid,
    Tablet,
}

impl Switch {
    /// The trigger name sway's `bindswitch` uses: `lid:on`, `tablet:off`.
    #[must_use]
    pub const fn trigger(self, on: bool) -> &'static str {
        match (self, on) {
            (Self::Lid, true) => "lid:on",
            (Self::Lid, false) => "lid:off",
            (Self::Tablet, true) => "tablet:on",
            (Self::Tablet, false) => "tablet:off",
        }
    }
}
