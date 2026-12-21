//! The settle rule, first cut (docs/ENGINE_AND_SHELL.md, Loop: inline events, then settle, then
//! draw).
//!
//! A window that opens is not drawn (content, border, focus ring, shadow, blur) until its client
//! has committed a first buffer, or the timeout ([`SETTLE_TIMEOUT_MS`] in the compositor) has
//! passed for a client that never does. Until then the tiled windows of its space keep the rect they had, so the old layout stays
//! on screen whole, as in sway's transactions. When the new window commits, or the timeout passes,
//! the held windows take their new rects. The new window shows only once no shown tiled window of
//! its space that is still held or moving covers its rect, so its ring is never drawn over a
//! window that has not yet moved out of the way. Springs settle, so that wait is bounded.
//!
//! What step 7 adds: wait for every affected window to ack and commit its new size, not only for
//! the new one, with the same timeout, and apply the whole layout change at once. A held window
//! that commits during the hold leaves it here, because its content then has its new size.

use std::collections::{BTreeMap, BTreeSet};

use poise_desktop::{Desktop, SpaceId};
use poise_math::Rect;
use poise_shell::Edges;
use poise_types::WindowId;

/// How long a new window may make the layout wait for its first buffer: sway's transaction
/// timeout.
pub const SETTLE_TIMEOUT_MS: u64 = 200;

#[derive(Debug, Clone, Copy)]
struct Opening {
    since_ms: u64,
    timeout_ms: u64,
    /// It committed a buffer, or the timeout passed: the layout no longer waits for it.
    committed: bool,
    space: Option<SpaceId>,
    tiled: bool,
}

#[derive(Debug, Clone, Copy)]
struct Held {
    target: Rect,
    content: Rect,
    space: Option<SpaceId>,
    commits: u64,
    /// The client committed during the hold: it is drawn at its new rect from then on.
    released: bool,
}

/// New windows waiting to be drawn, and the windows that keep their old rect meanwhile.
#[derive(Debug, Clone, Default)]
pub struct Settle {
    opening: BTreeMap<WindowId, Opening>,
    held: BTreeMap<WindowId, Held>,
    holding: BTreeSet<Option<SpaceId>>,
}

impl Settle {
    /// Start a frame: note the windows of `desktop` that `known` has never drawn, forget the
    /// ones that went, mark the ones `has_buffer` says committed or whose timeout passed, and
    /// find the spaces whose layout waits. A `timeout_ms` of `0` turns the rule off.
    pub fn begin(
        &mut self,
        desktop: &Desktop,
        known: impl Fn(WindowId) -> bool,
        has_buffer: impl Fn(WindowId) -> bool,
        timeout_ms: u64,
        now_ms: u64,
    ) {
        let mut live = BTreeSet::new();
        for p in desktop.placements() {
            live.insert(p.window);
            let tiled = p.plan.states.tiled != Edges::NONE && !p.plan.states.fullscreen;
            if timeout_ms > 0 && !known(p.window) {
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
        }
        self.opening.retain(|w, _| live.contains(w));
        self.held.retain(|w, _| live.contains(w));
        self.holding.clear();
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
        self.held.retain(|_, h| holding.contains(&h.space));
    }

    /// Whether `window` opened and is not drawn yet.
    #[must_use]
    pub fn is_opening(&self, window: WindowId) -> bool {
        self.opening.contains_key(&window)
    }

    /// Whether a new window still waits to be drawn: the loop must keep running frames until it
    /// commits, its timeout passes or its rect is clear.
    #[must_use]
    pub fn is_settling(&self) -> bool {
        !self.opening.is_empty()
    }

    /// The (frame, content) rects `window` keeps while a new window of its `space` settles, from
    /// `last` (what was drawn last). `commits` is its client's commit count: a commit during the
    /// hold lets it go to its new rect.
    pub fn hold(
        &mut self,
        window: WindowId,
        space: Option<SpaceId>,
        tiled: bool,
        last: Option<(Rect, Rect)>,
        commits: u64,
    ) -> Option<(Rect, Rect)> {
        if !tiled || self.opening.contains_key(&window) || !self.holding.contains(&space) {
            self.held.remove(&window);
            return None;
        }
        let (target, content) = last?;
        let held = self.held.entry(window).or_insert(Held {
            target,
            content,
            space,
            commits,
            released: false,
        });
        if commits > held.commits {
            held.released = true;
        }
        (!held.released).then_some((held.target, held.content))
    }

    /// Whether `window` keeps its old rect this frame for a new window of its space.
    #[must_use]
    pub fn is_held(&self, window: WindowId) -> bool {
        self.held.get(&window).is_some_and(|h| !h.released)
    }

    /// Whether the new `window` may be drawn this frame. `covered` says whether a shown tiled
    /// window of its space, held or moving, still covers its rect. Drawn once means drawn from
    /// then on.
    pub fn reveal(&mut self, window: WindowId, covered: bool) -> bool {
        let Some(o) = self.opening.get(&window) else {
            return true;
        };
        let clear = !o.tiled || !covered;
        if o.committed && clear {
            self.opening.remove(&window);
            true
        } else {
            false
        }
    }
}
