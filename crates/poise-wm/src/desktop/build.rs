//! From the tree to a [`Desktop`]. Pure: the same tree always gives the same desktop.

use std::collections::BTreeMap;

use poise_desktop::{
    Desktop, Frame, FrameKind, Group, GroupKind, Item, ItemKey, LookMetrics, Motion, OpensAt,
    PartKind, PartSet, Placement, Preview, PreviewKind, Resize, Selection, Shown, Slot, Space,
    StyleOverrides, View,
};
use poise_math::{Point, Rect, Size};
use poise_shell::{Decoration, Edges, Focus, SizeRule, WindowPlan, WindowStates};
use poise_types::{OutputId, WindowId};

use crate::id::{NodeId, WorkspaceId};
use crate::layout::LayoutEngineKind;
use crate::state::WmState;
use crate::tiled_drag::TiledDrag;
use crate::tree::{Container, HideEdgeBorders, LayoutMode, SmartBorders, WindowMeta, Workspace};
use crate::workspace_transform::WorkspaceTransform;

pub(super) fn desktop(
    wm: &WmState,
    metrics: &BTreeMap<OutputId, LookMetrics>,
    styles: &BTreeMap<WindowId, StyleOverrides>,
) -> Desktop {
    let mut spaces: Vec<Space> = Vec::with_capacity(wm.workspaces.len());
    for ws in wm.workspaces.values() {
        spaces.push(space(wm, ws, true));
        if viewport_of(ws).is_some() {
            spaces.push(space(wm, ws, false));
        }
    }
    let builder = Builder {
        wm,
        metrics,
        no_metrics: LookMetrics::default(),
        hidden_borders: wm
            .workspaces
            .keys()
            .map(|&ws| (ws, hides_lone_border(wm, ws)))
            .collect(),
        presented: wm
            .workspaces
            .keys()
            .map(|&ws| (ws, Presented::of(wm, ws)))
            .collect(),
        resting: resting_focus(wm),
        zooms: wm
            .workspaces
            .keys()
            .filter_map(|&ws| wm.zoomed_tiles(ws))
            .flat_map(|(tiles, scale)| tiles.into_iter().map(move |id| (id, scale)))
            .collect(),
    };

    let windows: Vec<(NodeId, Placement)> = wm
        .window_to_node
        .values()
        .filter_map(|&id| {
            let container = wm.containers.get(&id)?;
            let meta = container.as_leaf()?;
            let style = styles.get(&meta.window).cloned().unwrap_or_default();
            Some((id, builder.placement(container, meta, style)))
        })
        .collect();
    let window_styles: BTreeMap<WindowId, &StyleOverrides> = windows
        .iter()
        .map(|(_, p)| (p.window, &p.frame.style))
        .collect();
    let groups: Vec<(NodeId, Group)> = builder
        .group_nodes()
        .into_iter()
        .filter_map(|id| Some((id, builder.group(id, &window_styles)?)))
        .collect();

    let mut items: Vec<(i32, Item)> = Vec::with_capacity(windows.len() + groups.len());
    items.extend(windows.into_iter().map(|(id, p)| {
        let height = builder.height(id);
        (height, Item::Window(p))
    }));
    // Titles are above all windows of their layer. The slots are drawn one above the strip they
    // sit on, and after a window at the same height.
    items.extend(groups.into_iter().map(|(id, g)| {
        let height = titles_height(builder.height(id)) + 1;
        (height, Item::Group(g))
    }));
    items.sort_by_key(|(height, _)| *height);

    let mut previews: Vec<Preview> = wm
        .snap
        .preview
        .iter()
        .filter_map(|preview| {
            let ws = wm.outputs.get(&preview.output)?.active_workspace;
            // Floating windows of a strip are in its still space; so is where they snap to.
            let space = if wm.workspaces.get(&ws).and_then(viewport_of).is_some() {
                super::still_space(ws)
            } else {
                ws.into()
            };
            Some(Preview {
                space: Some(space),
                rect: preview.rect,
                kind: PreviewKind::Snap,
            })
        })
        .collect();
    previews.extend(builder.drag_previews());
    let selection = builder.selection();
    let resize = builder.resize();
    let mut desktop = Desktop {
        selection,
        resize,
        seams: wm.drawn_seams(),
        spaces,
        items: items.into_iter().map(|(_, item)| item).collect(),
        focus: wm.focused_window().map_or(Focus::None, Focus::Window),
        previews,
        overviews: Vec::new(),
    };
    // Live is what is drawn.
    let live: Vec<bool> = desktop
        .items
        .iter()
        .map(|i| desktop.is_visible(i))
        .collect();
    for (item, live) in desktop.items.iter_mut().zip(live) {
        if let Item::Window(p) = item {
            p.plan.live = live;
        }
    }
    desktop
}

/// How `workspace_transform` shows a workspace now.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Presented {
    Plainly,
    Transformed,
    /// Transformed, while another workspace is the active one of the output.
    Peeking,
}

impl Presented {
    fn of(wm: &WmState, ws: WorkspaceId) -> Self {
        if away_transform(wm, ws).is_none() {
            return Self::Plainly;
        }
        if wm.is_workspace_shown(ws) {
            return Self::Transformed;
        }
        let visible = away_transform(wm, ws).is_some_and(|t| t.alpha > 0.001);
        if visible {
            Self::Peeking
        } else {
            Self::Plainly
        }
    }
}

/// The transform of `ws`, if it moves the workspace away from where it is at rest.
fn away_transform(wm: &WmState, ws: WorkspaceId) -> Option<&WorkspaceTransform> {
    wm.workspace_transforms
        .get(&ws)
        .filter(|t| t.active && !t.is_identity_target())
        .filter(|_| wm.workspace_output_rect(ws).is_some())
}

/// The space of `ws`, or with `strip` false the still space above the strip of a workspace that
/// scrolls one.
fn space(wm: &WmState, ws: &Workspace, strip: bool) -> Space {
    let output = ws.output.filter(|o| wm.outputs.contains_key(o));
    let full = wm
        .workspace_output_rect(ws.id)
        .unwrap_or_else(|| wm.workspace_area(ws.id));
    let view_at = |(scale, dx, dy): (f32, f32, f32), alpha: f32| View {
        offset: Point::new(dx, dy),
        scale: scale.max(0.01),
        opacity: alpha.clamp(0.0, 1.0),
        motion: Motion::Jump,
    };
    let away = away_transform(wm, ws.id);
    // A container that covers all outputs shows whatever workspace it is on.
    let covers_all = wm
        .global_fullscreen()
        .is_some_and(|id| wm.workspace_of(id) == Some(ws.id));
    let at_rest = || {
        if wm.is_workspace_shown(ws.id) || covers_all {
            return View::REST;
        }
        // Out of sight, at the place it will come from.
        let target = away.map(|t| (t.scale, t.dx, t.dy));
        let staged = wm.workspace_transforms.get(&ws.id).and_then(|t| t.staged);
        target
            .or(staged)
            .map_or(View::HIDDEN, |place| view_at(place, 0.0))
    };
    let presented = Presented::of(wm, ws.id);
    let view = match (away, presented) {
        (Some(t), Presented::Transformed | Presented::Peeking) => {
            view_at((t.scale, t.dx, t.dy), t.alpha)
        }
        _ => at_rest(),
    };
    let enter_from = away
        .filter(|_| presented == Presented::Peeking)
        .and_then(|t| t.entry_origin)
        .map(|place| view_at(place, 0.0));
    // An engine with a strip wider than the output scrolls the whole space: windows keep their
    // rects, and what is off to the side is not drawn on the next output.
    let viewport = viewport_of(ws).filter(|_| strip);
    let (view, enter_from) = match viewport {
        Some(x) => (scrolled(view, x), enter_from.map(|v| scrolled(v, x))),
        None => (view, enter_from),
    };
    let clip = if away.is_some() || output.is_none() || viewport.is_some() {
        full
    } else {
        wm.total_output_bounds().unwrap_or(full)
    };
    Space {
        id: if strip {
            ws.id.into()
        } else {
            super::still_space(ws.id)
        },
        output,
        clip,
        pivot: full.center(),
        view,
        enter_from,
        picture: None,
    }
}

/// How far the engine of `ws` has scrolled its strip, if it has one.
pub(crate) fn viewport_of(ws: &Workspace) -> Option<f32> {
    ws.engine_state
        .engine(ws.layout_engine)
        .viewport()
        .map(|v| v.x)
}

/// `view` with its content moved `x` to the left, before the scale.
pub(super) fn scrolled(view: View, x: f32) -> View {
    View {
        offset: Point::new(view.offset.x - x * view.scale, view.offset.y),
        ..view
    }
}

/// `smart_borders` and `hide_edge_borders smart` take the border from a lone tiled window.
fn hides_lone_border(wm: &WmState, ws: WorkspaceId) -> bool {
    if wm.tiled_window_count(ws) > 1 {
        return false;
    }
    let no_gaps = wm.effective_workspace_gaps(ws).is_none();
    match (wm.smart_borders, wm.hide_edge_borders) {
        (SmartBorders::On, _) | (_, HideEdgeBorders::Smart) => true,
        (SmartBorders::NoGaps, _) | (_, HideEdgeBorders::SmartNoGaps) => no_gaps,
        _ => false,
    }
}

/// On each output but the focused one, what the focus goes to when the user goes there.
fn resting_focus(wm: &WmState) -> Vec<NodeId> {
    wm.outputs
        .values()
        .filter(|o| wm.focused_output != Some(o.id))
        .filter_map(|o| {
            let root = wm.workspaces.get(&o.active_workspace)?.root;
            wm.focus_inactive_window(root)
        })
        .collect()
}

struct Builder<'a> {
    wm: &'a WmState,
    metrics: &'a BTreeMap<OutputId, LookMetrics>,
    no_metrics: LookMetrics,
    hidden_borders: BTreeMap<WorkspaceId, bool>,
    presented: BTreeMap<WorkspaceId, Presented>,
    resting: Vec<NodeId>,
    /// The tiles that their engine shows zoomed out.
    zooms: BTreeMap<NodeId, f32>,
}

impl Builder<'_> {
    fn placement(
        &self,
        container: &Container,
        meta: &WindowMeta,
        style: StyleOverrides,
    ) -> Placement {
        let wm = self.wm;
        let id = container.id;
        let fullscreen = container.fullscreen.is_fullscreen();
        let floating = wm.is_floating(id);
        let shown = self.shown(id);
        let output = self.output_for(container.workspace);
        let metrics = output
            .and_then(|o| self.metrics.get(&o))
            .unwrap_or(&self.no_metrics);

        let mut frame = self.window_frame(container, meta, style, floating);
        // Zoomed out, the window is laid out larger around the same center, and the view brings it
        // back to its place. Its border is as wide on screen as that of the others.
        let zoom = self.zooms.get(&id).copied().unwrap_or(1.0);
        let outer = container.rect.scaled(1.0 / zoom);
        if zoom != 1.0 {
            let border = metrics.border_width(frame.kind, &frame.style);
            if border > 0.0 {
                frame.style.border_width = Some(border / zoom);
            }
        }
        let shown_scale = zoom * meta.view_scale;
        let content = metrics.content_rect(frame.kind, &frame.style, outer);
        let (_, _, w, h) = content.to_i32_rounded();
        let tiled = !fullscreen && !floating;
        let space = self.space_of(container);
        // A carried tile looks focused, and is once it is dropped. No client is told before that.
        let drag = wm.tiled_drag();
        let held = drag.is_some_and(|d| d.window() == meta.window);
        // Among pictures it stays in its place here, and the shell puts the copy in the hand.
        let carried = drag.filter(|d| held && d.over().is_none());
        let in_focus = match drag {
            Some(_) => held,
            None => wm
                .focused_node
                .is_some_and(|f| f == id || wm.has_ancestor(id, f)),
        };
        let (space, shown) = match carried {
            Some(drag) => (self.carry_space(drag).or(space), Shown::Normal),
            None => (space, shown),
        };
        Placement {
            window: meta.window,
            space,
            group: container
                .parent
                .filter(|p| group_kind(wm.layout_of(*p)).is_some())
                .map(Into::into),
            outer,
            content,
            shown,
            in_fullscreen: wm.fullscreen_ancestor(id).is_some(),
            // Around the center of `outer`. The look draws it so; nothing else changes.
            view: match carried {
                Some(drag) => Some(drag.view(outer, zoom)),
                None => (shown_scale != 1.0).then_some(View {
                    scale: shown_scale,
                    ..View::REST
                }),
            },
            zoom,
            carried: carried.map(|drag| drag.held(outer)),
            motion: Motion::Jump,
            in_focus,
            focused_inactive: !in_focus
                && container
                    .parent
                    .is_some_and(|p| wm.active_child(p) == Some(id)),
            resting_focus: !in_focus && self.resting.contains(&id),
            opens_at: self.opens_at(container),
            sticky: wm.is_sticky(wm.toplevel(id)),
            scratchpad: wm.scratchpad.contains(&wm.toplevel(id)),
            urgent: meta.urgent,
            lifted: tiled && drag.map_or_else(|| wm.is_lifted(id), |_| held),
            plan: WindowPlan {
                size: SizeRule::Exact(Size::new(w.max(1) as f32, h.max(1) as f32)),
                output,
                states: WindowStates {
                    tiled: if tiled { Edges::ALL } else { Edges::NONE },
                    fullscreen,
                    activated: wm.focused_node == Some(id),
                    ..WindowStates::default()
                },
                decoration: Decoration::Server,
                // Set from the spaces once they are all known.
                live: false,
                serial: 0,
                frame: outer,
                shown_scale,
                private: wm.privacy_of(meta.window),
            },
            frame,
        }
    }

    /// The space a carried tile is in: that of what is shown on the output under the pointer, the
    /// still one of a strip. So it is on the screen wherever it is carried to.
    fn carry_space(&self, drag: &TiledDrag) -> Option<poise_desktop::SpaceId> {
        let ws = self.wm.outputs.get(&drag.output()?)?.active_workspace;
        Some(self.still_space_of(ws))
    }

    /// The space of `ws` that does not scroll.
    fn still_space_of(&self, ws: WorkspaceId) -> poise_desktop::SpaceId {
        if self.wm.workspaces.get(&ws).and_then(viewport_of).is_some() {
            super::still_space(ws)
        } else {
            ws.into()
        }
    }

    /// The place a carried tile left, and the one it goes to.
    fn drag_previews(&self) -> Vec<Preview> {
        let wm = self.wm;
        let Some(drag) = wm.tiled_drag() else {
            return Vec::new();
        };
        let in_sight = |ws: WorkspaceId| {
            wm.is_workspace_shown(ws) || (drag.over().is_some() && wm.workspaces.contains_key(&ws))
        };
        let mut out = Vec::new();
        if let Some(container) = wm
            .window_to_node
            .get(&drag.window())
            .and_then(|id| wm.containers.get(id))
            && in_sight(container.workspace)
            && self.shown(container.id) == Shown::Normal
            && !container.floating
        {
            out.push(Preview {
                space: self.space_of(container),
                rect: container.rect,
                kind: PreviewKind::Well,
            });
        }
        if let Some((_, landing)) = drag.landing()
            && in_sight(landing.workspace)
        {
            let space = Some(self.still_space_of(landing.workspace));
            // Seen as a picture, a strip is whole: what counts is the place on it, not where that
            // is on the screen once the strip has scrolled there. Past its end is no room yet.
            let ws = wm.workspaces.get(&landing.workspace);
            let strip = (ws.and_then(|ws| ws.engine_state.engine(ws.layout_engine).viewport()))
                .filter(|_| drag.over().is_some());
            let by = strip.map_or(0.0, |v| {
                let area = wm.workspace_area(landing.workspace);
                let last = area.right() + v.max - v.x - landing.rect.w;
                (landing.scroll - v.x).min(last - landing.rect.x)
            });
            let mut add = |rect: Rect, kind| {
                let rect = rect.translate(by, 0.0);
                out.push(Preview { space, rect, kind });
            };
            add(landing.rect, PreviewKind::Drop);
            if let Some(title) = landing.title {
                add(title, PreviewKind::DropTitle);
            }
        }
        out
    }

    /// The side the next window opens at, when `container` has the focus and is alone in its split.
    fn opens_at(&self, container: &Container) -> Option<OpensAt> {
        let side = self.wm.opens_beside(container.id)?;
        (self.wm.focused_node == Some(container.id)).then_some(OpensAt {
            side,
            serial: self.wm.split_command_seq,
        })
    }

    /// The selected container, when it holds several windows.
    fn selection(&self) -> Option<Selection> {
        let wm = self.wm;
        let container = wm.containers.get(&wm.focused_node?)?;
        if container.children().is_empty()
            || self.shown(container.id) != Shown::Normal
            || wm.windows_under(container.id).len() < 2
        {
            return None;
        }
        Some(Selection {
            space: self.space_of(container),
            rect: container.rect,
        })
    }

    /// What the pointer resizes now, else what a key resized last.
    fn resize(&self) -> Option<Resize> {
        let wm = self.wm;
        let held = wm
            .active_floating_drag
            .filter(|_| wm.held_edges != Edges::NONE)
            .map(|id| (id, wm.held_edges));
        let (id, edges) = held.or(wm.last_resize)?;
        let container = wm.containers.get(&id)?;
        let floats = wm.is_floating_toplevel(id);
        let share = if floats {
            None
        } else if edges.left || edges.right {
            Some(container.width_fraction)
        } else {
            Some(container.height_fraction)
        };
        Some(Resize {
            space: self.space_of(container),
            rect: container.rect,
            edges,
            gap: if floats {
                0.0
            } else {
                wm.set_gaps_of(container.workspace).inner
            },
            share: share.filter(|s| *s > 0.0),
            held: held.is_some(),
            serial: wm.resize_command_seq,
        })
    }

    fn window_frame(
        &self,
        container: &Container,
        meta: &WindowMeta,
        mut style: StyleOverrides,
        floating: bool,
    ) -> Frame {
        let wm = self.wm;
        let bare = meta.border_none && style.min_border.is_none() && style.border_width.is_none();
        let kind = if container.fullscreen.is_fullscreen() {
            FrameKind::Fullscreen
        } else if bare {
            FrameKind::Bare
        } else if container.floating && meta.transient_for.is_some() {
            FrameKind::Dialog
        } else {
            FrameKind::Normal
        };
        let rule = if !floating && self.hidden_borders.get(&container.workspace) == Some(&true) {
            Some(0.0)
        } else {
            let floats = wm.floating_border_width.filter(|_| floating);
            meta.border_width.or(floats)
        };
        if !bare {
            style.border_width = style.border_width.or(rule);
        }
        style.blur = style.blur.or(meta.blur);
        // As in SwayFX: no gaps, no shadows between the tiles.
        let has_gaps = !wm.set_gaps_of(container.workspace).is_none();
        style.shadow = if floating || has_gaps {
            style.shadow.or(meta.shadows)
        } else {
            Some(false)
        };
        let fills_screen = !floating
            && wm.smart_corner_radius
            && wm.tiled_window_count(container.workspace) <= 1
            && wm.effective_workspace_gaps(container.workspace).is_none();
        let radius = if fills_screen {
            Some(0.0)
        } else {
            meta.corner_radius
        };
        style.corner_radius = style.corner_radius.or(radius);
        style.dim_inactive = style.dim_inactive.or(meta.dim_inactive);
        let see_through = (meta.opacity < 1.0).then_some(meta.opacity);
        style.opacity = style.opacity.or(see_through);
        let parts = PartSet::EMPTY.with(PartKind::Title).with(PartKind::Close);
        Frame {
            kind,
            label: wm.container_tab_label(container.id).0,
            parts: if floating && kind != FrameKind::Fullscreen {
                parts.with(PartKind::Edge)
            } else {
                parts
            },
            style,
        }
    }

    /// Tabbed and stacked containers with something in them, outer ones first.
    fn group_nodes(&self) -> Vec<NodeId> {
        let wm = self.wm;
        let on_spaces = wm
            .workspaces
            .values()
            .flat_map(|ws| std::iter::once(ws.root).chain(ws.floating.iter().copied()));
        let parked = wm
            .scratchpad
            .iter()
            .copied()
            .filter(|id| wm.is_scratchpad_hidden(*id));
        on_spaces
            .chain(parked)
            .flat_map(|top| wm.subtree(top))
            .filter(|id| group_kind(wm.layout_of(*id)).is_some() && !wm.children(*id).is_empty())
            .collect()
    }

    fn group(
        &self,
        id: NodeId,
        window_styles: &BTreeMap<WindowId, &StyleOverrides>,
    ) -> Option<Group> {
        let wm = self.wm;
        let container = wm.containers.get(&id)?;
        let kind = group_kind(container.layout_mode())?;
        let slots = if self.has_titles(container) {
            self.slots(container, window_styles)
        } else {
            Vec::new()
        };
        let outer = container.rect;
        let titles = slots.last().map_or(0.0, |s| s.rect.bottom() - outer.y);
        Some(Group {
            id: id.into(),
            space: self.space_of(container),
            outer,
            body: Rect::new(
                outer.x,
                outer.y + titles,
                outer.w,
                (outer.h - titles).max(0.0),
            ),
            shown: if self.titles_faded(container) {
                Shown::Hidden
            } else {
                self.shown(id)
            },
            in_fullscreen: wm.fullscreen_ancestor(id).is_some(),
            motion: Motion::Jump,
            frame: Frame {
                kind: if container.fullscreen.is_fullscreen() {
                    FrameKind::Fullscreen
                } else {
                    FrameKind::Normal
                },
                label: wm.container_tab_label(id).0,
                parts: PartSet::EMPTY.with(PartKind::Slot),
                style: StyleOverrides::default(),
            },
            kind,
            slots,
        })
    }

    /// A container that covers all outputs is drawn at rest whatever its workspace's transform
    /// says, but the look fades its titles with that transform. So they are not drawn while the
    /// transform fades out a workspace that is shown. One that is not shown is plainly hidden,
    /// and the look draws its titles as they are.
    fn titles_faded(&self, container: &Container) -> bool {
        let wm = self.wm;
        let ws = container.workspace;
        let covered_all = wm
            .global_fullscreen()
            .is_some_and(|id| wm.workspace_of(id) == Some(ws));
        covered_all
            && self.presented.get(&ws) == Some(&Presented::Transformed)
            && away_transform(wm, ws).is_some_and(|t| t.alpha <= 0.001)
    }

    /// `MasterStack` lays out windows without regard for the groups they are in, and has room for
    /// titles only in what floats or is fullscreen.
    fn has_titles(&self, container: &Container) -> bool {
        self.wm.is_floating(container.id)
            || self.wm.fullscreen_ancestor(container.id).is_some()
            || self
                .wm
                .workspaces
                .get(&container.workspace)
                .is_some_and(|ws| ws.layout_engine == LayoutEngineKind::ManualTree)
    }

    fn slots(
        &self,
        container: &Container,
        window_styles: &BTreeMap<WindowId, &StyleOverrides>,
    ) -> Vec<Slot> {
        let wm = self.wm;
        let id = container.id;
        let active = wm.active_child(id);
        // With focus on this container or one around it, its active slot shows that.
        let focus_around = wm
            .focused_node
            .is_some_and(|f| f == id || wm.has_ancestor(id, f));
        let focus_in = |child: NodeId| {
            wm.focused_node
                .is_some_and(|f| f == child || wm.has_ancestor(f, child))
        };
        let window_of = |node: NodeId| Some(wm.containers.get(&node)?.as_leaf()?.window);
        container
            .children()
            .iter()
            .filter_map(|&child| {
                let relative = wm.deco_rect_for_node(child)?;
                let window = wm.focus_inactive_window(child).and_then(window_of);
                let is_active = active == Some(child);
                Some(Slot {
                    item: window_of(child)
                        .map_or_else(|| ItemKey::Group(child.into()), ItemKey::Window),
                    window,
                    rect: Rect::new(
                        relative.x + container.rect.x,
                        relative.y + container.rect.y,
                        relative.w,
                        relative.h,
                    ),
                    label: wm.container_tab_label(child).0,
                    names: wm.most_private_in(child).or(window),
                    active: is_active,
                    focused: focus_in(child) || (focus_around && is_active),
                    urgent: wm.has_urgent(child),
                    style: window
                        .and_then(|w| window_styles.get(&w).copied().cloned())
                        .unwrap_or_default(),
                })
            })
            .collect()
    }

    /// The space of `container`'s workspace. A dialog of a container that covers all outputs is
    /// drawn above it even from a workspace that is not shown, so then it is in that container's
    /// space. It still moves with a transform of its own workspace.
    fn space_of(&self, container: &Container) -> Option<poise_desktop::SpaceId> {
        let wm = self.wm;
        if wm.is_scratchpad_hidden(container.id) {
            return None;
        }
        let ws = container.workspace;
        let plainly_away = !wm.is_workspace_shown(ws)
            && self
                .presented
                .get(&ws)
                .is_none_or(|p| *p == Presented::Plainly);
        let covering = wm
            .global_fullscreen()
            .filter(|_| plainly_away && wm.is_above_fullscreen(container.id))
            .and_then(|global| wm.workspace_of(global));
        let ws = covering.unwrap_or(container.workspace);
        // Floating and fullscreen windows stay where they are on the output while a strip under
        // them scrolls.
        let still = wm
            .workspaces
            .get(&ws)
            .is_some_and(|w| viewport_of(w).is_some())
            && (wm.is_floating(container.id)
                || std::iter::successors(Some(container.id), |n| wm.parent(*n)).any(|n| {
                    wm.containers
                        .get(&n)
                        .is_some_and(|c| c.fullscreen.is_fullscreen())
                }));
        Some(if still {
            super::still_space(ws)
        } else {
            ws.into()
        })
    }

    /// The output of `ws`, or where the user is when it has none.
    fn output_for(&self, ws: WorkspaceId) -> Option<OutputId> {
        let wm = self.wm;
        let exists = |o: &OutputId| wm.outputs.contains_key(o);
        wm.workspaces
            .get(&ws)
            .and_then(|w| w.output)
            .filter(exists)
            .or(wm.focused_output.filter(exists))
            .or_else(|| wm.outputs.keys().next().copied())
    }

    /// The same for windows and groups: in front in every group around it, and not covered.
    fn shown(&self, id: NodeId) -> Shown {
        let wm = self.wm;
        if wm.is_scratchpad_hidden(id) {
            return Shown::Hidden;
        }
        // The workspace itself stays focusable below what is fullscreen on it, and is covered.
        let root_covered = || {
            wm.is_workspace_root(id)
                && wm
                    .workspace_of(id)
                    .and_then(|ws| wm.fullscreen_on(ws))
                    .is_some_and(|f| f != id)
        };
        let covered =
            (wm.obstructing_fullscreen(id).is_some() && !wm.is_held_floating(id)) || root_covered();
        // Nothing outside of a fullscreen container matters to what is in it.
        let top = wm.fullscreen_ancestor(id);
        let in_front = std::iter::successors(Some(id), |n| wm.parent(*n))
            .take_while(|n| Some(*n) != top)
            .all(|n| {
                wm.parent(n).is_none_or(|p| {
                    group_kind(wm.layout_of(p)).is_none() || wm.active_child(p) == Some(n)
                })
            });
        match (in_front, covered) {
            (false, _) => Shown::Hidden,
            (true, true) => Shown::Covered,
            (true, false) => Shown::Normal,
        }
    }

    /// Layer of a window, low to high: peeking workspaces, tiles, what floats, fullscreen, and
    /// dialogs of what is fullscreen, and what the pointer carries. These are the heights that the
    /// reconciler draws at.
    fn height(&self, id: NodeId) -> i32 {
        let wm = self.wm;
        let carried = wm.tiled_drag().map(TiledDrag::window);
        let window = || wm.containers.get(&id)?.as_leaf().map(|m| m.window);
        if carried.is_some() && window() == carried {
            return 1000;
        }
        let presented = wm
            .workspace_of(id)
            .and_then(|ws| self.presented.get(&ws).copied())
            .unwrap_or(Presented::Plainly);
        let fullscreen = wm.fullscreen_ancestor(id).is_some();
        let floating = self.floating_index(id);
        let step = |band: usize, most: usize| {
            floating.map_or(0, |(index, len)| {
                (index * (band / len.max(1)).clamp(1, most)).min(band) as i32
            })
        };
        match presented {
            Presented::Peeking if fullscreen || floating.is_none() => -80,
            Presented::Peeking => -70 + step(55, 5),
            // Among the other workspaces of a switcher, and below the bar.
            Presented::Transformed if fullscreen => 10,
            _ if fullscreen => 500,
            // What the user moved last is above the other tiles and their titles.
            _ if floating.is_none() && wm.is_lifted(id) => 30,
            _ if floating.is_none() => 10,
            // Above what is fullscreen on any output it passes, and the dialogs of that.
            _ if wm.is_held_floating(id) => 700,
            _ if wm.is_above_fullscreen(id) => 510 + step(140, 10),
            _ => 100 + step(140, 10),
        }
    }

    fn floating_index(&self, id: NodeId) -> Option<(usize, usize)> {
        let wm = self.wm;
        let top = wm.toplevel(id);
        let container = wm.containers.get(&top).filter(|c| c.floating)?;
        let order = &wm.workspaces.get(&container.workspace)?.floating;
        let index = order.iter().position(|n| *n == top)?;
        Some((index, order.len()))
    }
}

/// Height of the titles of a group at height `group`: above its windows, and where several
/// floating containers share a band, below the next one.
const fn titles_height(group: i32) -> i32 {
    match group {
        100..500 | -70..-10 => group + 4,
        _ => group + 8,
    }
}

fn group_kind(layout: Option<LayoutMode>) -> Option<GroupKind> {
    match layout? {
        LayoutMode::Tabbed => Some(GroupKind::Tabs),
        LayoutMode::Stacked => Some(GroupKind::Stack),
        LayoutMode::SplitH | LayoutMode::SplitV => None,
    }
}
