use bitflags::bitflags;

/// Description of physical tablet tool
#[derive(Debug, Clone, Hash, Eq, PartialEq)]
pub struct TabletToolDescriptor {
    /// The tool type is the high-level type of the tool and usually decides the interaction expected from this tool.
    pub tool_type: TabletToolType,
    /// Unique hardware serial number of the tool
    pub hardware_serial: u64,
    /// Hardware id in Wacom’s format
    pub hardware_id_wacom: u64,
    /// Tool capabilities
    /// Notifies the client of any capabilities of this tool, beyond the main set of x/y axes and tip up/down detection
    pub capabilities: TabletToolCapabilities,
}

/// Describes the physical type of tool. The physical type of tool generally defines its base usage.
#[derive(Debug, Clone, Copy, Hash, Eq, PartialEq)]
pub enum TabletToolType {
    /// A generic pen.
    Pen,
    /// Eraser
    Eraser,
    /// A paintbrush-like tool.
    Brush,
    /// Physical drawing tool, e.g. Wacom Inking Pen
    Pencil,
    /// An airbrush-like tool.
    Airbrush,
    /// A mouse bound to the tablet.
    Mouse,
    /// A mouse tool with a lens.
    Lens,
    /// A rotary device with positional and rotation data.  
    Totem,
    /// Type of the device is not known or does not match any known ones
    Unknown,
}

bitflags! {
    /// Describes extra capabilities on a tablet.
    ///
    /// Any tool must provide x and y values, extra axes are device-specific.
    #[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
    pub struct TabletToolCapabilities: u32 {
        /// Tilt axes
        const TILT = 1;
        /// Pressure axis
        const PRESSURE = 2;
        /// Distance axis
        const DISTANCE = 4;
        /// Z-rotation axis
        const ROTATION = 16;
        /// Slider axis
        const SLIDER = 32;
        /// Wheel axis
        const WHEEL = 64;
    }
}
