//! How a screen's planes turn YUV into RGB: the KMS properties `COLOR_ENCODING` and `COLOR_RANGE`.
//!
//! They belong to the plane and stay until somebody sets them, also a program on another console.
//! Smithay does not know them. A buffer in RGB is shown as it is, whatever they say.

use poise_math::{YuvCoding, YuvMatrix, YuvRange};
use smithay::reexports::drm::control::atomic::AtomicModeReq;
use smithay::reexports::drm::control::{
    AtomicCommitFlags, Device as ControlDevice, plane, property,
};
use tracing::debug;

const ENCODING: &str = "COLOR_ENCODING";
const RANGE: &str = "COLOR_RANGE";

const fn matrix_name(matrix: YuvMatrix) -> &'static str {
    match matrix {
        YuvMatrix::Bt601 => "ITU-R BT.601 YCbCr",
        YuvMatrix::Bt709 => "ITU-R BT.709 YCbCr",
        YuvMatrix::Bt2020 => "ITU-R BT.2020 YCbCr",
    }
}

const fn range_name(range: YuvRange) -> &'static str {
    match range {
        YuvRange::Narrow => "YCbCr limited range",
        YuvRange::Full => "YCbCr full range",
    }
}

#[derive(Debug)]
struct Choice {
    property: property::Handle,
    /// By the kernel's names.
    values: Vec<(String, u64)>,
    now: u64,
}

impl Choice {
    fn value(&self, name: &str) -> Option<u64> {
        self.values.iter().find(|(n, _)| n == name).map(|v| v.1)
    }

    fn name(&self) -> Option<&str> {
        let now = self.values.iter().find(|v| v.1 == self.now)?;
        Some(&now.0)
    }
}

#[derive(Debug)]
pub(super) struct PlaneColor {
    plane: plane::Handle,
    /// Matrix and range. `None`: the driver does not say what it does.
    choices: Option<[Choice; 2]>,
}

impl PlaneColor {
    /// Asks the kernel, which has to be done again when another program may have had the screen.
    pub fn of<D: ControlDevice>(device: &D, plane: plane::Handle) -> Self {
        let choices = choice(device, plane, ENCODING).zip(choice(device, plane, RANGE));
        Self {
            plane,
            choices: choices.map(|(encoding, range)| [encoding, range]),
        }
    }

    pub const fn plane(&self) -> plane::Handle {
        self.plane
    }

    /// Has the plane read YUV as `coding` says. `false`: it cannot, and the buffer must be drawn.
    ///
    /// Only a change costs anything: a commit of its own, which may take a refresh. So no flip may
    /// be in flight.
    pub fn set<D: ControlDevice>(&mut self, device: &D, coding: YuvCoding) -> bool {
        let Some(choices) = &mut self.choices else {
            return false;
        };
        let names = [matrix_name(coding.matrix), range_name(coding.range)];
        let [Some(encoding), Some(range)] = [0, 1].map(|i| choices[i].value(names[i])) else {
            return false;
        };
        let wanted = [encoding, range];
        if choices.each_ref().map(|c| c.now) == wanted {
            return true;
        }
        let mut request = AtomicModeReq::new();
        for (choice, value) in choices.iter().zip(wanted) {
            let value = property::Value::Unknown(value);
            request.add_property(self.plane, choice.property, value);
        }
        if let Err(err) = device.atomic_commit(AtomicCommitFlags::empty(), request) {
            debug!(plane = ?self.plane, ?coding, "the plane does not take the coding: {err}");
            return false;
        }
        for (choice, value) in choices.iter_mut().zip(wanted) {
            choice.now = value;
        }
        true
    }

    /// The matrix and the range that are set, for `poisectl debug dump`.
    pub fn debug_json(&self) -> serde_json::Value {
        let names = self
            .choices
            .as_ref()
            .map(|c| c.each_ref().map(Choice::name));
        serde_json::json!(names)
    }
}

fn choice<D: ControlDevice>(device: &D, plane: plane::Handle, name: &str) -> Option<Choice> {
    let set = device.get_properties(plane).ok()?;
    let (handles, values) = set.as_props_and_values();
    handles.iter().zip(values).find_map(|(&property, &now)| {
        let info = device.get_property(property).ok()?;
        if info.name().to_str() != Ok(name) {
            return None;
        }
        let property::ValueType::Enum(all) = info.value_type() else {
            return None;
        };
        let values = (all.values().1.iter())
            .map(|v| (v.name().to_string_lossy().into_owned(), v.value()))
            .collect();
        Some(Choice {
            property,
            values,
            now,
        })
    })
}
