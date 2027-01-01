//! Drag and drop: which app the drag is over, what that one and the source are told, and how it ends.
//!
//! The host knows what moves: a pointer, or a finger. It is asked with [`DragEvent::Asked`] whether a
//! drag can begin, and then says where it is ([`Clients::drag_to`]) and when it ends.
//!
//! [`DragEvent::Asked`]: crate::DragEvent::Asked

use poise_types::SurfaceId;
use wayland_server::protocol::wl_surface::WlSurface;
use wayland_server::{DisplayHandle, Resource};

use super::choice::{Actions, Choice, End, Finish};
use super::object::{Device, Offer};
use super::wire;
use super::{OfferOf, Selections, SourceId};
use crate::dispatch::Host;
use crate::{ClientId, Clients, Serial};

/// One time that a drag came over an app. No number comes twice.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
pub(super) struct VisitId(u64);

/// What the app answered. It is kept as long as the app has an offer of it, also after the drop.
#[derive(Debug)]
pub(super) struct Visit {
    source: SourceId,
    choice: Choice,
    /// One for each device of the app.
    offers: Vec<wire::WlDataOffer>,
}

impl Visit {
    pub(super) const fn may_read(&self) -> bool {
        self.choice.may_read()
    }
}

#[derive(Debug)]
pub(super) struct Drag {
    /// Without one only the app itself knows what it drags, and no other hears of it.
    source: Option<SourceId>,
    app: ClientId,
    over: Option<Over>,
}

#[derive(Debug)]
struct Over {
    surface: SurfaceId,
    app: ClientId,
    /// Where its corner is.
    corner: (f64, f64),
    visit: Option<VisitId>,
}

/// Where a drag is.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct DragPlace {
    /// On the screens.
    pub at: (f64, f64),
    /// The surface there, and where its corner is.
    pub over: Option<(SurfaceId, (f64, f64))>,
}

impl Drag {
    pub(super) const fn new(source: Option<SourceId>, app: ClientId) -> Self {
        Self {
            source,
            app,
            over: None,
        }
    }

    pub(super) fn is_of(&self, source: SourceId) -> bool {
        self.source == Some(source)
    }

    pub(super) const fn source(&self) -> Option<SourceId> {
        self.source
    }
}

impl Selections {
    /// The devices that hear of a drag over `app`.
    fn targets<'a>(&'a self, app: &'a ClientId) -> impl Iterator<Item = &'a wire::WlDataDevice> {
        self.devices.iter().filter_map(move |device| match device {
            Device::Core(object) if object.client()?.id() == *app => Some(object),
            _ => None,
        })
    }

    fn core_source(&self, source: SourceId) -> Option<&wire::WlDataSource> {
        self.sources.get(&source)?.object.core()
    }

    /// The source hears `tell`, if it knows that event.
    fn tell_source(&self, source: SourceId, since: u32, tell: impl FnOnce(&wire::WlDataSource)) {
        if let Some(source) = self.core_source(source)
            && source.version() >= since
        {
            tell(source);
        }
    }

    /// The drag comes over `app`, which is offered what it has.
    fn enter<H: Host>(
        &mut self,
        display: &DisplayHandle,
        surface: &WlSurface,
        drag: &Drag,
        (app, (x, y)): (&ClientId, (f64, f64)),
    ) -> Option<VisitId> {
        let serial = Serial::next().raw();
        let Some(id) = drag.source else {
            if *app == drag.app {
                for device in self.targets(app) {
                    device.enter(serial, surface, x, y, None);
                }
            }
            return None;
        };
        let visit = VisitId(self.next());
        let source = self.sources.get(&id)?;
        let since = wire::wl_data_offer::REQ_SET_ACTIONS_SINCE;
        let chooses = self.targets(app).any(|device| device.version() >= since);
        let data = OfferOf {
            source: id,
            visit: Some(visit),
        };
        let mut offers = Vec::new();
        for target in self.targets(app) {
            let device = Device::Core(target.clone());
            let Some(Offer::Core(offer)) = device.offer::<H>(display, data, &source.types) else {
                continue;
            };
            if offer.version() >= wire::wl_data_offer::EVT_SOURCE_ACTIONS_SINCE {
                offer.source_actions(source.actions.into());
            }
            target.enter(serial, surface, x, y, Some(&offer));
            offers.push(offer);
        }
        if offers.is_empty() {
            return None;
        }
        let kept = Visit {
            source: id,
            choice: Choice::new(chooses),
            offers,
        };
        self.visits.insert(visit, kept);
        Some(visit)
    }

    /// Whether an app hears of `drag`.
    fn hears(drag: &Drag, app: &ClientId) -> bool {
        drag.source.is_some() || *app == drag.app
    }

    fn leave(&mut self, drag: &mut Drag) {
        let Some(over) = drag.over.take() else {
            return;
        };
        if Self::hears(drag, &over.app) {
            for device in self.targets(&over.app) {
                device.leave();
            }
        }
        if let Some(visit) = over.visit.and_then(|v| self.visits.get_mut(&v)) {
            visit.choice.leave();
        }
    }

    pub(super) fn accept(&mut self, offer: OfferOf, mime: Option<String>) {
        let Some(visit) = offer.visit.and_then(|v| self.visits.get_mut(&v)) else {
            return;
        };
        let source = self.sources.get(&offer.source);
        let mime = mime.filter(|mime| source.is_some_and(|s| s.has(mime)));
        if visit.choice.accept(mime.is_some()) {
            self.tell_source(offer.source, 1, |source| source.target(mime));
        }
    }

    pub(super) fn choose(&mut self, offer: OfferOf, wanted: Actions, best: Actions) {
        let Some(visit) = offer.visit.and_then(|v| self.visits.get_mut(&v)) else {
            return;
        };
        let source = self.sources.get(&offer.source);
        let can = source.map(|s| s.actions).unwrap_or_default();
        let Some(action) = visit.choice.choose(can, wanted, best) else {
            return;
        };
        let since = wire::wl_data_offer::EVT_ACTION_SINCE;
        for object in visit.offers.iter().filter(|o| o.version() >= since) {
            object.action(action.into());
        }
        let since = wire::wl_data_source::EVT_ACTION_SINCE;
        self.tell_source(offer.source, since, |s| s.action(action.into()));
    }

    pub(super) fn finish(&mut self, offer: OfferOf) -> Result<(), &'static str> {
        let Some(id) = offer.visit else {
            return Err("The offer is not of a drag.");
        };
        let Some(visit) = self.visits.get_mut(&id) else {
            return Ok(());
        };
        match visit.choice.finish() {
            Finish::Nothing => {}
            Finish::Twice => return Err("Cannot finish a data offer twice."),
            Finish::NoAction => return Err("Cannot finish a data offer with no valid action."),
            Finish::Done => self.say_finished(offer.source),
        }
        Ok(())
    }

    fn say_finished(&self, source: SourceId) {
        let since = wire::wl_data_source::EVT_DND_FINISHED_SINCE;
        self.tell_source(source, since, wire::WlDataSource::dnd_finished);
    }

    /// The app let go of an offer, or is gone.
    pub(super) fn offer_gone(&mut self, offer: OfferOf, object: &wire::WlDataOffer) {
        let Some(id) = offer.visit else {
            return;
        };
        let Some(visit) = self.visits.get_mut(&id) else {
            return;
        };
        visit.offers.retain(|o| o != object);
        if !visit.offers.is_empty() {
            return;
        }
        let end = visit.choice.let_go();
        let source = visit.source;
        self.visits.remove(&id);
        match end {
            Some(End::Finished) => self.say_finished(source),
            // To an old source that means that another app copied.
            Some(End::Cancelled) => {
                let since = wire::wl_data_source::EVT_DND_FINISHED_SINCE;
                self.tell_source(source, since, wire::WlDataSource::cancelled);
            }
            None => {}
        }
    }
}

impl<H: Host> Clients<H> {
    /// The drag that an app asked for begins. Say at once where it is: [`Self::drag_to`].
    pub fn begin_drag(&mut self) {
        let Some(drag) = self.selections.asked.take() else {
            return;
        };
        self.cancel_drag();
        if let Some(source) = drag.source {
            self.selections.carry_begins(source);
        }
        self.selections.drag = Some(drag);
    }

    /// No button is down for the drag that an app asked for. It hears that.
    pub fn refuse_drag(&mut self) {
        if let Some(source) = self.selections.asked.take().and_then(|drag| drag.source) {
            self.selections.carry_ends(source);
            (self.selections).tell_source(source, 1, wire::WlDataSource::cancelled);
        }
    }

    #[must_use]
    pub const fn drag_runs(&self) -> bool {
        self.selections.drag.is_some()
    }

    /// The running drag is at this place now.
    pub fn drag_to(&mut self, place: DragPlace, time_ms: u32) {
        let Some(mut drag) = self.selections.drag.take() else {
            return;
        };
        let DragPlace { at, over } = place;
        let within = |corner: (f64, f64)| (at.0 - corner.0, at.1 - corner.1);
        let now = over.and_then(|(surface, corner)| {
            let object = self.surfaces.object(surface)?;
            Some((surface, object.clone(), object.client()?.id(), corner))
        });
        let selections = &mut self.selections;
        let stays = match (&drag.over, &now) {
            (Some(over), Some((surface, ..))) => over.surface == *surface,
            (None, None) => true,
            _ => false,
        };
        if !stays {
            // A browser that only hears `leave` takes the tab to be where it heard of it last, at the
            // edge of its page, and a wait there means to it that the tab is to be next to the page.
            if let Some(over) = &drag.over
                && drag.source.is_some_and(|s| selections.carries(s))
            {
                let (x, y) = within(over.corner);
                for device in selections.targets(&over.app) {
                    device.motion(time_ms, x, y);
                }
            }
            selections.leave(&mut drag);
        }
        if let Some((surface, object, app, corner)) = now {
            let (x, y) = within(corner);
            if stays {
                if Selections::hears(&drag, &app) {
                    for device in selections.targets(&app) {
                        device.motion(time_ms, x, y);
                    }
                }
                if let Some(over) = &mut drag.over {
                    over.corner = corner;
                }
            } else {
                let visit = selections.enter::<H>(&self.display, &object, &drag, (&app, (x, y)));
                drag.over = Some(Over {
                    surface,
                    app,
                    corner,
                    visit,
                });
            }
        }
        self.selections.drag = Some(drag);
    }

    /// The running drag is let go where it is.
    pub fn drop_drag(&mut self) {
        let Some(mut drag) = self.selections.drag.take() else {
            return;
        };
        let selections = &mut self.selections;
        let over = drag.over.as_ref();
        let visit = over.and_then(|over| selections.visits.get_mut(&over.visit?));
        let valid = visit.is_some_and(|visit| visit.choice.drop());
        if valid && let Some(over) = over {
            for device in selections.targets(&over.app) {
                device.drop();
            }
        }
        if let Some(source) = drag.source {
            // Without a target too, for a drag with a window: that is how its app can tell a tab that
            // was let go over the desktop from one that was given up.
            if valid || selections.carries(source) {
                let since = wire::wl_data_source::EVT_DND_DROP_PERFORMED_SINCE;
                selections.tell_source(source, since, wire::WlDataSource::dnd_drop_performed);
            }
            if !valid {
                selections.tell_source(source, 1, wire::WlDataSource::cancelled);
            }
            selections.carry_ends(source);
        }
        selections.leave(&mut drag);
    }

    /// The running drag is given up. Its app hears that, and the app that it is over that it left.
    pub fn cancel_drag(&mut self) {
        let Some(mut drag) = self.selections.drag.take() else {
            return;
        };
        self.selections.leave(&mut drag);
        if let Some(source) = drag.source {
            self.selections.carry_ends(source);
            (self.selections).tell_source(source, 1, wire::WlDataSource::cancelled);
        }
    }
}
