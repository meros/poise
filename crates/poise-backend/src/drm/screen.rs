//! One screen of a graphics card: which of the card's layers it has, and how a frame gets there.
//!
//! A [`Screen`] is asked to show pictures and asks the kernel once, without a test before. Where a
//! refusal means the same for every frame, it is answered here: the frame needs a mode set, or the
//! driver takes no fence. Where it changes what has to be drawn, the caller gets it. The screen shows
//! what it did then, and stays lit.
//!
//! It knows no scene, renderer or app, so all of this is tested on the fake card of `poise-kms`.

use std::os::fd::AsFd;
use std::time::Duration;

use poise_buffer::Fence;
use poise_kms::{
    Card, CommitId, Crop, Framebuffer, Gamma, Layer, Lit, OutputState, Place, Refusal, Signal,
    Update, Way,
};
use poise_math::YuvCoding;
use poise_types::OutputTransform;
use smithay::reexports::drm::control::{Mode, PlaneType, connector, crtc, plane};
use tracing::warn;

/// How long a frame waits for its drawing where the driver does not. The GPU may hang.
const FENCE_LIMIT: Duration = Duration::from_secs(1);

/// The layers that a screen has to itself.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Planes {
    pub primary: plane::Handle,
    /// `None`: the pointer is drawn. In a virtual machine the kernel hides this layer from Poise.
    pub cursor: Option<plane::Handle>,
    /// For windows, in front of the primary and behind the pointer.
    pub overlays: Vec<plane::Handle>,
    /// Those and the ones that lie elsewhere now.
    claimed: Vec<plane::Handle>,
}

impl Planes {
    /// Takes what `crtc` can have and no other screen of the card has, by `taken`. Some drivers offer
    /// one layer to every screen. `None`: no picture can be shown there.
    #[must_use]
    pub fn claim(card: &Card, crtc: crtc::Handle, taken: &[&Self]) -> Option<Self> {
        let free = |kind| {
            let planes = card.planes().filter(move |p| p.kind == kind);
            planes
                .filter(|p| p.crtcs.contains(&crtc) && !taken.iter().any(|t| t.has(p.id)))
                .map(|p| p.id)
        };
        let mut all = Self {
            primary: free(PlaneType::Primary).next()?,
            cursor: free(PlaneType::Cursor).next(),
            overlays: Vec::new(),
            claimed: free(PlaneType::Overlay).collect(),
        };
        all.look_again(card);
        Some(all)
    }

    /// Another program may have put the layers in another order, where the driver lets it. One whose
    /// driver does not tell has the usual order.
    pub fn look_again(&mut self, card: &Card) {
        let (primary, cursor) = (self.primary, self.cursor);
        let between = |plane: &&plane::Handle| {
            card.is_above(**plane, primary) != Some(false)
                && cursor.and_then(|cursor| card.is_above(cursor, **plane)) != Some(false)
        };
        self.overlays = self.claimed.iter().filter(between).copied().collect();
    }

    fn has(&self, plane: plane::Handle) -> bool {
        self.primary == plane || self.cursor == Some(plane) || self.claimed.contains(&plane)
    }
}

/// A picture for a layer, new in this frame.
#[derive(Debug, Clone)]
pub struct Picture<'a> {
    pub picture: Framebuffer,
    pub crop: Crop,
    pub place: Place,
    pub transform: OutputTransform,
    pub alpha: u16,
    pub coding: YuvCoding,
    /// Signals when it is drawn. `None`: it is, or the kernel knows.
    pub ready: Option<&'a Fence>,
    /// What changed since the last frame, in its pixels: left, top, right, bottom. Empty: all of it.
    pub damage: &'a [[i32; 4]],
}

impl Picture<'_> {
    fn on(&self, plane: plane::Handle) -> Layer {
        Layer {
            plane,
            picture: self.picture.clone(),
            crop: self.crop,
            place: self.place,
            transform: self.transform,
            alpha: self.alpha,
            coding: self.coding,
        }
    }
}

/// The pointer on its own layer.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Pointer {
    pub picture: Framebuffer,
    pub size: (u32, u32),
    pub at: (i32, i32),
}

impl Pointer {
    fn on(&self, plane: plane::Handle) -> Layer {
        Layer {
            plane,
            picture: self.picture.clone(),
            crop: Crop::whole(self.size),
            place: Place {
                x: self.at.0,
                y: self.at.1,
                width: self.size.0,
                height: self.size.1,
            },
            transform: OutputTransform::Normal,
            alpha: u16::MAX,
            coding: YuvCoding::default(),
        }
    }
}

/// Whether the driver waits for the drawing by itself.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Fences {
    Untried,
    Taken,
    Refused,
}

/// See the [module](self).
#[derive(Debug)]
pub struct Screen {
    pub crtc: crtc::Handle,
    pub connector: connector::Handle,
    pub planes: Planes,
    /// The next frame sets it, if another one is on the screen.
    pub mode: Mode,
    /// How the colours go over the cable. When it changes, the next frame is the first with it.
    pub signal: Signal,
    /// Such a change goes straight to the new picture. Without it the screen is turned off first, as a
    /// picture in the wrong colours can be very bright, and some screens stay black without a pause.
    pub direct: bool,
    /// More bits for a colour were refused. They are not asked for again.
    bits_refused: bool,
    /// What the colours go through last. A night light sets it.
    gamma: Gamma,
    /// The next commit brings it.
    gamma_due: bool,
    gamma_refused: bool,
    vrr: bool,
    /// The next frame sets the mode, also the same.
    mode_due: bool,
    fences: Fences,
    modesets: u32,
    /// What was last asked for. Kept for its memory.
    wanted: OutputState,
}

impl Screen {
    #[must_use]
    pub fn new(
        crtc: crtc::Handle,
        connector: connector::Handle,
        planes: Planes,
        mode: Mode,
    ) -> Self {
        Self {
            crtc,
            connector,
            planes,
            mode,
            signal: Signal::default(),
            direct: false,
            bits_refused: false,
            // Another program may have left its own.
            gamma: Gamma::Off,
            gamma_due: false,
            gamma_refused: false,
            vrr: false,
            mode_due: false,
            fences: Fences::Untried,
            modesets: 0,
            wanted: OutputState::Off,
        }
    }

    /// Commits that set a mode. After a takeover with the same mode there is none.
    #[must_use]
    pub const fn modesets(&self) -> u32 {
        self.modesets
    }

    /// Whether the refresh rate varies, from the next frame on.
    #[must_use]
    pub const fn vrr(&self) -> bool {
        self.vrr
    }

    /// From the next commit on. Without a frame that is due, [`Self::recolor`] is that commit.
    pub fn set_gamma(&mut self, gamma: Gamma) {
        if self.gamma != gamma {
            self.gamma = gamma;
            self.gamma_due = true;
        }
    }

    /// Whether the ramp waits for a commit.
    #[must_use]
    pub const fn gamma_due(&self) -> bool {
        self.gamma_due
    }

    /// Whether the card refused the ramp since the last call. The colours go out as they are then.
    pub const fn take_gamma_refusal(&mut self) -> bool {
        std::mem::replace(&mut self.gamma_refused, false)
    }

    /// A link that went bad is trained anew by the mode that the next frame sets.
    pub const fn set_mode_again(&mut self) {
        self.mode_due = true;
    }

    /// Whether the next frame may set a mode. What refuses it may then be the mode, and not a layer.
    #[must_use]
    pub fn sets_mode(&self, card: &Card) -> bool {
        let lit = card.state(self.crtc).and_then(OutputState::lit);
        self.mode_due
            || lit.is_none_or(|lit| lit.mode != self.mode || lit.connector != self.connector)
            || self.changes_signal(card)
    }

    /// Whether the next frame changes what the cable carries: from SDR to HDR, or back.
    #[must_use]
    pub fn changes_signal(&self, card: &Card) -> bool {
        let carried = card.carries(self.connector);
        carried.is_none_or(|carried| carried.becomes(&self.signal))
    }

    /// [`Self::signal`] from the next frame on, with as many bits as it needs.
    pub fn set_signal(&mut self, card: &Card, signal: Signal) {
        let bits = card.bits_for_hdr10(self.connector);
        let max_bpc = bits.filter(|_| signal.hdr.is_some() && !self.bits_refused);
        self.signal = Signal { max_bpc, ..signal };
    }

    /// Shows a frame: the picture that fills the screen, one for each of the first overlay layers, and
    /// the pointer. All other layers are off.
    ///
    /// # Errors
    ///
    /// The screen shows what it did. After [`Refusal::Busy`] the same can be asked again at the next
    /// refresh.
    pub fn show(
        &mut self,
        card: &mut Card,
        primary: &Picture<'_>,
        overlays: &[Picture<'_>],
        pointer: Option<&Pointer>,
    ) -> Result<CommitId, Refusal> {
        self.want(primary, overlays, pointer)?;
        let mut pictures = Vec::with_capacity(1 + overlays.len());
        pictures.push((self.planes.primary, primary));
        pictures.extend(self.planes.overlays.iter().copied().zip(overlays));
        if !self.sets_mode(card) {
            return self.commit(card, &pictures, Way::Flip);
        }
        if self.changes_signal(card) {
            // Asked with this very frame, so a screen that cannot do it never blinks.
            self.test_signal(card)?;
            if !self.direct {
                self.turn_off(card)?;
            } else if !self.mode_due && self.would_flip(card) {
                return self.commit(card, &pictures, Way::Flip);
            }
            return self.set_mode(card, &pictures);
        }
        // Another Poise may have left this very mode. Then nothing goes black.
        if !self.mode_due && card.state(self.crtc).is_none() && card.is_lit(self.crtc) {
            match self.commit(card, &pictures, Way::Flip) {
                Err(Refusal::Kernel(_) | Refusal::NeedsModeset) => {}
                answer => return answer,
            }
        }
        self.set_mode(card, &pictures)
    }

    fn set_mode(
        &mut self,
        card: &mut Card,
        pictures: &[(plane::Handle, &Picture<'_>)],
    ) -> Result<CommitId, Refusal> {
        let id = self.commit(card, pictures, Way::Modeset)?;
        self.modesets += 1;
        self.mode_due = false;
        Ok(id)
    }

    /// Whether the card takes what is wanted. Docks can refuse the bits that HDR asks for, and HDR goes
    /// without them then.
    fn test_signal(&mut self, card: &mut Card) -> Result<(), Refusal> {
        let answer = card.test(&[(self.crtc, &self.wanted)], &[], Way::Modeset);
        let Err(refusal) = answer else { return Ok(()) };
        let OutputState::On(lit) = &mut self.wanted else {
            return answer;
        };
        if !wants_less(refusal) || lit.signal.max_bpc.take().is_none() {
            return answer;
        }
        card.test(&[(self.crtc, &self.wanted)], &[], Way::Modeset)
            .map_err(|_| refusal)?;
        self.signal.max_bpc = None;
        self.bits_refused = true;
        Ok(())
    }

    /// Whether the card takes what is wanted without a black moment.
    fn would_flip(&self, card: &mut Card) -> bool {
        let wanted = [(self.crtc, &self.wanted)];
        card.is_lit(self.crtc) && card.test(&wanted, &[], Way::Flip).is_ok()
    }

    /// Turns the screen off for a console or another desktop, which draws for SDR.
    ///
    /// # Errors
    ///
    /// The screen shows what it did.
    pub fn hand_over(&self, card: &mut Card) -> Result<(), Refusal> {
        card.hand_over(self.crtc, self.connector)
    }

    /// Shows a new picture at once, in the middle of a refresh. Nothing else may change, and no other
    /// layer may be on.
    ///
    /// # Errors
    ///
    /// The screen shows what it did.
    pub fn tear(&mut self, card: &mut Card, primary: &Picture<'_>) -> Result<CommitId, Refusal> {
        let lit = card.state(self.crtc).and_then(OutputState::lit);
        let others = lit.is_some_and(|lit| {
            let mut layers = lit.layers.iter();
            layers.any(|layer| layer.plane != self.planes.primary)
        });
        if others || self.gamma_due || self.sets_mode(card) {
            return Err(Refusal::CannotTear);
        }
        self.want(primary, &[], None)?;
        self.commit(card, &[(self.planes.primary, primary)], Way::Tear)
    }

    /// Moves or changes the pointer, and leaves all else.
    ///
    /// # Errors
    ///
    /// The screen shows what it did.
    pub fn point(
        &mut self,
        card: &mut Card,
        pointer: Option<&Pointer>,
    ) -> Result<CommitId, Refusal> {
        let plane = self.planes.cursor.ok_or(Refusal::NoSuch("cursor plane"))?;
        let lit = self.want_the_same(card)?;
        lit.layers.retain(|layer| layer.plane != plane);
        lit.layers.extend(pointer.map(|p| p.on(plane)));
        self.commit(card, &[], Way::Flip)
    }

    /// Brings the ramp of [`Self::set_gamma`], and leaves all else.
    ///
    /// # Errors
    ///
    /// The screen shows what it did, and the ramp is still due.
    pub fn recolor(&mut self, card: &mut Card) -> Result<CommitId, Refusal> {
        self.want_the_same(card)?;
        self.commit(card, &[], Way::Flip)
    }

    /// Turns the screen off, all of its layers too. The call waits for a flip on its way.
    ///
    /// # Errors
    ///
    /// The screen is still lit.
    pub fn turn_off(&mut self, card: &mut Card) -> Result<(), Refusal> {
        if card.state(self.crtc) == Some(&OutputState::Off) {
            return Ok(());
        }
        let dark = [(self.crtc, &OutputState::Off)];
        card.commit(&dark, &[], Way::Modeset).map(|_| ())
    }

    /// Whether the card can show `picture`, which fills `mode` once it is turned. Nothing changes.
    ///
    /// The picture has to be as the real ones: a card may take the mode with a plain buffer, and with
    /// a better one not. So this is no promise for a buffer with another layout.
    ///
    /// # Errors
    ///
    /// Why not.
    pub fn test(
        &self,
        card: &mut Card,
        mode: Mode,
        transform: OutputTransform,
        picture: Framebuffer,
        size: (u32, u32),
    ) -> Result<(), Refusal> {
        let layer = Layer {
            plane: self.planes.primary,
            picture,
            crop: Crop::whole(size),
            place: fill(&mode),
            transform,
            alpha: u16::MAX,
            coding: YuvCoding::default(),
        };
        let state = OutputState::On(Lit {
            mode,
            connector: self.connector,
            vrr: false,
            gamma: self.gamma.clone(),
            signal: self.signal,
            layers: vec![layer],
        });
        card.test(&[(self.crtc, &state)], &[], Way::Modeset)
    }

    /// Has the refresh rate vary, or not, from the next frame on. Some drivers need a mode set for
    /// that, which is a black moment: `may_set_mode` says whether it is worth one.
    ///
    /// # Errors
    ///
    /// It stays as it is.
    pub fn set_vrr(
        &mut self,
        card: &mut Card,
        on: bool,
        may_set_mode: bool,
    ) -> Result<(), Refusal> {
        if self.vrr == on {
            return Ok(());
        }
        let now = card.state(self.crtc).and_then(OutputState::lit).cloned();
        if let Some(mut lit) = now.filter(|_| !self.sets_mode(card)) {
            lit.vrr = on;
            let state = OutputState::On(lit);
            let mut test = |way| match card.test(&[(self.crtc, &state)], &[], way) {
                Err(Refusal::Busy) => Ok(()),
                answer => answer,
            };
            if let Err(refusal) = test(Way::Flip) {
                if !may_set_mode {
                    return Err(refusal);
                }
                test(Way::Modeset)?;
                self.mode_due = true;
            }
        }
        self.vrr = on;
        Ok(())
    }

    fn want(
        &mut self,
        primary: &Picture<'_>,
        overlays: &[Picture<'_>],
        pointer: Option<&Pointer>,
    ) -> Result<(), Refusal> {
        if overlays.len() > self.planes.overlays.len() {
            return Err(Refusal::NoSuch("overlay plane"));
        }
        let pointer = match (pointer, self.planes.cursor) {
            (Some(pointer), Some(plane)) => Some(pointer.on(plane)),
            (Some(_), None) => return Err(Refusal::NoSuch("cursor plane")),
            (None, _) => None,
        };
        let mut layers = match std::mem::take(&mut self.wanted) {
            OutputState::On(lit) => lit.layers,
            OutputState::Off => Vec::new(),
        };
        layers.clear();
        layers.push(primary.on(self.planes.primary));
        let above = self.planes.overlays.iter().zip(overlays);
        layers.extend(above.map(|(plane, picture)| picture.on(*plane)));
        layers.extend(pointer);
        self.wanted = OutputState::On(Lit {
            mode: self.mode,
            connector: self.connector,
            vrr: self.vrr,
            gamma: self.gamma.clone(),
            signal: self.signal,
            layers,
        });
        Ok(())
    }

    /// What the screen shows, with the newest ramp.
    fn want_the_same(&mut self, card: &Card) -> Result<&mut Lit, Refusal> {
        if self.sets_mode(card) {
            return Err(Refusal::NeedsModeset);
        }
        if let Some(now) = card.state(self.crtc) {
            self.wanted.clone_from(now);
        }
        let OutputState::On(lit) = &mut self.wanted else {
            return Err(Refusal::NeedsModeset);
        };
        lit.gamma.clone_from(&self.gamma);
        Ok(lit)
    }

    /// A new ramp that the card refuses costs no frame: the same goes without it.
    fn commit(
        &mut self,
        card: &mut Card,
        pictures: &[(plane::Handle, &Picture<'_>)],
        way: Way,
    ) -> Result<CommitId, Refusal> {
        let answer = self.ask(card, pictures, way);
        let may_be_the_ramp = self.gamma_due && self.gamma != Gamma::Off;
        let id = match answer {
            Err(refusal) if may_be_the_ramp && wants_less(refusal) => {
                if let OutputState::On(lit) = &mut self.wanted {
                    lit.gamma = Gamma::Off;
                }
                let plain = self.ask(card, pictures, way);
                // Refused as well: it is about something else, and the ramp may still be good.
                let id = plain.map_err(|_| refusal)?;
                self.gamma = Gamma::Off;
                self.gamma_refused = true;
                id
            }
            answer => answer?,
        };
        self.gamma_due = false;
        Ok(id)
    }

    /// With the fences where the driver takes them. Whether it does is known from the first commit
    /// with one: NVIDIA's has refused them.
    fn ask(
        &mut self,
        card: &mut Card,
        pictures: &[(plane::Handle, &Picture<'_>)],
        way: Way,
    ) -> Result<CommitId, Refusal> {
        let has_fence = pictures.iter().any(|(_, p)| p.ready.is_some());
        let wanted = [(self.crtc, &self.wanted)];
        if self.fences != Fences::Refused {
            let answer = card.commit(&wanted, &updates(pictures, true), way);
            if answer.is_ok() && has_fence {
                self.fences = Fences::Taken;
            }
            let the_fence = has_fence
                && self.fences == Fences::Untried
                && matches!(
                    answer,
                    Err(Refusal::Kernel(_) | Refusal::Lacks("IN_FENCE_FD"))
                );
            if !the_fence {
                return answer;
            }
        }
        for fence in pictures.iter().filter_map(|(_, p)| p.ready) {
            // Shown too early at worst, and a dead GPU is not for this to tell.
            let _ = fence.wait_for(FENCE_LIMIT);
        }
        let id = card.commit(&wanted, &updates(pictures, false), way)?;
        if self.fences == Fences::Untried {
            warn!("the graphics driver does not wait for a frame to be drawn, so Poise does");
            self.fences = Fences::Refused;
        }
        Ok(id)
    }
}

fn updates<'a>(pictures: &[(plane::Handle, &Picture<'a>)], fences: bool) -> Vec<Update<'a>> {
    let update = |(plane, picture): &(plane::Handle, &Picture<'a>)| Update {
        plane: *plane,
        ready: picture.ready.filter(|_| fences).map(AsFd::as_fd),
        damage: picture.damage,
    };
    pictures.iter().map(update).collect()
}

/// All of a screen in `mode`.
#[must_use]
pub fn fill(mode: &Mode) -> Place {
    let (width, height) = mode.size();
    Place {
        x: 0,
        y: 0,
        width: width.into(),
        height: height.into(),
    }
}

/// Whether the card refused what was asked, and may take something simpler: no bandwidth, clock or
/// link for it. Not when it is busy, away, or out of memory.
#[must_use]
pub const fn wants_less(refusal: Refusal) -> bool {
    const INVALID: i32 = 22;
    const NO_SPACE: i32 = 28;
    const OUT_OF_RANGE: i32 = 34;
    match refusal {
        Refusal::Kernel(errno) => matches!(errno, INVALID | NO_SPACE | OUT_OF_RANGE),
        Refusal::Lacks(_) => true,
        _ => false,
    }
}

#[cfg(test)]
mod tests;
