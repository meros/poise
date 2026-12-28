//! How the look shows the settle rule (docs/internals/ENGINE_AND_SHELL.md, "The settle rule").
//!
//! The rule is the engine's: one layout change sends configures to every window it affects, and
//! applies on screen at once when every one of them has acked and committed its new size, or
//! after the engine's timeout (`poise_backend::transaction`). The engine gives the look the
//! windows that wait ([`poise_desktop::Surroundings::held`]). This module keeps how the wait
//! looks:
//!
//! - A held window keeps the rect (and the frozen frame) it was last drawn with, and so do the
//!   tiled windows of its space, so the old layout stays on screen whole. When the engine lets
//!   them go, they all take their new rects in one frame: springs where the look animates, a jump
//!   in the retro look.
//! - A new window is drawn (content, border, focus ring, shadow, blur) from its first buffer on,
//!   also while the engine holds the layout it maps into. While a shown tiled window of its space
//!   that is held or moving still covers its rect, it is drawn below every such window, so nothing
//!   of it is ever over a window that has not yet moved out of the way: they uncover it as they go.
//!   Then it takes its normal height. Springs settle, so that is bounded. A window that comes
//!   back without a buffer after a live switch waits for one up to [`SETTLE_TIMEOUT_MS`].

use std::collections::{BTreeMap, BTreeSet};

use poise_desktop::{Desktop, SpaceId};
use poise_shell::Edges;
use poise_types::WindowId;

/// How long a new window that has no buffer may wait for one before it is drawn anyway: sway's
/// transaction timeout, the same as the engine's.
pub const SETTLE_TIMEOUT_MS: u64 = 200;

#[derive(Debug, Clone, Copy)]
struct Opening {
    since_ms: u64,
    timeout_ms: u64,
    /// It has a buffer, or the timeout passed.
    committed: bool,
    space: Option<SpaceId>,
    tiled: bool,
}

/// Heights of new windows that are still below the others: under every tile and the ghosts of
/// closing ones, above the `bottom` layer. A newer one goes below an older one.
const Z_BELOW: (i32, i32) = (1, 6);

/// New windows waiting to be drawn, and the windows that keep their old rect meanwhile.
#[derive(Debug, Clone, Default)]
pub struct Settle {
    opening: BTreeMap<WindowId, Opening>,
    /// New tiled windows, and those that were behind a tab, that have not taken their normal height yet, with the one they have.
    below: BTreeMap<WindowId, i32>,
    /// Windows that keep their place, with the space they are in.
    held: BTreeMap<WindowId, Option<SpaceId>>,
    /// The engine's held windows, as of the last [`Self::begin`].
    members: BTreeSet<WindowId>,
    holding: BTreeSet<Option<SpaceId>>,
}

impl Settle {
    /// Start a frame: note the windows of `desktop` that `known` has never drawn, forget the
    /// ones that went, mark the ones `has_buffer` says have content or whose timeout passed, take
    /// the engine's `held` windows, and find the spaces whose layout waits. A `timeout_ms` of `0`
    /// draws new windows without waiting for a buffer.
    pub fn begin(
        &mut self,
        desktop: &Desktop,
        known: impl Fn(WindowId) -> bool,
        has_buffer: impl Fn(WindowId) -> bool,
        held: &BTreeSet<WindowId>,
        timeout_ms: u64,
        now_ms: u64,
    ) {
        if &self.members != held {
            self.members.clone_from(held);
        }
        self.holding.clear();
        let mut live = BTreeSet::new();
        for p in desktop.placements() {
            live.insert(p.window);
            let tiled = p.plan.states.tiled != Edges::NONE && !p.plan.states.fullscreen;
            let new = !known(p.window);
            if new && tiled {
                self.put_below(p.window);
            }
            if new && (timeout_ms > 0 || held.contains(&p.window)) {
                self.opening.entry(p.window).or_insert(Opening {
                    since_ms: now_ms,
                    timeout_ms,
                    committed: false,
                    space: p.space,
                    tiled,
                });
            }
            if let Some(o) = self.opening.get_mut(&p.window) {
                o.space = p.space;
                o.tiled = tiled;
            }
            if tiled && held.contains(&p.window) {
                self.holding.insert(p.space);
            }
        }
        self.opening.retain(|w, _| live.contains(w));
        self.below.retain(|w, _| live.contains(w));
        for (&w, o) in &mut self.opening {
            if !o.committed && (has_buffer(w) || now_ms.saturating_sub(o.since_ms) >= o.timeout_ms)
            {
                o.committed = true;
            }
            if !o.committed && o.tiled {
                self.holding.insert(o.space);
            }
        }
        let holding = &self.holding;
        self.held
            .retain(|w, space| live.contains(w) && (held.contains(w) || holding.contains(space)));
    }

    /// Draw `window` below the tiles that cover its place, until they are out of its way.
    pub fn put_below(&mut self, window: WindowId) {
        if !self.below.contains_key(&window) {
            let lowest = self.below.values().min().copied();
            let z = lowest.map_or(Z_BELOW.1, |z| (z - 1).max(Z_BELOW.0));
            self.below.insert(window, z);
        }
    }

    /// The whole of `space` waits this frame, also what floats or is fullscreen in it.
    pub fn hold_space(&mut self, space: SpaceId) {
        self.holding.insert(Some(space));
    }

    /// Whether `window` opened and is not drawn yet.
    #[must_use]
    pub fn is_opening(&self, window: WindowId) -> bool {
        self.opening.contains_key(&window)
    }

    /// Whether a new window still waits to be drawn: the loop must keep running frames until it
    /// has content or its timeout passes. (The engine keeps the loop awake while it holds a
    /// transaction, and the springs of the windows that move do.)
    #[must_use]
    pub fn is_settling(&self) -> bool {
        !self.opening.is_empty()
    }

    /// Whether the layout of `space` waits: what is laid out in it, and how far it is scrolled,
    /// stays as it was drawn.
    #[must_use]
    pub fn holds(&self, space: Option<SpaceId>) -> bool {
        self.holding.contains(&space)
    }

    /// Whether `window` stays where it was drawn, because the engine holds it, or holds a tiled
    /// window of its `space` and it is `tiled` too. `drawn`: it has such a place.
    pub fn hold(
        &mut self,
        window: WindowId,
        space: Option<SpaceId>,
        tiled: bool,
        drawn: bool,
    ) -> bool {
        let waits = self.members.contains(&window) || (tiled && self.holding.contains(&space));
        let held = waits && drawn && !self.opening.contains_key(&window);
        if held {
            self.held.entry(window).or_insert(space);
        } else {
            self.held.remove(&window);
        }
        held
    }

    /// `window` goes on whatever the engine waits for.
    pub fn let_go(&mut self, window: WindowId) {
        self.held.remove(&window);
    }

    /// Whether `window` keeps its old rect this frame.
    #[must_use]
    pub fn is_held(&self, window: WindowId) -> bool {
        self.held.contains_key(&window)
    }

    /// Whether the new `window` may be drawn this frame. Drawn once means drawn from then on.
    pub fn reveal(&mut self, window: WindowId) -> bool {
        if self.opening.get(&window).is_some_and(|o| !o.committed) {
            return false;
        }
        self.opening.remove(&window);
        true
    }

    /// Whether `window` is new and has not taken its normal height yet.
    #[must_use]
    pub fn is_below(&self, window: WindowId) -> bool {
        self.below.contains_key(&window)
    }

    /// Whether any window is still below its normal height.
    #[must_use]
    pub fn has_below(&self) -> bool {
        !self.below.is_empty()
    }

    /// The height `window` is drawn at while it is new and `covered`: whether a shown tiled window
    /// of its space, held or moving, still covers its rect. `None`: its normal height, from then
    /// on.
    pub fn height_below(&mut self, window: WindowId, covered: bool) -> Option<i32> {
        if covered || self.opening.contains_key(&window) {
            return self.below.get(&window).copied();
        }
        self.below.remove(&window);
        None
    }
}
