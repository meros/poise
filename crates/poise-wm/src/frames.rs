//! What frame a window has, and where one that floats is with it.
//!
//! Both follow from facts: what the app asked, what the user's rule says, the role that the window
//! has now, and where the user put it. Nothing here is kept, so any way to the same facts gives the
//! same window.

use poise_desktop::FrameKind;
use poise_math::{Rect, Size};
use poise_types::Border;

use crate::id::{NodeId, WindowId, WorkspaceId};
use crate::state::WmState;
use crate::tree::{Container, HideEdgeBorders, SmartBorders, WindowMeta};

/// The frame of one window.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct WindowFrame {
    pub kind: FrameKind,
    /// The width of its border, in place of the look's.
    pub border: Option<f32>,
}

impl WmState {
    /// The frame of the window `meta` in `container`. `lone`: [`Self::hides_lone_border`] of its
    /// workspace.
    pub(crate) fn window_frame(
        &self,
        container: &Container,
        meta: &WindowMeta,
        lone: bool,
    ) -> WindowFrame {
        let kind = if container.fullscreen.is_fullscreen() {
            FrameKind::Fullscreen
        } else {
            self.frame_at_rest(container, meta)
        };
        let border = if lone && !self.is_floating(container.id) {
            Some(0.0)
        } else {
            self.own_border(meta, self.is_floating(container.id))
        };
        WindowFrame { kind, border }
    }

    /// Which frame a window has when it is not fullscreen.
    pub(crate) fn frame_at_rest(&self, container: &Container, meta: &WindowMeta) -> FrameKind {
        let tabbed = self.has_tab(container.id);
        self.frame_as(meta, container.floating, container.maximised, tabbed)
    }

    fn frame_as(
        &self,
        meta: &WindowMeta,
        floats: bool,
        maximised: bool,
        tabbed: bool,
    ) -> FrameKind {
        let rule = meta.border.or(self.floating_border.filter(|_| floats));
        if rule == Some(Border::None) {
            FrameKind::Bare
        } else if !meta.decoration.wants_bar() || rule == Some(Border::Pixel) || tabbed {
            // Its title is on the tab, if it has one.
            FrameKind::Plain
        } else if !floats {
            FrameKind::Normal
        } else if maximised {
            FrameKind::Maximised
        } else if meta.transient_for.is_some() {
            FrameKind::Dialog
        } else {
            FrameKind::Floating
        }
    }

    /// The width that a rule gives the border of a window.
    fn own_border(&self, meta: &WindowMeta, floats: bool) -> Option<f32> {
        let floating = || self.floating_border_width.filter(|_| floats);
        meta.border_width.or_else(floating)
    }

    /// Width of the border of `id` when it is shown, whatever `border none`, fullscreen or smart
    /// borders say.
    #[must_use]
    pub fn border_thickness(&self, id: NodeId) -> f32 {
        let meta = self.containers.get(&id).and_then(Container::as_leaf);
        let floating = || self.floating_border_width.filter(|_| self.is_floating(id));
        meta.map_or_else(floating, |meta| self.own_border(meta, self.is_floating(id)))
            .unwrap_or(self.border_width)
            .max(0.0)
    }

    /// The width of the border that `id` has now.
    #[must_use]
    pub fn effective_border_width(&self, id: NodeId) -> f32 {
        let Some(c) = self.containers.get(&id) else {
            return self.border_width.max(0.0);
        };
        let lone = self.hides_lone_border(c.workspace);
        let Some(meta) = c.as_leaf() else {
            let hidden = c.fullscreen.is_fullscreen() || (lone && !self.is_floating(id));
            return if hidden {
                0.0
            } else {
                self.border_thickness(id)
            };
        };
        let frame = self.window_frame(c, meta, lone);
        match frame.kind {
            FrameKind::Fullscreen | FrameKind::Bare => 0.0,
            _ => frame.border.unwrap_or(self.border_width).max(0.0),
        }
    }

    /// `smart_borders` and `hide_edge_borders smart` take the border from a lone tiled window.
    pub(crate) fn hides_lone_border(&self, ws: WorkspaceId) -> bool {
        if self.tiled_window_count(ws) > 1 {
            return false;
        }
        let no_gaps = self.effective_workspace_gaps(ws).is_none();
        match (self.smart_borders, self.hide_edge_borders) {
            (SmartBorders::On, _) | (_, HideEdgeBorders::Smart) => true,
            (SmartBorders::NoGaps, _) | (_, HideEdgeBorders::SmartNoGaps) => no_gaps,
            _ => false,
        }
    }

    /// Height of the title bar on the floating container `id`, 0 without one. It is the same
    /// while the window is maximised or fullscreen, so its place does not depend on that.
    #[must_use]
    pub fn title_bar_height(&self, id: NodeId) -> f32 {
        let floating = self.containers.get(&id).filter(|c| c.floating);
        floating
            .and_then(|c| Some(self.frame_at_rest(c, c.as_leaf()?)))
            .map_or(0.0, |kind| self.look_metrics.frame(kind).inner.top)
    }

    /// The border and the title bar of the floating container `id` when it is not fullscreen.
    pub(crate) fn floating_frame(&self, id: NodeId) -> (f32, f32) {
        if self.is_floating_toplevel(id) {
            self.frame_afloat(id)
        } else {
            (0.0, 0.0)
        }
    }

    /// The border and the title bar that `id` has when it floats, whether or not it does now.
    fn frame_afloat(&self, id: NodeId) -> (f32, f32) {
        let leaf = self.containers.get(&id);
        let Some((c, meta)) = leaf.and_then(|c| Some((c, c.as_leaf()?))) else {
            // The windows in a group have the borders.
            return (0.0, 0.0);
        };
        let kind = self.frame_as(meta, true, c.floating && c.maximised, false);
        let border = match kind {
            FrameKind::Bare => 0.0,
            _ => (self.own_border(meta, true).unwrap_or(self.border_width)).max(0.0),
        };
        (border, self.look_metrics.frame(kind).inner.top)
    }

    /// Where the floating container `id` is when it is neither maximised nor fullscreen, with its
    /// frame. That goes around [`Container::floating_rect`], so the content stays where it is when
    /// a title bar comes or goes; where the work area leaves no room above, the window makes
    /// room. One that reaches out of the work area without a bar, or that the pointer holds, is
    /// where it was put.
    #[must_use]
    pub fn floating_place(&self, id: NodeId) -> Rect {
        let Some(c) = self.containers.get(&id) else {
            return Rect::ZERO;
        };
        let (border, bar) = self.floating_frame(id);
        let own = c.floating_rect.expand(border);
        let place = Rect::new(own.x, own.y - bar, own.w, own.h + bar);
        if bar <= 0.0 || self.active_floating_drag == Some(id) {
            return place;
        }
        let top = self.work_area(c.workspace).y;
        if own.y < top {
            // It was put there: to move it again each time that it is asked for would let it creep.
            return place;
        }
        place.translate(0.0, (top - place.y).max(0.0))
    }

    /// Whether the floating container `id` can fill the work area: a dialog stays a dialog.
    pub(crate) fn may_fill(&self, id: NodeId) -> bool {
        let leaf = self.containers.get(&id).and_then(Container::as_leaf);
        self.is_floating_toplevel(id) && leaf.is_none_or(|meta| meta.transient_for.is_none())
    }

    /// Whether `window` can fill the work area, or does.
    #[must_use]
    pub fn can_fill(&self, window: WindowId) -> bool {
        let node = self.window_to_node.get(&window);
        node.is_some_and(|id| self.may_fill(self.toplevel(*id)))
    }

    /// Whether `window` fills the work area.
    #[must_use]
    pub fn is_filling(&self, window: WindowId) -> bool {
        let node = self.window_to_node.get(&window);
        let top = node.and_then(|id| self.containers.get(&self.toplevel(*id)));
        top.is_some_and(|c| c.floating && c.maximised)
    }

    /// Whether an app or a taskbar can put `id` away in the scratchpad: what floats, as a tile
    /// would lose its place, and not what is fullscreen.
    pub(crate) fn may_minimise(&self, id: NodeId) -> bool {
        self.is_floating(id) && !self.has_fullscreen(self.toplevel(id))
    }

    /// Where the floating container `id` goes, unless it is fullscreen.
    pub(crate) fn floating_outer(&self, id: NodeId) -> Rect {
        match self.containers.get(&id) {
            Some(c) if c.maximised => self.work_area(c.workspace),
            _ => self.floating_place(id),
        }
    }

    /// Put the floating container `id` with its frame at `outer`. It is not maximised from then
    /// on.
    pub(crate) fn set_floating_outer(&mut self, id: NodeId, outer: Rect) {
        let (border, bar) = self.floating_frame(id);
        if let Some(c) = self.containers.get_mut(&id) {
            c.floating_rect = Rect::new(
                outer.x + border,
                outer.y + border + bar,
                (outer.w - 2.0 * border).max(1.0),
                (outer.h - 2.0 * border - bar).max(1.0),
            );
            c.maximised = false;
        }
        self.mark_node_dirty(id);
    }

    /// The size of the floating container `id` with its frame, around `content`.
    pub(crate) fn framed_size(&self, id: NodeId, content: Size) -> Size {
        let (border, bar) = self.frame_afloat(id);
        Size::new(content.w + 2.0 * border, content.h + 2.0 * border + bar)
    }

    /// The part of the output that panels leave to `ws`, without any gap.
    pub(crate) fn work_area(&self, ws: WorkspaceId) -> Rect {
        let output = self.workspaces.get(&ws).and_then(|ws| ws.output);
        output
            .and_then(|id| self.outputs.get(&id))
            .map_or(Rect::new(0.0, 0.0, 1280.0, 720.0), |o| o.usable_area)
    }
}

#[cfg(test)]
mod tests {
    use poise_desktop::{FrameMetrics, Insets, LookMetrics};
    use poise_shell::DecorationWish;

    use super::*;
    use crate::id::WindowId;

    const BAR: f32 = 30.0;

    /// A look with borders of 2 and a title bar on what floats, and one window.
    fn wm() -> (WmState, WindowId, NodeId) {
        let mut wm = WmState::new();
        let _ = wm.add_output("a", Rect::new(0.0, 0.0, 1000.0, 800.0), 1.0);
        wm.border_width = 2.0;
        let mut look = LookMetrics::default();
        for (kind, top) in [(FrameKind::Normal, 0.0), (FrameKind::Floating, BAR)] {
            let inner = Insets {
                top,
                ..Insets::default()
            };
            look.frames
                .insert(kind, FrameMetrics { border: 2.0, inner });
        }
        wm.look_metrics = look;
        let (window, _) = wm.open_window("one", "app");
        let id = wm.window_to_node[&window];
        (wm, window, id)
    }

    fn kind(wm: &WmState, id: NodeId) -> FrameKind {
        let c = &wm.containers[&id];
        wm.window_frame(c, c.as_leaf().unwrap(), false).kind
    }

    fn run(wm: &mut WmState, command: &str) {
        let (_, results) = wm.run_commands(command);
        assert!(results.iter().all(Result::is_ok), "{command}: {results:?}");
    }

    #[test]
    fn the_frame_follows_the_table_of_the_design() {
        use DecorationWish::{Client, None as Never, Open, Server};
        let (mut wm, window, id) = wm();
        for wish in [Server, Open, Client, Never] {
            wm.set_window_decoration(window, wish);
            let own_bar = matches!(wish, Client | Never);
            for (rule, bare, pixel) in [
                ("border normal", false, false),
                ("border pixel", false, true),
                ("border none", true, false),
            ] {
                run(&mut wm, rule);
                let expect = |tile: bool| match () {
                    () if bare => FrameKind::Bare,
                    () if own_bar || pixel => FrameKind::Plain,
                    () if tile => FrameKind::Normal,
                    () => FrameKind::Floating,
                };
                assert_eq!(kind(&wm, id), expect(true), "tile, {wish:?}, {rule}");
                run(&mut wm, "floating enable");
                assert_eq!(kind(&wm, id), expect(false), "float, {wish:?}, {rule}");
                run(&mut wm, "fullscreen enable");
                assert_eq!(kind(&wm, id), FrameKind::Fullscreen);
                run(&mut wm, "fullscreen disable, floating disable");
                assert_eq!(kind(&wm, id), expect(true), "tile again, {wish:?}, {rule}");
            }
        }
    }

    #[test]
    fn default_floating_border_is_for_floats_and_a_rule_of_the_window_comes_first() {
        let (mut wm, window, id) = wm();
        wm.set_window_decoration(window, DecorationWish::Server);
        wm.floating_border = Some(Border::Pixel);
        assert_eq!(kind(&wm, id), FrameKind::Normal);
        run(&mut wm, "floating enable");
        assert_eq!(kind(&wm, id), FrameKind::Plain);
        run(&mut wm, "border normal");
        assert_eq!(kind(&wm, id), FrameKind::Floating);
    }

    #[test]
    fn the_content_stays_when_the_bar_comes_and_the_window_stays_on_the_screen() {
        let (mut wm, window, id) = wm();
        run(&mut wm, "floating enable");
        for (y, moved) in [(100.0, 0.0), (10.0, 20.0), (0.0, BAR)] {
            wm.set_window_decoration(window, DecorationWish::Client);
            let own = Rect::new(100.0, y, 400.0, 300.0);
            wm.set_floating_outer(id, own);
            assert_eq!(wm.floating_place(id), own);
            wm.set_window_decoration(window, DecorationWish::Server);
            let place = wm.floating_place(id);
            assert_eq!(place, Rect::new(100.0, y - BAR + moved, 400.0, 330.0));
            wm.set_window_decoration(window, DecorationWish::Client);
            assert_eq!(wm.floating_place(id), own, "and back");
        }
    }

    #[test]
    fn a_returned_window_has_its_bar_and_its_place_as_soon_as_its_app_is_back() {
        let (mut wm, window, id) = wm();
        wm.set_window_decoration(window, DecorationWish::Server);
        run(&mut wm, "floating enable, move position 100 px 200 px");
        let before = (kind(&wm, id), wm.window_rect(window));
        assert_eq!(before.0, FrameKind::Floating);
        let json = serde_json::to_string(&wm.session()).unwrap();
        wm.restore_session(serde_json::from_str(&json).unwrap())
            .unwrap();
        wm.set_window_decoration(window, DecorationWish::Server);
        let _ = wm.return_window(window, "one".into(), "app".into(), None);
        assert_eq!((kind(&wm, id), wm.window_rect(window)), before);
    }

    #[test]
    fn the_tabs_of_a_group_replace_the_bars() {
        let (mut wm, window, id) = wm();
        wm.tab_bar_height = 32.0;
        let (other, _) = wm.open_window("two", "app");
        let two = wm.window_to_node[&other];
        for window in [window, other] {
            wm.set_window_decoration(window, DecorationWish::Server);
        }
        assert_eq!(kind(&wm, id), FrameKind::Normal);
        run(&mut wm, "layout tabbed");
        for group in ["nop", "focus parent, floating enable"] {
            run(&mut wm, group);
            assert_eq!(kind(&wm, id), FrameKind::Plain, "{group}");
            assert_eq!(kind(&wm, two), FrameKind::Plain, "{group}");
        }
        run(&mut wm, "floating disable, focus child, layout splith");
        assert_eq!(kind(&wm, id), FrameKind::Normal, "out of the group again");
    }

    #[test]
    fn a_session_of_an_older_poise_still_says_border_none() {
        let (mut wm, _, id) = wm();
        run(&mut wm, "border none");
        let meta = wm.containers[&id].as_leaf().unwrap();
        let mut json = serde_json::to_value(meta).unwrap();
        assert_eq!(json["border_none"], true, "an older Poise reads this");
        json.as_object_mut().unwrap().remove("border");
        let read: WindowMeta = serde_json::from_value(json.clone()).unwrap();
        assert_eq!(read.border, Some(Border::None));
        json["border_none"] = false.into();
        let read: WindowMeta = serde_json::from_value(json).unwrap();
        assert_eq!(read.border, None);
    }
}
