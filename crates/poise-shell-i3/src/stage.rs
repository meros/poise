//! The stage: how the workspaces are shown. It is the only place in the shell that writes
//! `Space.view`.
//!
//! The WM's desktop says where every space is by itself: at rest, or where `workspace_transform`
//! put it. The stage starts from that and shows the spaces in another arrangement: side by side
//! while a swipe moves them ([`crate::swipe`]), or as the overview ([`crate::overview`]). What it
//! gives the look is a copy of the desktop. `content`, `plan` and the desktop that the engine
//! reads stay the WM's, so no app is told anything.
//!
//! One place decides how a space is shown at any time. While the overview is up that is the
//! stage: it keeps the places the spaces had when it opened, and a `workspace_transform` that
//! comes meanwhile is kept by the WM and shows when the overview has closed. Only another
//! workspace on an output, or another output, makes it start from the WM's places again.

use std::collections::BTreeMap;

use poise_desktop::{Desktop, Space, SpaceId, View};
use poise_math::Rect;
use poise_shell::World;
use poise_types::OutputId;
use poise_wm::{WmState, WorkspaceId};

use crate::overview::{self, OverviewKey, OverviewMode, Released};
use crate::swipe::{SwipeKey, WorkspaceSwipe};

/// What the stage shows besides the WM's desktop. When it changes, the look draws again.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct StageKey {
    /// How many arrangements began: one that begins right after another ended draws anew.
    begun: u64,
    swipe: Option<SwipeKey>,
    overview: Option<OverviewKey>,
}

/// Where the spaces were when the overview opened.
#[derive(Debug)]
struct Start {
    /// The outputs and what each showed then.
    shown: Vec<(OutputId, Rect, WorkspaceId)>,
    places: BTreeMap<SpaceId, Place>,
}

/// How a space is shown.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct Place {
    pub view: View,
    pub clip: Rect,
    pub enter_from: Option<View>,
}

impl Place {
    const fn of(space: &Space) -> Self {
        Self {
            view: space.view,
            clip: space.clip,
            enter_from: space.enter_from,
        }
    }

    const fn put(self, space: &mut Space) {
        space.view = self.view;
        space.clip = self.clip;
        space.enter_from = self.enter_from;
    }
}

/// How the workspaces are shown, and the desktop that the look draws.
#[derive(Debug, Default)]
pub struct Stage {
    overview: Option<OverviewMode>,
    /// A swipe between workspaces, held or settling.
    swipe: Option<WorkspaceSwipe>,
    begun: u64,
    start: Option<Start>,
    /// The WM's build and the arrangement that were drawn last.
    drawn: Option<(u64, Option<StageKey>)>,
    /// Changes whenever what the look is given changes.
    look_builds: u64,
    desktop: Desktop,
}

impl Stage {
    /// The WM's desktop is shown as it is.
    #[must_use]
    pub const fn at_rest(&self) -> bool {
        self.overview.is_none() && self.swipe.is_none()
    }

    /// `overview` or `normal`, for IPC and the agents.
    #[must_use]
    pub const fn mode_name(&self) -> &'static str {
        if self.overview.is_some() {
            "overview"
        } else {
            "normal"
        }
    }

    #[must_use]
    pub const fn overview(&self) -> Option<&OverviewMode> {
        self.overview.as_ref()
    }

    pub const fn overview_mut(&mut self) -> Option<&mut OverviewMode> {
        self.overview.as_mut()
    }

    /// Open the overview by a key, settling open, or close it.
    pub fn toggle_overview(&mut self) {
        if self.overview.is_some() {
            self.close_overview();
        } else {
            self.open_overview(OverviewMode::default());
        }
    }

    fn open_overview(&mut self, overview: OverviewMode) {
        self.begun += 1;
        self.start = None;
        self.overview = Some(overview);
    }

    pub fn close_overview(&mut self) {
        self.overview = None;
        self.start = None;
    }

    /// Fingers take the overview: from closed, or where it is.
    pub fn hold_overview(&mut self, time_ms: u32) {
        match &mut self.overview {
            Some(overview) => overview.hold(time_ms),
            None => self.open_overview(OverviewMode::held(time_ms)),
        }
    }

    /// The fingers let go of the overview: it settles open, or closes.
    pub fn release_overview(&mut self, cancelled: bool, time_ms: u32) -> Option<Released> {
        let released = self.overview.as_mut()?.release(cancelled, time_ms);
        if released == Released::Closed {
            self.close_overview();
        }
        Some(released)
    }

    #[must_use]
    pub const fn swipe(&self) -> Option<&WorkspaceSwipe> {
        self.swipe.as_ref()
    }

    pub const fn swipe_mut(&mut self) -> Option<&mut WorkspaceSwipe> {
        self.swipe.as_mut()
    }

    pub fn begin_swipe(&mut self, swipe: WorkspaceSwipe) {
        self.begun += 1;
        self.swipe = Some(swipe);
    }

    /// A swipe whose release has been drawn ends once the look has its spaces at rest, which
    /// `settled` says: from then on the WM's desktop shows the same.
    pub fn end_settled_swipe(&mut self, desktop: &Desktop, settled: impl Fn(SpaceId) -> bool) {
        if self
            .swipe
            .as_ref()
            .is_some_and(|s| s.settle_drawn() && s.spaces(desktop).all(settled))
        {
            self.swipe = None;
        }
    }

    fn key(&self) -> Option<StageKey> {
        (!self.at_rest()).then(|| StageKey {
            begun: self.begun,
            swipe: self.swipe.as_ref().map(WorkspaceSwipe::key),
            overview: self.overview.as_ref().map(OverviewMode::key),
        })
    }

    /// The build of what the look was given last, and the WM's build that it was, if it was the
    /// WM's desktop as it is.
    #[must_use]
    pub fn last_drawn(&self) -> (u64, Option<u64>) {
        let plain = self
            .drawn
            .and_then(|(wm, stage)| stage.is_none().then_some(wm));
        (self.look_builds, plain)
    }

    /// What the look should draw for the WM's `desktop` (build `builds`), and its build number.
    pub fn show<'a>(
        &'a mut self,
        desktop: &'a Desktop,
        builds: u64,
        wm: &WmState,
        world: &World,
    ) -> (&'a Desktop, u64) {
        let fresh = self.drawn != Some((builds, self.key()));
        if fresh {
            self.look_builds = self.look_builds.wrapping_add(1);
        }
        if self.at_rest() {
            self.drawn = Some((builds, None));
            return (desktop, self.look_builds);
        }
        if fresh {
            self.desktop.clone_from(desktop);
            self.arrange(wm, world);
            // The overview may have dropped a hover while it was laid out.
            self.drawn = Some((builds, self.key()));
        }
        (&self.desktop, self.look_builds)
    }

    /// Put the spaces of the copy where this moment shows them.
    fn arrange(&mut self, wm: &WmState, world: &World) {
        if self.overview.is_some() {
            self.keep_start(wm);
        }
        if let Some(swipe) = &mut self.swipe {
            for (id, place) in swipe.arrange(&self.desktop) {
                if let Some(space) = self.desktop.spaces.iter_mut().find(|s| s.id == id) {
                    place.put(space);
                }
            }
        }
        if let Some(overview) = &mut self.overview {
            overview::apply(&mut self.desktop, overview, |o| {
                world.output(o).map(|info| info.rect)
            });
        }
    }

    /// Show the spaces where they were when the overview opened.
    fn keep_start(&mut self, wm: &WmState) {
        let shown = || {
            wm.outputs
                .values()
                .map(|o| (o.id, o.rect, o.active_workspace))
        };
        if let Some(start) = &self.start
            && start.shown.iter().copied().eq(shown())
        {
            for space in &mut self.desktop.spaces {
                if let Some(&place) = start.places.get(&space.id) {
                    place.put(space);
                }
            }
            return;
        }
        let places = self.desktop.spaces.iter();
        self.start = Some(Start {
            shown: shown().collect(),
            places: places.map(|s| (s.id, Place::of(s))).collect(),
        });
    }
}
