//! `zwp_tablet_manager_v2`: pens, and the tablets and screens that they work on. Pads are not told of.
//!
//! An app hears of every tablet, and of a pen once it was used over an app that knows pens.
//!
//! `removed` is never sent: GTK 4 (4.24.1) crashes when it still has events of the pen to read then, or when
//! the pen's cursor hears of a scale later. A tablet that is unplugged is silent, and the same when it is back.

mod grip;

use poise_types::SurfaceId;
use poise_types::input::{Device, PenAxes, PenKind, PenTool};
use smithay::wayland::compositor::{get_role, give_role};
use wayland_server::protocol::wl_surface::WlSurface;
use wayland_server::{DataInit, DisplayHandle, Resource};

pub use grip::PenPart;
use grip::{Grip, Word};

use crate::dispatch::{Call, Global, Host, Interface, Plain};
use crate::{ClientEvent, Clients, CursorLook, CursorOf, CursorWish, Serial};

/// The names that the protocol gives its objects.
pub(crate) mod wire {
    pub use wayland_protocols::wp::tablet::zv2::server::{
        zwp_tablet_manager_v2::{self, ZwpTabletManagerV2},
        zwp_tablet_seat_v2::ZwpTabletSeatV2,
        zwp_tablet_tool_v2::{self, ZwpTabletToolV2},
        zwp_tablet_v2::ZwpTabletV2,
    };
}

/// What a surface is that shows where the pointer or a pen is. Said to the copy, which says the same of the
/// pointer's (until #290).
const CURSOR_ROLE: &str = "cursor_image";

/// Names a tablet, or a screen that pens work on. The host chooses the number.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct TabletId(pub u32);

/// A pen at work.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct PenId {
    pub tablet: TabletId,
    pub tool: PenTool,
}

/// Which pens are one for the apps: one with a serial number is the same on every tablet.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
struct Kind {
    tool: PenTool,
    only_on: Option<TabletId>,
}

impl From<PenId> for Kind {
    fn from(pen: PenId) -> Self {
        Self {
            tool: pen.tool,
            only_on: (pen.tool.serial == 0).then_some(pen.tablet),
        }
    }
}

/// What an app has of pens.
#[derive(Debug)]
struct Desk {
    seat: wire::ZwpTabletSeatV2,
    tablets: Vec<(TabletId, wire::ZwpTabletV2)>,
    tools: Vec<(Kind, wire::ZwpTabletToolV2)>,
}

#[derive(Debug)]
struct Tablet {
    id: TabletId,
    name: String,
    vendor: u32,
    product: u32,
}

#[derive(Debug)]
struct Pen {
    kind: Kind,
    grip: Grip<Over>,
}

/// Where a pen is.
#[derive(Debug)]
struct Over {
    surface: SurfaceId,
    on: TabletId,
    tablet: wire::ZwpTabletV2,
    tool: wire::ZwpTabletToolV2,
}

#[derive(Debug, Default)]
pub(crate) struct Pens {
    desks: Vec<Desk>,
    tablets: Vec<Tablet>,
    pens: Vec<Pen>,
}

impl Pens {
    /// Whether an app has a pen over it by `tool`.
    pub(crate) fn has_app(&self, tool: &wire::ZwpTabletToolV2) -> bool {
        let mut over = self.pens.iter().filter_map(|p| p.grip.over());
        over.any(|o| o.tool == *tool)
    }

    fn pen(&mut self, pen: PenId) -> Option<&mut Pen> {
        let kind = pen.into();
        self.pens.iter_mut().find(|p| p.kind == kind)
    }

    /// The objects of the app of `surface` for `pen`. An app that gave one of them back wants no pen.
    fn objects(
        &self,
        pen: PenId,
        surface: &WlSurface,
    ) -> Option<(&wire::ZwpTabletV2, &wire::ZwpTabletToolV2)> {
        let (kind, app) = (Kind::from(pen), surface.id());
        let mut desks = self.desks.iter();
        desks.find_map(|desk| {
            if !desk.seat.id().same_client_as(&app) {
                return None;
            }
            let tablet = desk.tablets.iter().find(|(id, _)| *id == pen.tablet)?;
            let tool = desk.tools.iter().find(|(k, _)| *k == kind)?;
            Some((&tablet.1, &tool.1))
        })
    }
}

impl Desk {
    fn tell_tablet<H: Host>(&mut self, display: &DisplayHandle, tablet: &Tablet) {
        let Some(client) = self.seat.client() else {
            return;
        };
        let version = self.seat.version();
        let Ok(object) = H::create::<wire::ZwpTabletV2>(&client, display, version, ()) else {
            return;
        };
        self.seat.tablet_added(&object);
        object.name(tablet.name.clone());
        object.id(tablet.vendor, tablet.product);
        object.done();
        self.tablets.push((tablet.id, object));
    }

    fn tell_pen<H: Host>(&mut self, display: &DisplayHandle, kind: Kind) {
        use wire::zwp_tablet_tool_v2::Capability;
        let Some(client) = self.seat.client() else {
            return;
        };
        let version = self.seat.version();
        let Ok(object) = H::create::<wire::ZwpTabletToolV2>(&client, display, version, ()) else {
            return;
        };
        let tool = kind.tool;
        let halves = |n: u64| ((n >> 32) as u32, n as u32);
        self.seat.tool_added(&object);
        object._type(type_of(tool.kind));
        let (high, low) = halves(tool.serial);
        object.hardware_serial(high, low);
        let (high, low) = halves(tool.wacom_id);
        object.hardware_id_wacom(high, low);
        for (has, what) in [
            (tool.pressure, Capability::Pressure),
            (tool.distance, Capability::Distance),
            (tool.tilt, Capability::Tilt),
            (tool.slider, Capability::Slider),
            (tool.rotation, Capability::Rotation),
            (tool.wheel, Capability::Wheel),
        ] {
            if has {
                object.capability(what);
            }
        }
        object.done();
        self.tools.push((kind, object));
    }
}

const fn type_of(kind: PenKind) -> wire::zwp_tablet_tool_v2::Type {
    use wire::zwp_tablet_tool_v2::Type;
    match kind {
        PenKind::Pen | PenKind::Totem | PenKind::Unknown => Type::Pen,
        PenKind::Eraser => Type::Eraser,
        PenKind::Brush => Type::Brush,
        PenKind::Pencil => Type::Pencil,
        PenKind::Airbrush => Type::Airbrush,
        PenKind::Mouse => Type::Mouse,
        PenKind::Lens => Type::Lens,
    }
}

impl Over {
    /// Everything but [`Word::Near`], which needs a place. What is said is a frame of its own: an app may
    /// take `proximity_in` at once and `proximity_out` with the frame, and would lose the pen.
    fn tell(&self, word: Word, time_ms: u32) -> Serial {
        use wire::zwp_tablet_tool_v2::ButtonState;
        let (tool, serial) = (&self.tool, Serial::next());
        let button = |code, state| tool.button(serial.raw(), code, state);
        match word {
            Word::Near => {}
            Word::Down(PenPart::Tip) => tool.down(serial.raw()),
            // Some draw on after `up` while there is pressure.
            Word::Up(PenPart::Tip) => {
                tool.pressure(0);
                tool.up();
            }
            Word::Down(PenPart::Button(code)) => button(code, ButtonState::Pressed),
            Word::Up(PenPart::Button(code)) => button(code, ButtonState::Released),
            Word::Away => tool.proximity_out(),
        }
        tool.frame(time_ms);
        serial
    }

    fn enter(&self, surface: &WlSurface, at: (f64, f64), time_ms: u32) {
        self.tool
            .proximity_in(Serial::next().raw(), &self.tablet, surface);
        self.tool.motion(at.0, at.1);
        self.tool.frame(time_ms);
    }

    fn motion(&self, at: (f64, f64), axes: &PenAxes, time_ms: u32) {
        let part = |v: f64| (v * 65535.0).round();
        let tool = &self.tool;
        tool.motion(at.0, at.1);
        if let Some(pressure) = axes.pressure {
            tool.pressure(part(pressure) as u32);
        }
        if let Some(distance) = axes.distance {
            tool.distance(part(distance) as u32);
        }
        if let Some((x, y)) = axes.tilt {
            tool.tilt(x, y);
        }
        if let Some(slider) = axes.slider {
            tool.slider(part(slider) as i32);
        }
        if let Some(degrees) = axes.rotation {
            tool.rotation(degrees);
        }
        if let Some((degrees, clicks)) = axes.wheel {
            tool.wheel(degrees, clicks);
        }
        tool.frame(time_ms);
    }
}

impl<H: Host> Clients<H> {
    /// Pens can work on `device`, now or from now on. It has the same `id` each time.
    pub fn add_tablet(&mut self, id: TabletId, device: &Device) {
        if self.pens.tablets.iter().any(|t| t.id == id) {
            return;
        }
        let tablet = Tablet {
            id,
            name: device.name.clone(),
            vendor: device.vendor,
            product: device.product,
        };
        for desk in &mut self.pens.desks {
            desk.tell_tablet::<H>(&self.display, &tablet);
        }
        self.pens.tablets.push(tablet);
    }

    /// Whether the app of `surface` hears of `pen` itself. Another one knows only the mouse.
    #[must_use]
    pub fn takes_pen(&self, pen: PenId, surface: SurfaceId) -> bool {
        let Some(surface) = self.surfaces.object(surface) else {
            return false;
        };
        let (kind, app) = (Kind::from(pen), surface.id());
        if self.pens.pens.iter().any(|p| p.kind == kind) {
            return self.pens.objects(pen, surface).is_some();
        }
        let mut desks = self.pens.desks.iter();
        desks.any(|desk| desk.seat.id().same_client_as(&app))
    }

    /// `pen` is at the place `at` of `surface`, and nowhere else. `false`: nobody hears of it, as
    /// [`Self::takes_pen`] says.
    pub fn move_pen(
        &mut self,
        pen: PenId,
        surface: SurfaceId,
        at: (f64, f64),
        axes: &PenAxes,
        time_ms: u32,
    ) -> bool {
        let Some(object) = self.surfaces.object(surface).cloned() else {
            self.pen_leaves(pen, time_ms);
            return false;
        };
        if let Some(over) = self.pens.pen(pen).and_then(|p| p.grip.over())
            && over.surface == surface
            && over.on == pen.tablet
        {
            over.motion(at, axes, time_ms);
            return true;
        }
        if !self.takes_pen(pen, surface) {
            self.pen_leaves(pen, time_ms);
            return false;
        }
        self.know_pen(pen);
        let over = self.pens.objects(pen, &object).map(|(tablet, tool)| Over {
            surface,
            on: pen.tablet,
            tablet: tablet.clone(),
            tool: tool.clone(),
        });
        let Some(known) = self.pens.pen(pen) else {
            return false;
        };
        known.grip.go(over, |over, word| match word {
            Word::Near => over.enter(&object, at, time_ms),
            word => {
                over.tell(word, time_ms);
            }
        });
        // The pen arrives in a frame of its own, without its axes.
        if let Some(over) = known.grip.over()
            && *axes != PenAxes::default()
        {
            over.motion(at, axes, time_ms);
        }
        known.grip.over().is_some()
    }

    /// Tell the apps of `pen` when it is used for the first time.
    fn know_pen(&mut self, pen: PenId) {
        if self.pens.pen(pen).is_some() {
            return;
        }
        let kind = pen.into();
        for desk in &mut self.pens.desks {
            desk.tell_pen::<H>(&self.display, kind);
        }
        self.pens.pens.push(Pen {
            kind,
            grip: Grip::default(),
        });
    }

    /// The tip or a button went down or came up. Returns the number of what the app heard. `None`: nobody
    /// has the pen, or it was so already.
    pub fn press_pen(
        &mut self,
        pen: PenId,
        part: PenPart,
        down: bool,
        time_ms: u32,
    ) -> Option<Serial> {
        let mut serial = None;
        let known = self.pens.pen(pen)?;
        known.grip.press(part, down, |over, word| {
            serial = Some(over.tell(word, time_ms));
        });
        serial
    }

    /// No app has `pen` from now on. What it holds comes up first. `false`: none had it.
    pub fn pen_leaves(&mut self, pen: PenId, time_ms: u32) -> bool {
        let Some(known) = self.pens.pen(pen) else {
            return false;
        };
        // The same pen may be at work on another tablet.
        let had = known.grip.over().is_some_and(|o| o.on == pen.tablet);
        if had {
            known.grip.go(None, |over, word| {
                over.tell(word, time_ms);
            });
        }
        had
    }

    /// The surface that `pen` was last told to be over. It may be gone.
    #[must_use]
    pub fn pen_is_over(&self, pen: PenId) -> Option<SurfaceId> {
        let kind = pen.into();
        let known = self.pens.pens.iter().find(|p| p.kind == kind)?;
        let over = known.grip.over().filter(|o| o.on == pen.tablet)?;
        Some(over.surface)
    }
}

impl Global for wire::ZwpTabletManagerV2 {
    const VERSION: u32 = 1;
}

impl Interface for wire::ZwpTabletManagerV2 {
    type Data = Plain;

    fn request<H: Host>(
        call: Call<'_, Self, H>,
        request: Self::Request,
        new: &mut DataInit<'_, H>,
    ) -> Option<ClientEvent> {
        use wire::zwp_tablet_manager_v2::Request;
        if let Request::GetTabletSeat { tablet_seat, .. } = request {
            let mut desk = Desk {
                seat: H::init(new, tablet_seat, ()),
                tablets: Vec::new(),
                tools: Vec::new(),
            };
            let Clients { pens, display, .. } = call.clients;
            for tablet in &pens.tablets {
                desk.tell_tablet::<H>(display, tablet);
            }
            for pen in &pens.pens {
                desk.tell_pen::<H>(display, pen.kind);
            }
            pens.desks.push(desk);
        }
        None
    }
}

impl Interface for wire::ZwpTabletSeatV2 {
    type Data = Plain;

    fn request<H: Host>(
        _: Call<'_, Self, H>,
        _: Self::Request,
        _: &mut DataInit<'_, H>,
    ) -> Option<ClientEvent> {
        None
    }

    /// The pen that is over the app leaves it with the next that it does.
    fn gone<H: Host>(clients: &mut Clients<H>, seat: &Self, (): &Plain) -> Option<ClientEvent> {
        clients.pens.desks.retain(|d| d.seat != *seat);
        None
    }
}

impl Interface for wire::ZwpTabletV2 {
    type Data = Plain;

    fn request<H: Host>(
        _: Call<'_, Self, H>,
        _: Self::Request,
        _: &mut DataInit<'_, H>,
    ) -> Option<ClientEvent> {
        None
    }

    fn gone<H: Host>(clients: &mut Clients<H>, tablet: &Self, (): &Plain) -> Option<ClientEvent> {
        for desk in &mut clients.pens.desks {
            desk.tablets.retain(|(_, t)| t != tablet);
        }
        None
    }
}

impl Interface for wire::ZwpTabletToolV2 {
    type Data = Plain;

    fn request<H: Host>(
        call: Call<'_, Self, H>,
        request: Self::Request,
        _: &mut DataInit<'_, H>,
    ) -> Option<ClientEvent> {
        use wire::zwp_tablet_tool_v2::{Error, Request};
        let Request::SetCursor {
            surface,
            hotspot_x,
            hotspot_y,
            ..
        } = request
        else {
            return None;
        };
        if !call.clients.pens.has_app(call.object) {
            return None;
        }
        let look = match surface {
            None => CursorLook::Hidden,
            Some(surface) => {
                if get_role(&surface) != Some(CURSOR_ROLE)
                    && give_role(&surface, CURSOR_ROLE).is_err()
                {
                    let why = "Given wl_surface has another role.";
                    call.object.post_error(Error::Role, why);
                    return None;
                }
                CursorLook::Surface {
                    surface: call.clients.surfaces.name(&surface),
                    hotspot: (hotspot_x, hotspot_y),
                }
            }
        };
        let of = CursorOf::Pen;
        Some(CursorWish { of, look }.into())
    }

    fn gone<H: Host>(clients: &mut Clients<H>, tool: &Self, (): &Plain) -> Option<ClientEvent> {
        for desk in &mut clients.pens.desks {
            desk.tools.retain(|(_, t)| t != tool);
        }
        for pen in &mut clients.pens.pens {
            if pen.grip.over().is_some_and(|o| o.tool == *tool) {
                pen.grip.forget();
            }
        }
        None
    }
}
