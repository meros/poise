//! The settle rule in the 3.1 look (docs/ENGINE_AND_SHELL.md, "Step 7c"). The engine holds a
//! layout change until its clients have answered; meanwhile the windows it holds, and the tiled
//! windows of their spaces, stay where they were last drawn, and a new window it holds is not
//! drawn. When it lets them go they all jump to their new places in one frame: the 3.1 look does
//! not animate.

use std::collections::{BTreeMap, BTreeSet};

use poise_desktop::{Desktop, Item, Placement, Shown, SpaceId};
use poise_math::Rect;
use poise_shell::Edges;
use poise_types::WindowId;

#[derive(Debug, Clone, Default)]
pub(crate) struct Hold {
    /// Where each window was last drawn: (outer, content).
    last: BTreeMap<WindowId, (Rect, Rect)>,
    /// The rects held windows keep until they are let go.
    kept: BTreeMap<WindowId, (Rect, Rect)>,
}

fn tiled(p: &Placement) -> bool {
    p.plan.states.tiled != Edges::NONE && !p.plan.states.fullscreen
}

impl Hold {
    /// `desktop` as it is shown while the engine holds `held`, or `None` when nothing waits.
    pub(crate) fn apply(
        &mut self,
        desktop: &Desktop,
        held: &BTreeSet<WindowId>,
    ) -> Option<Desktop> {
        if held.is_empty() {
            self.kept.clear();
            return None;
        }
        let holding: BTreeSet<Option<SpaceId>> = desktop
            .placements()
            .filter(|p| held.contains(&p.window) && tiled(p))
            .map(|p| p.space)
            .collect();
        let mut shown = desktop.clone();
        let mut waiting = BTreeSet::new();
        for item in &mut shown.items {
            let Item::Window(p) = item else {
                continue;
            };
            if !held.contains(&p.window) && !(tiled(p) && holding.contains(&p.space)) {
                continue;
            }
            waiting.insert(p.window);
            let kept = match self.kept.get(&p.window) {
                Some(&k) => Some(k),
                None => self.last.get(&p.window).copied(),
            };
            match kept {
                Some((outer, content)) => {
                    self.kept.insert(p.window, (outer, content));
                    p.outer = outer;
                    p.content = content;
                }
                // Never drawn: a new window shows when its layout applies.
                None => p.shown = Shown::Hidden,
            }
        }
        self.kept.retain(|w, _| waiting.contains(w));
        Some(shown)
    }

    /// Note where `desktop` put each window, as drawn.
    pub(crate) fn drawn(&mut self, desktop: &Desktop) {
        let mut seen = 0;
        for p in desktop.placements() {
            if p.shown != Shown::Hidden || self.last.contains_key(&p.window) {
                self.last.insert(p.window, (p.outer, p.content));
            }
            seen += 1;
        }
        if self.last.len() > seen {
            let live: BTreeSet<WindowId> = desktop.placements().map(|p| p.window).collect();
            self.last.retain(|w, _| live.contains(w));
        }
    }
}
