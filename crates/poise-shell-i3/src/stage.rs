//! The stage: how the workspaces are shown. It is the only place in the shell that writes
//! `Space.view`.
//!
//! The WM's desktop says where every space is by itself: at rest, or where `workspace_transform`
//! put it. The stage starts from that and shows the spaces in another arrangement: side by side
//! while a swipe moves them ([`crate::swipe`]), or as the overview ([`crate::overview`]). What it
//! gives the look is a copy of the desktop. `content`, `plan` and the desktop that the engine
//! reads stay the WM's, so no app is told anything.
//!
//! The rest of the shell does not know what is shown instead. It asks [`Stage::on_desktop`], and
//! when the answer is no it hands over the keys, presses, swipes and what the pointer carries. What
//! a user's command means at any time is [`Stage::aim`].
//!
//! One place decides how a space is shown at any time. While the overview is up that is the
//! stage: it keeps the places the spaces had when it opened, and a `workspace_transform` that
//! comes meanwhile is kept by the WM and shows when the overview has closed. Only another
//! workspace on an output, or another output, makes it start from the WM's places again.

use std::collections::BTreeMap;

use poise_config::{Follow, InputAction, Keymap};
use poise_desktop::{Desktop, Item, Motion, Shown, Space, SpaceId, View};
use poise_math::{Point, Rect};
use poise_scene::SceneGraph;
use poise_shell::World;
use poise_types::{OutputId, WindowId};
use poise_wm::tiled_drag::CARRY_SCALE;
use poise_wm::{Over, TiledDrag, WmCommand, WmEvent, WmState, WorkspaceId};

use crate::mode::{InputEvent, ModeOutcome, on_panel};
use crate::overview::{Answer, OverviewKey, OverviewMode, Released, Target};
use crate::swipe::{SwipeKey, WorkspaceSwipe};

/// The space of a window that the pointer carries over other places than the WM's: no workspace has
/// it.
const HAND: SpaceId = SpaceId(u64::MAX);
const BTN_LEFT: u32 = 0x110;

/// What the workspaces are shown as, for what the pointer holds.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub enum Arrangement {
    /// Where the WM has them, or on their way there.
    #[default]
    Desktop,
    /// Fingers hold them side by side.
    Swipe,
    /// As pictures.
    Pictures,
}

/// Whose a press is while [`Stage::on_desktop`] says no.
#[derive(Debug, Clone, PartialEq)]
pub enum Pressed {
    /// The panel's below it.
    Panel,
    /// On this window: it is clicked when the button comes up, or carried.
    Window(WindowId),
    /// The stage's. The user goes where these take them.
    Taken(Vec<WmCommand>),
}

/// What the stage shows besides the WM's desktop. When it changes, the look draws again.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct StageKey {
    /// How many arrangements began: one that begins right after another ended draws anew.
    begun: u64,
    swipe: Option<SwipeKey>,
    overview: Option<OverviewKey>,
    leaving: Option<OverviewKey>,
    /// Where what the pointer carries is.
    hand: Option<(u32, u32)>,
}

/// Where the spaces were when the overview opened.
#[derive(Debug)]
struct Start {
    /// The outputs and what each showed then.
    shown: Vec<(OutputId, Rect, WorkspaceId)>,
    /// And how far the strip in it was scrolled.
    places: BTreeMap<SpaceId, (Place, f32)>,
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

    pub(crate) const fn put(self, space: &mut Space) {
        space.view = self.view;
        space.clip = self.clip;
        space.enter_from = self.enter_from;
    }
}

/// How the workspaces are shown, and the desktop that the look draws.
#[derive(Debug, Default)]
pub struct Stage {
    overview: Option<OverviewMode>,
    /// The overview that closed last, until everything is back in its place, and whether that has
    /// been drawn. It is no mode any more: input means what it means without it.
    leaving: Option<(OverviewMode, bool)>,
    /// Whether the overview was open when the programs were last told.
    told_open: bool,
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
        self.overview.is_none() && self.leaving.is_none() && self.swipe.is_none()
    }

    /// Whether keys and the pointer mean what they do on the desktop. Else they are the stage's.
    #[must_use]
    pub const fn on_desktop(&self) -> bool {
        self.overview.is_none()
    }

    #[must_use]
    pub fn arrangement(&self) -> Arrangement {
        if self.overview.is_some() {
            Arrangement::Pictures
        } else if self.held_swipe().is_some() {
            Arrangement::Swipe
        } else {
            Arrangement::Desktop
        }
    }

    fn held_swipe(&self) -> Option<&WorkspaceSwipe> {
        self.swipe.as_ref().filter(|s| s.is_held())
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

    /// Where the shapes that say what a drop does are on the screen, as last arranged.
    #[must_use]
    pub fn previews(&self) -> Vec<(String, [f32; 4])> {
        if self.at_rest() {
            return Vec::new();
        }
        let on_screen = |p: &poise_desktop::Preview| {
            let space = self.desktop.space(p.space?)?;
            let r = space.camera().rect_to_screen(p.rect);
            Some((format!("{:?}", p.kind), [r.x, r.y, r.w, r.h]))
        };
        self.desktop.previews.iter().filter_map(on_screen).collect()
    }

    /// The overview, for IPC to show.
    #[must_use]
    pub const fn overview(&self) -> Option<&OverviewMode> {
        self.overview.as_ref()
    }

    /// The workspace swipe in progress, for diagnostics: how far the shown workspace is moved,
    /// and whether the fingers still hold it.
    #[must_use]
    pub fn swipe_state(&self) -> Option<(f32, bool)> {
        self.swipe.as_ref().map(|s| (s.shift, s.is_held()))
    }

    /// Do what a binding asks of how the workspaces are shown. `false` when it asks something else.
    pub fn run(&mut self, action: &InputAction) -> bool {
        let is_mine = matches!(action, InputAction::ToggleOverview);
        if is_mine {
            self.set_overview(self.overview.is_none());
        }
        is_mine
    }

    /// The WM carried out a command that asks for the overview.
    pub fn asked(&mut self, event: &WmEvent) {
        if let WmEvent::OverviewRequested(open) = event {
            self.set_overview(open.unwrap_or(self.overview.is_none()));
        }
    }

    /// Settling open, or closing, when it is not so already.
    fn set_overview(&mut self, open: bool) {
        if !open {
            self.close();
        } else if self.overview.is_none() {
            self.open_overview(OverviewMode::default());
        }
    }

    fn open_overview(&mut self, overview: OverviewMode) {
        self.begun += 1;
        if self.leaving.take().is_none() {
            self.start = None;
        }
        self.overview = Some(overview);
    }

    /// Back to the desktop.
    pub fn close(&mut self) {
        if let Some(mut overview) = self.overview.take() {
            overview.close();
            self.leaving = Some((overview, false));
        }
    }

    /// Close, and what goes to `target`.
    fn leave_for(&mut self, target: Option<Target>, wm: &WmState) -> Vec<WmCommand> {
        self.close();
        target.map_or_else(Vec::new, |t| crate::overview::go_to(t, wm))
    }

    /// A key, or a motion of the pointer, while this is not the desktop.
    pub fn handle_event(
        &mut self,
        event: &InputEvent,
        scene: &SceneGraph,
        keymap: &Keymap,
        wm: &WmState,
    ) -> ModeOutcome {
        let Some(overview) = &mut self.overview else {
            return ModeOutcome::Consumed;
        };
        let answer = match event {
            InputEvent::PointerMotion { pos } | InputEvent::PointerButton { pos, .. }
                if on_panel(scene, *pos) =>
            {
                return ModeOutcome::ForwardToClient {
                    hit: poise_input::hit_test(scene, *pos),
                };
            }
            InputEvent::PointerMotion { pos } => {
                overview.hover(scene, *pos);
                Answer::Taken
            }
            InputEvent::Key {
                modifiers,
                key,
                pressed: true,
            } => overview.key_pressed(*modifiers, key, keymap, wm),
            InputEvent::Key { .. } | InputEvent::PointerButton { .. } => Answer::Taken,
        };
        match answer {
            Answer::Taken => ModeOutcome::Consumed,
            Answer::Bound(action) => ModeOutcome::Action(action),
            Answer::Leave(target) => match self.leave_for(target, wm) {
                commands if commands.is_empty() => ModeOutcome::Consumed,
                commands => ModeOutcome::Action(InputAction::WmSequence {
                    commands,
                    raw_command: String::new(),
                }),
            },
        }
    }

    /// A button went down while this is not the desktop. The left one on a window waits for what
    /// the pointer does. Anywhere else it closes this, and goes to the workspace there.
    pub fn press(&mut self, scene: &SceneGraph, at: Point, button: u32, wm: &WmState) -> Pressed {
        if on_panel(scene, at) {
            return Pressed::Panel;
        }
        if button != BTN_LEFT {
            return Pressed::Taken(Vec::new());
        }
        match self.overview.as_ref().and_then(|o| o.at(scene, at)) {
            Some(Target::Window(window)) => Pressed::Window(window),
            target => Pressed::Taken(self.leave_for(target, wm)),
        }
    }

    /// The button came up where it went down, on `window`: what goes there.
    pub fn click(&mut self, window: WindowId, wm: &WmState) -> Vec<WmCommand> {
        self.leave_for(Some(Target::Window(window)), wm)
    }

    /// What is below the point `at` of the screen for something that the pointer carries, when the
    /// workspaces are not where the WM has them. `None`: what the WM has there.
    #[must_use]
    pub fn over(&self, at: Point, wm: &WmState) -> Option<Over> {
        match &self.overview {
            Some(overview) => Some(overview.arranged.over(at)),
            None => self.held_swipe().map(|swipe| swipe.over(at, wm)),
        }
    }

    /// Something lands on `ws`: a swipe ends there. The name of the workspace to switch to for it.
    pub fn land(&mut self, ws: WorkspaceId) -> Option<String> {
        self.swipe.as_mut().filter(|s| s.is_held())?.land(ws)
    }

    /// `window` was let go here, and stays what the user means.
    pub fn dropped(&mut self, window: WindowId, wm: &WmState) {
        if let Some(overview) = &mut self.overview {
            overview.mark_dropped(window, wm);
        }
    }

    /// What the user's `commands` mean as the workspaces are shown now, however the user gave them.
    /// One that goes to a workspace ends the overview.
    pub fn aim(&mut self, commands: Vec<WmCommand>, wm: &WmState) -> Vec<WmCommand> {
        let Some(overview) = &mut self.overview else {
            return commands;
        };
        let commands = overview.aim(commands, wm);
        let goes = |c: &WmCommand| {
            matches!(
                c,
                WmCommand::FocusWorkspace(_)
                    | WmCommand::FocusWorkspaceNumber(_)
                    | WmCommand::FocusWorkspaceNoBackAndForth { .. }
            )
        };
        if commands.iter().any(goes) {
            self.close();
        }
        commands
    }

    /// Whether [`Self::aim`] makes something else of `command` now. A key held down does that once.
    #[must_use]
    pub fn aims(&self, command: &WmCommand) -> bool {
        self.overview.is_some() && crate::overview::means_the_mark(command)
    }

    /// Whether the overview has opened or closed since the last time this was asked.
    pub fn opened_or_closed(&mut self) -> Option<bool> {
        let open = self.overview.is_some();
        (std::mem::replace(&mut self.told_open, open) != open).then_some(open)
    }

    /// Something still finds its place, and the look has to be asked when it is there.
    #[must_use]
    pub const fn is_settling(&self) -> bool {
        self.swipe.is_some() || self.leaving.is_some()
    }

    /// Whether `what` can follow a swipe now. `None`: that is not the stage's to say.
    #[must_use]
    pub const fn can_follow(&self, what: Follow) -> Option<bool> {
        match what {
            Follow::Overview => Some(true),
            Follow::Workspace => Some(self.on_desktop()),
            Follow::Strip => None,
        }
    }

    /// `what` follows the fingers from here on, which went (`dx`, `dy`) already. `false` when it
    /// can't.
    pub fn take_fingers(
        &mut self,
        what: Follow,
        (dx, dy): (f32, f32),
        t: u32,
        wm: &WmState,
    ) -> bool {
        match what {
            Follow::Overview => match &mut self.overview {
                Some(overview) => overview.hold(t),
                None => self.open_overview(OverviewMode::held(t)),
            },
            Follow::Workspace => {
                let Some(swipe) = WorkspaceSwipe::begin(wm, t) else {
                    return false;
                };
                self.begun += 1;
                self.swipe = Some(swipe);
            }
            Follow::Strip => return false,
        }
        self.follow((dx, dy), t);
        true
    }

    /// The fingers moved by (`dx`, `dy`), down and right are positive.
    pub fn follow(&mut self, (dx, dy): (f32, f32), t: u32) {
        match &mut self.overview {
            Some(overview) => overview.follow(dy, t),
            None => {
                if let Some(swipe) = &mut self.swipe {
                    swipe.follow(dx, t);
                }
            }
        }
    }

    /// The fingers let go: what they held settles. The name of the workspace to switch to.
    pub fn release(&mut self, cancelled: bool, t: u32) -> Option<String> {
        if let Some(overview) = self.overview.as_mut().filter(|o| o.is_held())
            && overview.release(cancelled, t) == Released::Closed
        {
            self.close();
        }
        self.swipe.as_mut()?.release(cancelled, t)
    }

    /// A swipe whose release has been drawn, and an overview that closed, end once the look has
    /// the spaces at rest, which `settled` says: from then on the WM's desktop shows the same.
    pub fn end_settled(&mut self, desktop: &Desktop, settled: impl Fn(SpaceId) -> bool) {
        if self
            .swipe
            .as_ref()
            .is_some_and(|s| s.settle_drawn() && s.spaces(desktop).all(&settled))
        {
            self.swipe = None;
        }
        if self.leaving.as_ref().is_some_and(|(_, drawn)| *drawn)
            && desktop.spaces.iter().all(|s| settled(s.id))
        {
            self.leaving = None;
            self.start = None;
        }
    }

    fn key(&self, wm: &WmState) -> Option<StageKey> {
        let hand = wm.tiled_drag().filter(|d| d.over().is_some());
        let hand = hand.map(TiledDrag::drawn_at);
        (!self.at_rest()).then(|| StageKey {
            begun: self.begun,
            swipe: self.swipe.as_ref().map(WorkspaceSwipe::key),
            overview: self.overview.as_ref().map(OverviewMode::key),
            leaving: self.leaving.as_ref().map(|(o, _)| o.key()),
            hand: hand.map(|at| (at.x.to_bits(), at.y.to_bits())),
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
        keymap: &Keymap,
    ) -> (&'a Desktop, u64) {
        if let Some(overview) = &mut self.overview {
            overview.read(wm, keymap);
        }
        let fresh = self.drawn != Some((builds, self.key(wm)));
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
            // What was marked may be gone.
            self.drawn = Some((builds, self.key(wm)));
        }
        (&self.desktop, self.look_builds)
    }

    /// Put the spaces of the copy where this moment shows them.
    fn arrange(&mut self, wm: &WmState, world: &World) {
        if self.overview.is_some() || self.leaving.is_some() {
            self.keep_start(wm);
        }
        if let Some(swipe) = &mut self.swipe {
            for (id, place) in swipe.arrange(&self.desktop, wm) {
                if let Some(space) = self.desktop.spaces.iter_mut().find(|s| s.id == id) {
                    place.put(space);
                }
            }
        }
        let overview = match (&mut self.overview, &mut self.leaving) {
            (Some(overview), _) => Some(overview),
            (None, Some((overview, drawn))) => {
                *drawn = true;
                Some(overview)
            }
            (None, None) => None,
        };
        if let Some(overview) = overview {
            overview.arranged = overview.arrange(&mut self.desktop, wm, world);
            overview.marked = overview.arranged.marked;
        }
        self.lift(wm);
    }

    /// Hang the window that the pointer carries under it, above everything, at the size it has
    /// where it is.
    fn lift(&mut self, wm: &WmState) {
        let Some(drag) = wm.tiled_drag().filter(|d| d.over().is_some()) else {
            return;
        };
        let floats = wm.floating_rect(drag.window()).is_some();
        let scale = match &self.overview {
            Some(overview) => overview.arranged.scale_under(drag),
            None => Some(if floats { 1.0 } else { CARRY_SCALE }),
        };
        let placement = self.desktop.items.iter_mut().find_map(|item| match item {
            Item::Window(p) if p.window == drag.window() => Some(p),
            _ => None,
        });
        let (Some(scale), Some(p)) = (scale, placement) else {
            return;
        };
        let (at, held) = (drag.drawn_at(), drag.held(p.outer));
        p.space = Some(HAND);
        p.shown = Shown::Normal;
        p.carried = Some(held);
        p.view = Some(View {
            offset: Point::new(at.x - held.x, at.y - held.y),
            scale: scale * p.zoom,
            opacity: 1.0,
            motion: Motion::Follow,
        });
        let everywhere = wm.outputs.values().map(|o| o.rect).reduce(Rect::union);
        let everywhere = everywhere.unwrap_or_default();
        self.desktop.spaces.push(Space {
            id: HAND,
            output: drag.output(),
            clip: everywhere,
            pivot: everywhere.center(),
            view: View::REST,
            enter_from: None,
            picture: None,
        });
    }

    /// Show the spaces where they were when the overview opened.
    fn keep_start(&mut self, wm: &WmState) {
        let scroll = |id: SpaceId| {
            let ws = WorkspaceId::from(id);
            let strip = wm.strip_scroll(ws).filter(|_| id == SpaceId::from(ws));
            strip.unwrap_or(0.0)
        };
        let shown = || {
            wm.outputs
                .values()
                .map(|o| (o.id, o.rect, o.active_workspace))
        };
        if let Some(start) = &self.start
            && start.shown.iter().copied().eq(shown())
        {
            for space in &mut self.desktop.spaces {
                if let Some(&(mut place, scrolled)) = start.places.get(&space.id) {
                    // A window picked further along the strip scrolls it there.
                    let by = scroll(space.id) - scrolled;
                    let camera = place.view.camera(space.pivot).scrolled(by);
                    place.view = camera.view(place.view.opacity, place.view.motion);
                    place.put(space);
                }
            }
            return;
        }
        let places = self.desktop.spaces.iter();
        self.start = Some(Start {
            shown: shown().collect(),
            places: places
                .map(|s| (s.id, (Place::of(s), scroll(s.id))))
                .collect(),
        });
    }
}
