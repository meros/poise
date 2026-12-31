//! From what the screens show to what they are to show: the kernel's request, and nothing else.

use std::fmt;
use std::os::fd::{AsRawFd, BorrowedFd};

use drm::control::{connector, crtc, plane};
use poise_buffer::format::is_yuv;
use poise_math::{YuvCoding, YuvRange};
use poise_types::OutputTransform;

use crate::properties::{Id, Objects, PlaneProperties, Properties, named};
use crate::request::Request;
use crate::state::{Gamma, Layer, Lit, OutputState, Signal};

/// How a commit may go.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Way {
    /// With the next refresh, and never with a black moment: what needs a mode set is refused.
    Flip,
    /// At once, in the middle of a refresh. Only pictures may change.
    Tear,
    /// Sets modes, lights screens and turns them off, and trains links that went bad anew. The call
    /// waits for the screens, which may go black meanwhile.
    Modeset,
}

/// What goes with one commit alone, for a plane that is in use.
#[derive(Debug, Clone, Copy)]
pub struct Update<'a> {
    pub plane: plane::Handle,
    /// The picture is shown once this file signals.
    pub ready: Option<BorrowedFd<'a>>,
    /// What changed in the picture since the last commit, in its pixels: left, top, right, bottom.
    /// Empty: anything may have.
    pub damage: &'a [[i32; 4]],
}

/// Why a state is not shown. Everything stays as it was.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Refusal {
    /// The card has not got this property, or not this value of it.
    Lacks(&'static str),
    /// The card has no such screen, connector or plane, or no longer.
    NoSuch(&'static str),
    /// Another screen has the connector or the plane, now or in the same commit. A plane has to be
    /// off for a commit before it goes to another screen.
    Taken(crtc::Handle),
    /// It cannot be without [`Way::Modeset`].
    NeedsModeset,
    /// More changes than [`Way::Tear`] can show.
    CannotTear,
    /// The commit before is not done. It says nothing about the state: the same can be tried again
    /// after the next refresh.
    Busy,
    /// Another session has the card. It says nothing about the state.
    Away,
    /// The card is no longer there.
    Gone,
    /// The driver's answer, as an error number.
    Kernel(i32),
}

impl fmt::Display for Refusal {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Lacks(what) => write!(f, "the card has no {what}"),
            Self::NoSuch(what) => write!(f, "the card has no such {what}"),
            Self::Taken(by) => write!(f, "in use by {by:?}"),
            Self::NeedsModeset => write!(f, "it needs a mode set"),
            Self::CannotTear => write!(f, "only pictures can change in the middle of a refresh"),
            Self::Busy => write!(f, "the commit before is not done"),
            Self::Away => write!(f, "another session has the card"),
            Self::Gone => write!(f, "the card is gone"),
            Self::Kernel(errno) => std::io::Error::from_raw_os_error(*errno).fmt(f),
        }
    }
}

impl std::error::Error for Refusal {}

/// What is known of a screen.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Known {
    /// The card shows this.
    As(OutputState),
    /// Another program had the card. These are still on the screen, set as nobody knows how.
    Left {
        /// It is dark, whatever is on it.
        dark: bool,
        connectors: Vec<connector::Handle>,
        planes: Vec<plane::Handle>,
    },
}

impl Known {
    const fn lit(&self) -> Option<&Lit> {
        match self {
            Self::As(state) => state.lit(),
            Self::Left { .. } => None,
        }
    }

    fn connectors(&self) -> &[connector::Handle] {
        match self {
            Self::As(OutputState::On(lit)) => std::slice::from_ref(&lit.connector),
            Self::As(OutputState::Off) => &[],
            Self::Left { connectors, .. } => connectors,
        }
    }

    fn planes(&self) -> impl Iterator<Item = plane::Handle> {
        let (layers, left): (&[Layer], &[_]) = match self {
            Self::As(OutputState::On(lit)) => (&lit.layers, &[]),
            Self::As(OutputState::Off) => (&[], &[]),
            Self::Left { planes, .. } => (&[], planes),
        };
        layers.iter().map(|l| l.plane).chain(left.iter().copied())
    }
}

/// What every screen of a card shows. The kernel tests them together.
pub type CardState = Vec<(crtc::Handle, Known)>;

/// What is on each screen by the kernel's word, which says nothing of how it is set.
pub fn left_on(objects: &Objects) -> CardState {
    let on = |properties: &[_], screen| {
        let id = named(properties, "CRTC_ID");
        id.is_some_and(|p| p.value == u64::from(u32::from(screen)))
    };
    let screens = objects.crtcs.iter().map(|(screen, all)| {
        let connectors = objects.connectors.iter().filter(|c| on(&c.1, *screen));
        let planes = objects.planes.iter().filter(|p| on(&p.1, *screen));
        let active = named(all, "ACTIVE").is_some_and(|p| p.value != 0);
        let left = Known::Left {
            dark: !active,
            connectors: connectors.map(|c| c.0).collect(),
            planes: planes.map(|p| p.0.id).collect(),
        };
        (*screen, left)
    });
    screens.collect()
}

/// A screen, and what it is to show.
pub type Wanted<'a> = (crtc::Handle, &'a OutputState);

/// Writes into `request` what brings the screens in `wanted` from `now` to there. All others stay.
///
/// Only what changes is written, as some screens go black when a property is repeated. Where nothing
/// is known, or a plane or a screen was off, everything is written, also what is empty.
///
/// `test`: the request is only asked about. It leaves out the gamma ramp, which some drivers apply
/// even then.
pub fn plan(
    now: &CardState,
    wanted: &[Wanted<'_>],
    updates: &[Update<'_>],
    way: Way,
    test: bool,
    card: &Properties,
    request: &mut Request,
) -> Result<(), Refusal> {
    request.clear();
    let mut plan = Plan {
        now,
        wanted,
        updates,
        way,
        test,
        card,
        request,
    };
    if let Some(update) = updates.iter().find(|u| !plan.is_used(u.plane)) {
        debug_assert!(false, "{:?} is updated and shows nothing", update.plane);
        return Err(Refusal::NoSuch("plane in use"));
    }
    wanted.iter().try_for_each(|screen| plan.screen(*screen))
}

struct Plan<'a> {
    now: &'a CardState,
    wanted: &'a [Wanted<'a>],
    updates: &'a [Update<'a>],
    way: Way,
    test: bool,
    card: &'a Properties,
    request: &'a mut Request,
}

impl Plan<'_> {
    fn is_used(&self, plane: plane::Handle) -> bool {
        let mut lit = self.wanted.iter().filter_map(|w| w.1.lit());
        lit.any(|lit| lit.layers.iter().any(|l| l.plane == plane))
    }

    fn screen(&mut self, (crtc, new): Wanted<'_>) -> Result<(), Refusal> {
        let now = self.now.iter().find(|s| s.0 == crtc);
        let now = &now.ok_or(Refusal::NoSuch("screen"))?.1;
        match new.lit() {
            Some(new) => {
                self.check_free(crtc, new)?;
                self.crtc(crtc, now, new)?;
                self.connector(crtc, now, new)?;
            }
            None if *now == Known::As(OutputState::Off) => return Ok(()),
            None => self.crtc_off(crtc)?,
        }
        self.release(now, new.lit());
        let layers = new.lit().map_or(&[][..], |lit| &lit.layers);
        for layer in layers {
            let known = now.lit().map_or(&[][..], |lit| &lit.layers);
            let old = known.iter().find(|old| old.plane == layer.plane);
            self.layer(crtc, old, layer)?;
        }
        Ok(())
    }

    /// No other screen has the connector or a plane of `new`, before the commit or after it.
    fn check_free(&self, crtc: crtc::Handle, new: &Lit) -> Result<(), Refusal> {
        for (i, layer) in new.layers.iter().enumerate() {
            if new.layers[..i].iter().any(|l| l.plane == layer.plane) {
                return Err(Refusal::Taken(crtc));
            }
        }
        let has = |plane| new.layers.iter().any(|l| l.plane == plane);
        for (other, now) in self.now.iter().filter(|s| s.0 != crtc) {
            let taken = match self.wanted.iter().find(|w| w.0 == *other) {
                Some((_, OutputState::Off)) => false,
                Some((_, OutputState::On(lit))) => {
                    lit.connector == new.connector || lit.layers.iter().any(|l| has(l.plane))
                }
                None => now.connectors().contains(&new.connector),
            };
            if taken || now.planes().any(has) {
                return Err(Refusal::Taken(*other));
            }
        }
        Ok(())
    }

    /// Something other than a picture changes.
    const fn lasting(&self) -> Result<(), Refusal> {
        match self.way {
            Way::Tear => Err(Refusal::CannotTear),
            Way::Flip | Way::Modeset => Ok(()),
        }
    }

    fn crtc(&mut self, crtc: crtc::Handle, now: &Known, new: &Lit) -> Result<(), Refusal> {
        let has = self.card.crtc(crtc).ok_or(Refusal::NoSuch("screen"))?;
        let old = now.lit();
        let same_mode = old.is_some_and(|o| o.mode == new.mode && o.connector == new.connector);
        let unknown = matches!(now, Known::Left { .. });
        if self.way == Way::Modeset || !same_mode {
            self.lasting()?;
            // What another program left may be this very mode, and the kernel can tell.
            if self.way != Way::Modeset && !unknown {
                return Err(Refusal::NeedsModeset);
            }
            self.request.set(crtc, has.active, 1);
            self.request.set_mode(crtc, has.mode, new.mode);
        }
        if old.is_none_or(|o| o.vrr != new.vrr) {
            match has.vrr {
                Some(vrr) => {
                    self.lasting()?;
                    self.request.set(crtc, vrr, new.vrr.into());
                }
                None if new.vrr => return Err(Refusal::Lacks("VRR_ENABLED")),
                None => {}
            }
        }
        if old.is_none_or(|o| o.gamma != new.gamma) {
            match (has.gamma, &new.gamma) {
                (_, Gamma::Left) | (None, Gamma::Off) => {}
                (None, Gamma::Ramp(_)) => return Err(Refusal::Lacks("GAMMA_LUT")),
                (Some(id), new) => {
                    self.lasting()?;
                    match new {
                        Gamma::Ramp(steps) if !self.test => {
                            self.request.set_gamma(crtc, id, steps);
                        }
                        Gamma::Off if !self.test => self.request.set(crtc, id, 0),
                        _ => {}
                    }
                }
            }
        }
        if old.is_none() {
            for id in [has.degamma, has.ctm].into_iter().flatten() {
                self.request.set(crtc, id, 0);
            }
        }
        Ok(())
    }

    fn crtc_off(&mut self, crtc: crtc::Handle) -> Result<(), Refusal> {
        if self.way != Way::Modeset {
            return Err(Refusal::NeedsModeset);
        }
        let has = self.card.crtc(crtc).ok_or(Refusal::NoSuch("screen"))?;
        let used = [Some(has.active), Some(has.mode), has.vrr];
        for id in used.into_iter().flatten() {
            self.request.set(crtc, id, 0);
        }
        Ok(())
    }

    fn connector(&mut self, crtc: crtc::Handle, now: &Known, new: &Lit) -> Result<(), Refusal> {
        let id = new.connector;
        let has = self
            .card
            .connector(id)
            .ok_or(Refusal::NoSuch("connector"))?;
        let old = now.lit().filter(|old| old.connector == id);
        if self.way == Way::Modeset || old.is_none() {
            self.request.set(id, has.crtc, u32::from(crtc).into());
            // A link that went bad is tried again only when told so.
            if let Some(link) = has.link_status {
                self.request.set(id, link, LINK_GOOD);
            }
        }
        let Signal {
            hdr,
            colors,
            max_bpc,
        } = new.signal;
        let old = old.map(|old| old.signal);
        if old.is_none_or(|o| o.hdr != hdr) {
            match (has.hdr, hdr) {
                (None, Some(_)) => return Err(Refusal::Lacks("HDR_OUTPUT_METADATA")),
                (None, None) => {}
                (Some(id_), Some(hdr)) => {
                    self.lasting()?;
                    self.request.set_hdr(id, id_, hdr);
                }
                (Some(id_), None) => {
                    self.lasting()?;
                    self.request.set(id, id_, 0);
                }
            }
        }
        if old.is_none_or(|o| o.colors != colors) {
            match has.colors(colors) {
                Some((property, value)) => {
                    self.lasting()?;
                    self.request.set(id, property, value);
                }
                None if colors == Default::default() => {}
                None => return Err(Refusal::Lacks("Colorspace")),
            }
        }
        if let Some(bits) = max_bpc.filter(|_| old.is_none_or(|o| o.max_bpc != max_bpc)) {
            if self.way != Way::Modeset {
                return Err(Refusal::NeedsModeset);
            }
            let property = has.max_bpc.ok_or(Refusal::Lacks("max bpc"))?;
            self.request.set(id, property, bits.into());
        }
        Ok(())
    }

    /// Turns off what the screen had and `new` has not. What is no longer on the card needs nothing.
    fn release(&mut self, now: &Known, new: Option<&Lit>) {
        for &connector in now.connectors() {
            let mut lit = self.wanted.iter().filter_map(|w| w.1.lit());
            if lit.any(|lit| lit.connector == connector) {
                continue;
            }
            if let Some(has) = self.card.connector(connector) {
                self.request.set(connector, has.crtc, 0);
            }
        }
        for plane in now.planes() {
            if new.is_some_and(|new| new.layers.iter().any(|l| l.plane == plane)) {
                continue;
            }
            if let Some(has) = self.card.plane(plane) {
                self.request.set(plane, has.picture, 0);
                self.request.set(plane, has.crtc, 0);
            }
        }
    }

    fn layer(
        &mut self,
        crtc: crtc::Handle,
        old: Option<&Layer>,
        new: &Layer,
    ) -> Result<(), Refusal> {
        let plane = new.plane;
        let has = self.card.plane(plane).ok_or(Refusal::NoSuch("plane"))?;
        let update = self.updates.iter().find(|u| u.plane == plane);
        if update.is_some() || old.is_none_or(|o| o.picture != new.picture) {
            let picture = u32::from(new.picture.id());
            self.request.set(plane, has.picture, picture.into());
        }
        if let Some(ready) = update.and_then(|u| u.ready) {
            let fence = has.fence.ok_or(Refusal::Lacks("IN_FENCE_FD"))?;
            self.request.set(plane, fence, ready.as_raw_fd() as u64);
        }
        // Without it the kernel takes everything as changed, which is never wrong.
        if let (Some(id), Some(update)) = (has.damage, update)
            && !update.damage.is_empty()
        {
            self.request.set_damage(plane, id, update.damage);
        }
        if old.is_none() {
            self.lasting()?;
            self.request.set(plane, has.crtc, u32::from(crtc).into());
            if let Some((id, value)) = has.blend {
                self.request.set(plane, id, value);
            }
        }
        if old.is_none_or(|o| o.crop != new.crop) {
            let crop = new.crop;
            self.four(
                plane,
                has.crop,
                [crop.x, crop.y, crop.width, crop.height].map(u64::from),
            )?;
        }
        if old.is_none_or(|o| o.place != new.place) {
            let place = new.place;
            let [x, y] = [place.x, place.y].map(|v| i64::from(v) as u64);
            self.four(
                plane,
                has.place,
                [x, y, place.width.into(), place.height.into()],
            )?;
        }
        if old.is_none_or(|o| o.transform != new.transform) {
            let normal = new.transform == OutputTransform::Normal;
            let turn = turn_bits(new.transform);
            self.optional(plane, has.rotation, turn, normal, "rotation")?;
        }
        if old.is_none_or(|o| o.alpha != new.alpha) {
            let opaque = new.alpha == u16::MAX;
            self.optional(plane, has.alpha, new.alpha.into(), opaque, "alpha")?;
        }
        if old.is_none_or(|o| coding(o) != coding(new)) {
            self.coding(plane, has, new)?;
        }
        Ok(())
    }

    fn four(&mut self, plane: plane::Handle, ids: [Id; 4], to: [u64; 4]) -> Result<(), Refusal> {
        self.lasting()?;
        for (id, value) in ids.into_iter().zip(to) {
            self.request.set(plane, id, value);
        }
        Ok(())
    }

    /// `plain`: a plane without the property does this by itself.
    fn optional(
        &mut self,
        plane: plane::Handle,
        id: Option<Id>,
        value: u64,
        plain: bool,
        name: &'static str,
    ) -> Result<(), Refusal> {
        match id {
            Some(id) => {
                self.lasting()?;
                self.request.set(plane, id, value);
                Ok(())
            }
            None if plain => Ok(()),
            None => Err(Refusal::Lacks(name)),
        }
    }

    fn coding(
        &mut self,
        plane: plane::Handle,
        has: &PlaneProperties,
        new: &Layer,
    ) -> Result<(), Refusal> {
        let YuvCoding { matrix, range } = coding(new);
        let choices = [
            (has.matrix(matrix), "COLOR_ENCODING"),
            (has.range(range), "COLOR_RANGE"),
        ];
        for (choice, name) in choices {
            match choice {
                Some((id, value)) => {
                    self.lasting()?;
                    self.request.set(plane, id, value);
                }
                None if is_yuv(new.picture.format().code) => return Err(Refusal::Lacks(name)),
                None => {}
            }
        }
        Ok(())
    }
}

/// The kernel's `DRM_MODE_LINK_STATUS_GOOD`.
pub const LINK_GOOD: u64 = 0;

/// What the plane is told of the colours. NVIDIA's driver takes RGB for the narrow range unless
/// told otherwise.
fn coding(layer: &Layer) -> YuvCoding {
    if is_yuv(layer.picture.format().code) {
        layer.coding
    } else {
        YuvCoding {
            range: YuvRange::Full,
            ..YuvCoding::default()
        }
    }
}

/// The kernel's `DRM_MODE_ROTATE_*`, exactly one, and `DRM_MODE_REFLECT_X`. It mirrors first and then
/// turns against the clock, as [`OutputTransform`] does.
const fn turn_bits(transform: OutputTransform) -> u64 {
    const MIRRORED: u64 = 1 << 4;
    match transform {
        OutputTransform::Normal => 1,
        OutputTransform::Rotate90 => 1 << 1,
        OutputTransform::Rotate180 => 1 << 2,
        OutputTransform::Rotate270 => 1 << 3,
        OutputTransform::Flipped => MIRRORED | 1,
        OutputTransform::Flipped90 => MIRRORED | 1 << 1,
        OutputTransform::Flipped180 => MIRRORED | 1 << 2,
        OutputTransform::Flipped270 => MIRRORED | 1 << 3,
    }
}

#[cfg(test)]
mod tests;
