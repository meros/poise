//! The retro look behind the common [`Look`] interface that the backend holds.

use std::any::Any;
use std::collections::BTreeMap;

use poise_desktop::{
    Desktop, Look, LookMetrics, Motion, Panels, PartAt, PickMark, Shown, Space, Surroundings, View,
};
use poise_math::{Point, Srgba};
use poise_scene::{SceneGraph, SceneNodeId, SurfaceId};
use poise_shell::World;
use poise_types::{Material, OutputId, PartStyle, StyledPart, WindowId};

use crate::draw::PANELS_Z;
use crate::theme::Rgb;
use crate::{Input, OutputInfo, RetroLook, Target};

impl RetroLook {
    /// Panels stay where they are while spaces move, below what is fullscreen in one of them. Here
    /// nothing fades: they are away while such spaces cover all of the output.
    fn step_over_panels(&mut self, desktop: &Desktop, world: &World) {
        self.over.step(desktop, world, |space| {
            let shows = space.view.is_visible();
            shows.then(|| (space.camera(), Some(space.clip)))
        });
        self.moving.clear();
        let is_full = |s: &&Space| {
            let mut windows = desktop.placements();
            windows.any(|p| p.space == Some(s.id) && p.in_fullscreen && p.shown == Shown::Normal)
        };
        let at_rest = |s: &Space| s.picture.is_none() && s.view.same_place(&View::REST);
        for space in desktop.spaces.iter().filter(is_full) {
            // In its place it hides the panels as always.
            if !space.view.is_visible() || at_rest(space) && space.view.motion != Motion::Follow {
                continue;
            }
            for (id, output) in world.outputs() {
                let under = |opacity| Panels::Under {
                    z: PANELS_Z,
                    opacity,
                };
                if self.over.on(id).next().is_some() {
                    let covered = self.over.cover(id, output.rect);
                    self.moving
                        .insert(id, under(if covered { 0.0 } else { 1.0 }));
                } else if space.picture.is_some() && space.output == Some(id) {
                    self.moving.insert(id, Panels::Above);
                }
            }
        }
    }
}

impl Look for RetroLook {
    /// The look's own: a panel's style (`poise_style`) would make another look of it.
    fn mark(&self) -> PickMark {
        let c = self.theme.active;
        PickMark {
            color: Srgba::from_u8(c.0, c.1, c.2, 255).to_linear(),
            width: 3.0,
            gap: 2.0,
            radius: 0.0,
        }
    }

    fn style(&self, part: StyledPart) -> PartStyle {
        let theme = &self.theme;
        let srgb = |c: Rgb| Srgba::from_u8(c.0, c.1, c.2, 255);
        let (ink, paper) = (srgb(theme.ink), srgb(theme.paper));
        let share = |a: f32| Srgba { a, ..ink };
        let is_button = matches!(part, StyledPart::PinButton { .. });
        PartStyle {
            text: ink,
            text_soft: ink,
            fill: match part {
                StyledPart::PinButton { hover } => share(if hover { 0.09 } else { 0.03 }),
                _ => paper,
            },
            tinted: false,
            line: match part {
                StyledPart::Request => srgb(theme.urgent),
                StyledPart::Welcome => ink,
                _ => srgb(theme.line),
            },
            line_width: match part {
                StyledPart::Request => 2.0,
                _ if is_button => 0.0,
                _ => 1.0,
            },
            danger: srgb(theme.line),
            warning: srgb(theme.urgent),
            radius: 0.0,
            padding: match part {
                StyledPart::Pin | StyledPart::PinButton { .. } => 8.0,
                _ => 14.0,
            },
            shadow: false,
            material: Material::Plain,
            font: theme.font.clone(),
            font_size: theme.font_size,
            weight: theme.font.weight,
            strong: 700,
        }
    }

    fn output_metrics(
        &mut self,
        scales: &BTreeMap<OutputId, f32>,
    ) -> &BTreeMap<OutputId, LookMetrics> {
        if self.scales != *scales {
            self.scales.clone_from(scales);
            self.by_output = scales.iter().map(|(&o, &s)| (o, self.metrics(s))).collect();
        }
        &self.by_output
    }

    fn metrics_of(&self, output: Option<OutputId>) -> &LookMetrics {
        output
            .and_then(|o| self.by_output.get(&o))
            .unwrap_or(&self.base)
    }

    fn draw(
        &mut self,
        desktop: &Desktop,
        world: &World,
        around: &Surroundings<'_>,
        scene: &mut SceneGraph,
        _now_ms: u64,
    ) {
        let held = self.hold.apply(desktop, around.held);
        let desktop = held.as_ref().unwrap_or(desktop);
        let outputs: Vec<OutputInfo> = world
            .outputs()
            .map(|(id, o)| OutputInfo {
                id,
                rect: o.rect,
                scale: self.scales.get(&id).copied().unwrap_or(1.0),
            })
            .collect();
        self.step_over_panels(desktop, world);
        let over = std::mem::take(&mut self.over);
        // At rest nothing is above anything: the menu of a fullscreen window is on top of it.
        let moves = !self.moving.is_empty();
        let surfaces = std::mem::take(&mut self.surfaces);
        let menu = self.menu.take();
        let surface = |w: WindowId| surfaces.get(&w).copied();
        let input = Input {
            desktop,
            outputs: &outputs,
            surface: &surface,
            menu: menu.as_ref(),
            shell_menu: self.shell_menu,
            above: &|space| moves && over.contains(space),
        };
        self.scene(&input, scene);
        self.hold.drawn(desktop);
        self.over = over;
        self.surfaces = surfaces;
        self.menu = menu;
    }

    fn clear(&mut self, scene: &mut SceneGraph) {
        Self::clear(self, scene);
    }

    fn panels(&self, output: OutputId) -> Option<Panels> {
        let waits = self.hold.panels(output);
        waits.or_else(|| self.moving.get(&output).copied())
    }

    fn bind_surface(&mut self, window: WindowId, surface: SurfaceId) {
        self.surfaces.insert(window, surface);
    }

    fn unbind_surface(&mut self, window: WindowId) {
        self.surfaces.remove(&window);
    }

    fn surface_for_window(&self, window: WindowId) -> Option<SurfaceId> {
        self.surfaces.get(&window).copied()
    }

    fn anchor_node(&self, window: WindowId) -> Option<SceneNodeId> {
        self.synced.surface_node(window)
    }

    fn part_at(&self, scene: &SceneGraph, point: Point) -> Option<PartAt> {
        match self.hit_at(scene, point)? {
            Target::Part { item, part } => Some(PartAt { item, part }),
            _ => None,
        }
    }

    fn as_any(&self) -> &dyn Any {
        self
    }

    fn as_any_mut(&mut self) -> &mut dyn Any {
        self
    }
}
