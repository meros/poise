//! `resize grow|shrink|set`.

use poise_math::Rect;
use poise_shell::Edges;

use super::{CommandResult, Target};
use crate::command::{Amount, CommandError, ResizeEdge, Unit};
use crate::id::NodeId;
use crate::layout::Put;
use crate::state::WmState;
use crate::tree::{Container, LayoutMode};

/// No tiled container gets smaller than this.
const TILED_MIN: (f32, f32) = (100.0, 60.0);

const NO_ROOM: &str = "Cannot resize any further";

impl ResizeEdge {
    const fn is_horizontal(self) -> bool {
        matches!(self, Self::Width | Self::Left | Self::Right)
    }

    const fn layout(self) -> LayoutMode {
        if self.is_horizontal() {
            LayoutMode::SplitH
        } else {
            LayoutMode::SplitV
        }
    }
}

fn fraction_mut(c: &mut Container, horizontal: bool) -> &mut f32 {
    if horizontal {
        &mut c.width_fraction
    } else {
        &mut c.height_fraction
    }
}

impl WmState {
    fn resize_target(&self, target: Target) -> Result<NodeId, CommandError> {
        let id = target
            .container
            .ok_or_else(|| CommandError::invalid("Cannot resize nothing"))?;
        if !self.is_floating_toplevel(id) && self.is_scratchpad_hidden(id) {
            return Err(CommandError::failed(
                "Cannot resize a hidden scratchpad container",
            ));
        }
        Ok(id)
    }

    pub(super) fn resize(
        &mut self,
        target: Target,
        edge: ResizeEdge,
        amount: Amount,
        or: Option<Amount>,
    ) -> CommandResult {
        let id = self.resize_target(target)?;
        let pick = |order: [Unit; 3]| {
            order.into_iter().find_map(|unit| {
                [Some(amount), or]
                    .into_iter()
                    .flatten()
                    .find(|a| a.unit == unit)
            })
        };
        if self.is_floating_toplevel(id) {
            let amount = pick([Unit::Px, Unit::Default, Unit::Default]).ok_or_else(|| {
                CommandError::invalid("Floating containers cannot use ppt measurements")
            })?;
            return self.resize_floating(id, edge, amount.value);
        }
        let amount = pick([Unit::Ppt, Unit::Default, Unit::Px]).unwrap_or(amount);
        if let Some(result) = self.resize_in_layout(id, edge, |length| match amount.unit {
            Unit::Px => amount.value,
            Unit::Ppt | Unit::Default => length * amount.value / 100.0,
        }) {
            return result;
        }
        let px = match amount.unit {
            Unit::Px => amount.value,
            Unit::Ppt | Unit::Default => {
                (self.percent_base(id, edge.is_horizontal()) * amount.value / 100.0).trunc()
            }
        };
        if self.resize_tiled(id, edge, px) {
            Ok(())
        } else {
            Err(CommandError::invalid(NO_ROOM))
        }
    }

    /// Let the flat layout of its workspace resize the tiled `id`. `px` gets the length of the
    /// workspace along the edge's axis. `None`: the manual tree does it.
    fn resize_in_layout(
        &mut self,
        id: NodeId,
        edge: ResizeEdge,
        px: impl FnOnce(f32) -> f32,
    ) -> Option<CommandResult> {
        let area = self.workspace_area(self.workspace_of(id)?);
        let length = if edge.is_horizontal() { area.w } else { area.h };
        let (put, windows) = self.resize_flat(id, edge, px(length))?;
        Some(match put {
            Put::Same => Ok(()),
            Put::Edge => Err(CommandError::failed(NO_ROOM)),
            Put::Refused(why) => Err(CommandError::failed(why)),
            Put::Done => {
                self.resize_command_seq = self.resize_command_seq.wrapping_add(1);
                self.last_resize = Some((id, moved_edges(edge, true)));
                self.last_resized_windows = windows.into_iter().collect();
                Ok(())
            }
        })
    }

    /// The length that percentages are of: that of the nearest parent split along the axis.
    fn percent_base(&self, id: NodeId, horizontal: bool) -> f32 {
        let axis = if horizontal {
            LayoutMode::SplitH
        } else {
            LayoutMode::SplitV
        };
        let parent =
            std::iter::successors(self.parent_container(id), |n| self.parent_container(*n))
                .find(|n| self.layout_of(*n) == Some(axis));
        let rect = match parent.and_then(|p| self.containers.get(&p)) {
            Some(parent) => parent.rect,
            None => self
                .workspace_of(id)
                .map_or(Rect::ZERO, |ws| self.workspace_area(ws)),
        };
        if horizontal { rect.w } else { rect.h }
    }

    /// `id`, or the nearest parent, that has an edge with a sibling which `edge` can move.
    fn with_edge(&self, id: NodeId, edge: ResizeEdge) -> Option<NodeId> {
        let has_edge = |n: &NodeId| {
            let count = self.siblings(*n).len();
            let Some(at) = self.sibling_index(*n) else {
                return false;
            };
            let split = self.parent(*n).and_then(|p| self.layout_of(p)) == Some(edge.layout());
            split
                && count > 1
                && match edge {
                    ResizeEdge::Width | ResizeEdge::Height => true,
                    ResizeEdge::Left | ResizeEdge::Up => at > 0,
                    ResizeEdge::Right | ResizeEdge::Down => at + 1 < count,
                }
        };
        std::iter::successors(Some(id), |n| self.parent_container(*n)).find(has_edge)
    }

    /// The length that `id` and its siblings share, without the gaps between them.
    fn shared_length(&self, id: NodeId, horizontal: bool) -> Option<f32> {
        let parent = self.containers.get(&self.parent(id)?)?;
        let length = if horizontal {
            parent.rect.w
        } else {
            parent.rect.h
        };
        let gap = self.set_gaps_of(parent.workspace).inner;
        Some(length - gap * (self.siblings(id).len() - 1) as f32)
    }

    /// How long the tile of `id` is. Under something fullscreen that is not what is on screen.
    fn tile_length(&self, id: NodeId, edge: ResizeEdge) -> f32 {
        let horizontal = edge.is_horizontal();
        let along = |rect: Rect| if horizontal { rect.w } else { rect.h };
        let fullscreen = |n: NodeId| self.fullscreen_mode(n).is_fullscreen();
        if fullscreen(id)
            && let Some(rect) = self.flat_rect(id)
        {
            return along(rect);
        }
        // Up to the one that has the edge, all are equally long.
        if let Some(top) = self.with_edge(id, edge)
            && std::iter::successors(Some(id), |n| self.parent_container(*n))
                .take_while(|n| *n == top || self.has_ancestor(*n, top))
                .any(fullscreen)
            && let Some(c) = self.containers.get(&top)
            && let Some(shared) = self.shared_length(top, horizontal)
        {
            let fraction = if horizontal {
                c.width_fraction
            } else {
                c.height_fraction
            };
            return fraction * shared;
        }
        self.containers.get(&id).map_or(0.0, |c| along(c.rect))
    }

    /// Move the edge between `id`, or the nearest parent where there is one, and its siblings.
    /// Returns whether there was such an edge and room to move it.
    fn resize_tiled(&mut self, id: NodeId, edge: ResizeEdge, px: f32) -> bool {
        let horizontal = edge.is_horizontal();
        let Some(id) = self.with_edge(id, edge) else {
            return false;
        };
        let siblings = self.siblings(id).to_vec();
        let Some(at) = siblings.iter().position(|n| *n == id) else {
            return false;
        };
        let others: Vec<NodeId> = match edge {
            ResizeEdge::Width | ResizeEdge::Height => {
                siblings.iter().copied().filter(|n| *n != id).collect()
            }
            ResizeEdge::Left | ResizeEdge::Up => vec![siblings[at - 1]],
            ResizeEdge::Right | ResizeEdge::Down => vec![siblings[at + 1]],
        };
        let Some(total) = self.shared_length(id, horizontal) else {
            return false;
        };
        if total <= 0.0 || px == 0.0 {
            return false;
        }
        let min = if horizontal { TILED_MIN.0 } else { TILED_MIN.1 };
        let share = px / others.len() as f32;
        let room = |n: NodeId, change: f32| {
            self.containers.get(&n).is_some_and(|c| {
                let fraction = if horizontal {
                    c.width_fraction
                } else {
                    c.height_fraction
                };
                fraction * total + change >= min
            })
        };
        // Sway rounds the share of the siblings up before it checks their size.
        if !room(id, px) || others.iter().any(|n| !room(*n, -share.ceil())) {
            return false;
        }
        let mut affected_windows = Vec::new();
        for &n in &others {
            affected_windows.extend(self.windows_under(n));
            if let Some(c) = self.containers.get_mut(&n) {
                *fraction_mut(c, horizontal) -= share / total;
            }
        }
        affected_windows.extend(self.windows_under(id));
        if let Some(c) = self.containers.get_mut(&id) {
            *fraction_mut(c, horizontal) += px / total;
            let ws = c.workspace;
            self.mark_dirty(ws);
        }
        self.resize_command_seq = self.resize_command_seq.wrapping_add(1);
        self.last_resize = Some((id, moved_edges(edge, at + 1 < siblings.len())));
        self.last_resized_windows = affected_windows.into_iter().collect();
        true
    }

    fn resize_floating(&mut self, id: NodeId, edge: ResizeEdge, px: f32) -> CommandResult {
        let rect = self.floating_place(id);
        let (min, max) = self.floating_limits();
        let (mut dw, mut dh) = (0.0, 0.0);
        if edge.is_horizontal() {
            dw = (rect.w + px).max(min.0).min(max.0) - rect.w;
        } else {
            dh = (rect.h + px).max(min.1).min(max.1) - rect.h;
        }
        if dw == 0.0 && dh == 0.0 {
            return Err(CommandError::invalid(NO_ROOM));
        }
        let (dx, dy) = match edge {
            ResizeEdge::Width => (-dw / 2.0, 0.0),
            ResizeEdge::Height => (0.0, -dh / 2.0),
            ResizeEdge::Left => (-dw, 0.0),
            ResizeEdge::Up => (0.0, -dh),
            ResizeEdge::Right | ResizeEdge::Down => (0.0, 0.0),
        };
        self.set_floating_outer(
            id,
            Rect::new(rect.x + dx, rect.y + dy, rect.w + dw, rect.h + dh),
        );
        self.resize_command_seq = self.resize_command_seq.wrapping_add(1);
        self.last_resize = Some((id, moved_edges(edge, true)));
        self.last_resized_windows = self.windows_under(id).into_iter().collect();
        Ok(())
    }

    pub(super) fn resize_set(
        &mut self,
        target: Target,
        width: Option<Amount>,
        height: Option<Amount>,
    ) -> CommandResult {
        let id = self.resize_target(target)?;
        if self.is_floating_toplevel(id) {
            let area = self.workspace_area(target.workspace);
            let hidden = self.is_scratchpad_hidden(id);
            let resolve = |amount: Option<Amount>, now: f32, length: f32, min: f32, max: f32| {
                let px = match amount {
                    None => return Ok(now),
                    Some(Amount {
                        unit: Unit::Ppt, ..
                    }) if hidden => {
                        return Err(CommandError::failed(
                            "Cannot resize a hidden scratchpad container by ppt",
                        ));
                    }
                    Some(Amount {
                        value,
                        unit: Unit::Ppt,
                    }) => length * value / 100.0,
                    Some(Amount { value, .. }) => value,
                };
                Ok(px.max(min).min(max))
            };
            let rect = self.floating_place(id);
            let (min, max) = self.floating_limits();
            let w = resolve(width, rect.w, area.w, min.0, max.0)?;
            let h = resolve(height, rect.h, area.h, min.1, max.1)?;
            self.set_floating_outer(
                id,
                Rect::new(
                    rect.x - (w - rect.w) / 2.0,
                    rect.y - (h - rect.h) / 2.0,
                    w,
                    h,
                ),
            );
            return Ok(());
        }
        // One size that is not possible does not undo the other one.
        let mut possible = false;
        for (amount, edge) in [(width, ResizeEdge::Width), (height, ResizeEdge::Height)] {
            let Some(amount) = amount else {
                continue;
            };
            let horizontal = edge.is_horizontal();
            let now = self.tile_length(id, edge);
            if let Some(result) = self.resize_in_layout(id, edge, |length| {
                let wanted = match amount.unit {
                    Unit::Px => amount.value,
                    Unit::Ppt | Unit::Default => length * amount.value / 100.0,
                };
                wanted - now
            }) {
                result?;
                possible = true;
                continue;
            }
            let wanted = match amount.unit {
                Unit::Px => amount.value,
                Unit::Ppt | Unit::Default => {
                    self.percent_base(id, horizontal) * amount.value / 100.0
                }
            };
            let change = wanted - now;
            possible |= change.abs() < 0.5 || self.resize_tiled(id, edge, change);
        }
        if possible {
            Ok(())
        } else {
            Err(CommandError::failed(NO_ROOM))
        }
    }
}

/// The edge that a resize by `edge` moves. A width or a height moves edges on both sides: the
/// far one stands for them, or the near one when there is nothing after the container (`more`).
fn moved_edges(edge: ResizeEdge, more: bool) -> Edges {
    let mut edges = Edges::NONE;
    match edge {
        ResizeEdge::Left => edges.left = true,
        ResizeEdge::Right => edges.right = true,
        ResizeEdge::Up => edges.top = true,
        ResizeEdge::Down => edges.bottom = true,
        ResizeEdge::Width if more => edges.right = true,
        ResizeEdge::Width => edges.left = true,
        ResizeEdge::Height if more => edges.bottom = true,
        ResizeEdge::Height => edges.top = true,
    }
    edges
}
