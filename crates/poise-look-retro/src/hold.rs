//! The settle rule in the retro look (docs/internals/ENGINE_AND_SHELL.md, "The settle rule"). The engine holds
//! a layout change until its clients have answered; meanwhile the windows it holds, and the tiled
//! windows of their spaces, stay where they were last drawn, and a new window it holds is not
//! drawn. When it lets them go they all jump to their new places in one frame: the retro look does
//! not animate. The titles of groups and the kind of a frame wait with them: they are part of the
//! same layout.
//!
//! So it is with a window that becomes fullscreen: until it jumps, it keeps its frame, and what it
//! will cover and the panels stay. One that stops being fullscreen covers them until it jumps.

use std::collections::{BTreeMap, BTreeSet};

use poise_desktop::{Desktop, Frame, Group, GroupId, Item, Panels, Placement, Shown, SpaceId};
use poise_math::Rect;
use poise_shell::Edges;
use poise_types::{OutputId, WindowId};

/// How a window was last drawn.
#[derive(Debug, Clone)]
struct Drawn {
    outer: Rect,
    content: Rect,
    frame: Frame,
    in_fullscreen: bool,
    visible: bool,
}

#[derive(Debug, Clone, Default)]
pub(crate) struct Hold {
    last: BTreeMap<WindowId, Drawn>,
    /// How held windows stay until they are let go.
    kept: BTreeMap<WindowId, Drawn>,
    last_groups: BTreeMap<GroupId, Group>,
    /// Outputs where something fullscreen waits to come (`Above`) or to go (`Hidden`).
    panels: BTreeMap<OutputId, Panels>,
}

fn tiled(p: &Placement) -> bool {
    p.plan.states.tiled != Edges::NONE && !p.plan.states.fullscreen
}

impl Hold {
    pub(crate) fn panels(&self, output: OutputId) -> Option<Panels> {
        self.panels.get(&output).copied()
    }

    /// `desktop` as it is shown while the engine holds `held`, or `None` when nothing waits.
    pub(crate) fn apply(
        &mut self,
        desktop: &Desktop,
        held: &BTreeSet<WindowId>,
    ) -> Option<Desktop> {
        self.panels.clear();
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
        let mut leaving = BTreeSet::new();
        for item in &mut shown.items {
            let Item::Window(p) = item else {
                continue;
            };
            if !held.contains(&p.window) && !(tiled(p) && holding.contains(&p.space)) {
                continue;
            }
            waiting.insert(p.window);
            let kept = match self.kept.get(&p.window) {
                Some(k) => Some(k.clone()),
                None => self.last.get(&p.window).cloned(),
            };
            let output = p
                .space
                .and_then(|s| desktop.space(s)?.output)
                .filter(|_| desktop.is_visible(&Item::Window(p.clone())));
            match kept {
                Some(kept) => {
                    p.outer = kept.outer;
                    p.content = kept.content;
                    // Its content was laid out for this frame. What the title says is news.
                    p.frame.kind = kept.frame.kind;
                    p.frame.style.border_width = kept.frame.style.border_width;
                    p.frame.style.min_border = kept.frame.style.min_border;
                    if kept.visible
                        && kept.in_fullscreen != p.in_fullscreen
                        && let Some(output) = output
                    {
                        p.frame = kept.frame.clone();
                        self.panels.insert(
                            output,
                            if kept.in_fullscreen {
                                leaving.insert(p.window);
                                Panels::Hidden
                            } else {
                                Panels::Above
                            },
                        );
                    }
                    self.kept.insert(p.window, kept);
                }
                // Never drawn: a new window shows when its layout applies.
                None => {
                    p.shown = Shown::Hidden;
                    if let Some(output) = output.filter(|_| p.in_fullscreen) {
                        self.panels.insert(output, Panels::Above);
                    }
                }
            }
        }
        self.kept.retain(|w, _| waiting.contains(w));
        self.keep_titles(&mut shown, &holding);
        self.keep_around(&mut shown, &leaving);
        Some(shown)
    }

    /// The titles of groups stay with the tiles below them: those that come wait, those that go
    /// are still there.
    fn keep_titles(&self, shown: &mut Desktop, holding: &BTreeSet<Option<SpaceId>>) {
        let mut missing: BTreeMap<GroupId, &Group> = (self.last_groups.iter())
            .filter(|(_, g)| holding.contains(&g.space))
            .map(|(id, g)| (*id, g))
            .collect();
        for item in &mut shown.items {
            let Item::Group(g) = item else { continue };
            match missing.remove(&g.id) {
                Some(last) => *g = last.clone(),
                None if holding.contains(&g.space) => g.shown = Shown::Hidden,
                None => {}
            }
        }
        let back = missing.into_values().map(|g| Item::Group(g.clone()));
        shown.items.splice(0..0, back);
    }

    /// Leave what is around the windows that wait to become fullscreen, or to stop being it, as
    /// it was.
    fn keep_around(&self, shown: &mut Desktop, leaving: &BTreeSet<WindowId>) {
        if self.panels.is_empty() {
            return;
        }
        let spaces: Vec<(SpaceId, Panels)> = shown
            .spaces
            .iter()
            .filter_map(|s| Some((s.id, self.panels(s.output?)?)))
            .collect();
        for item in &mut shown.items {
            let waits = |space: Option<SpaceId>| {
                let at = spaces.iter().find(|(id, _)| Some(*id) == space);
                at.map(|(_, panels)| *panels)
            };
            match item {
                Item::Window(p) => {
                    if p.shown == Shown::Covered && waits(p.space) == Some(Panels::Above) {
                        p.shown = Shown::Normal;
                    }
                }
                Item::Group(g) => {
                    if waits(g.space).is_none() {
                        continue;
                    }
                    if let Some(last) = self.last_groups.get(&g.id)
                        && last.in_fullscreen != g.in_fullscreen
                    {
                        *g = last.clone();
                    } else if g.shown == Shown::Covered && waits(g.space) == Some(Panels::Above) {
                        g.shown = Shown::Normal;
                    }
                }
            }
        }
        // What still fills the output is above the rest.
        shown.items.sort_by_key(|item| match item {
            Item::Window(p) => leaving.contains(&p.window),
            Item::Group(g) => g.in_fullscreen && waits_to_go(&spaces, g.space),
        });
    }

    /// Note how `desktop` showed each window, as drawn.
    pub(crate) fn drawn(&mut self, desktop: &Desktop) {
        let mut seen = 0;
        for item in &desktop.items {
            let Item::Window(p) = item else { continue };
            let hidden = matches!(p.shown, Shown::Hidden | Shown::Covered);
            if !hidden || self.last.contains_key(&p.window) {
                self.last.insert(
                    p.window,
                    Drawn {
                        outer: p.outer,
                        content: p.content,
                        frame: p.frame.clone(),
                        in_fullscreen: p.in_fullscreen,
                        visible: desktop.is_visible(item),
                    },
                );
            }
            seen += 1;
        }
        if self.last.len() > seen {
            let live: BTreeSet<WindowId> = desktop.placements().map(|p| p.window).collect();
            self.last.retain(|w, _| live.contains(w));
        }
        self.last_groups = desktop.groups().map(|g| (g.id, g.clone())).collect();
    }
}

fn waits_to_go(spaces: &[(SpaceId, Panels)], space: Option<SpaceId>) -> bool {
    let at = spaces.iter().find(|(id, _)| Some(*id) == space);
    at.is_some_and(|(_, panels)| *panels == Panels::Hidden)
}

#[cfg(test)]
mod tests {
    use poise_types::OutputId;
    use poise_wm::WmState;
    use poise_wm::desktop::DesktopCache;

    use super::*;

    fn picture(wm: &WmState, output: OutputId) -> Desktop {
        let metrics = BTreeMap::from([(output, crate::RetroLook::default().metrics(1.0))]);
        DesktopCache::default()
            .desktop(wm, &metrics, &BTreeMap::new())
            .clone()
    }

    /// Tabs come and go together with the windows below them, not while those still wait.
    #[test]
    fn the_titles_of_a_group_wait_with_its_windows() {
        let mut wm = WmState::new();
        let area = Rect::new(0.0, 0.0, 800.0, 600.0);
        let (output, _) = wm.add_output("HEADLESS-1", area, 1.0);
        for title in ["one", "two"] {
            let _ = wm.open_window(title, title);
        }
        let split = picture(&wm, output);
        let _ = wm.run_commands("layout tabbed");
        let tabs = picture(&wm, output);
        let held: BTreeSet<WindowId> = split.placements().map(|p| p.window).collect();
        let seen = |d: &Desktop| d.groups().filter(|g| g.shown == Shown::Normal).count();
        assert_eq!((seen(&split), seen(&tabs)), (0, 1));
        for (from, to) in [(&split, &tabs), (&tabs, &split)] {
            let mut hold = Hold::default();
            hold.drawn(from);
            let shown = hold.apply(to, &held).expect("held");
            assert_eq!(seen(&shown), seen(from), "as long as the windows wait");
            for p in from.placements() {
                let now = shown.placement(p.window).expect("placed");
                if p.shown == Shown::Normal {
                    assert_eq!((now.outer, now.content), (p.outer, p.content));
                } else {
                    assert_eq!(now.shown, Shown::Hidden, "one behind a tab still is");
                }
            }
            assert!(hold.apply(to, &BTreeSet::new()).is_none());
        }
    }
}
