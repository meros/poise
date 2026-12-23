//! The live overview (M3b): every window of the shown workspaces in an Exposé grid, live, drawn
//! smaller by the look and never told so.
//!
//! The overview is the shell changing `view` on placements before the look runs
//! (`docs/ENGINE_AND_SHELL.md`, contract 2). It is a composition mode: [`OverviewMode`] holds how
//! far it is open (`progress`, 0 closed to 1 open) and how that changes ([`Motion::Follow`] while
//! fingers hold it, [`Motion::Settle`] after). [`apply`] turns a WM's desktop into the one the
//! look draws. Clients get no configure and no new scale: `content`, `plan` and the desktop the
//! engine reads stay the WM's.
//!
//! A swipe sets `progress` from the fingers' travel. On release the shell measures the fingers'
//! speed over the last 100 ms and opens when `progress + speed * FLICK_TAU_S` passes one half, so
//! a short flick opens it and a slow, short drag does not. The look turns `Follow` into jumps the
//! scene measures, and the settle that follows starts at that speed: the windows keep the
//! fingers' speed into their place.

use std::collections::VecDeque;
use std::sync::atomic::{AtomicU64, Ordering};

use poise_config::{InputAction, Keymap};
use poise_desktop::{Desktop, Halo, Item, Motion, Shown, SpaceId, View};
use poise_input::hit_test;
use poise_math::{Oklch, Point, Rect};
use poise_scene::{SceneGraph, SceneOverride};
use poise_types::{OutputId, WindowId};
use poise_wm::{WmCommand, WmState};

use crate::mode::{CompositionMode, InputEvent, ModeOutcome, PointerButton, Surfaces};

/// Finger travel, in logical pixels, from closed to open.
pub const SWIPE_DISTANCE: f32 = 300.0;
/// How far ahead a release looks at the fingers' speed, in seconds.
pub const FLICK_TAU_S: f32 = 0.2;
/// The fingers' speed is measured over this long before the release.
const VELOCITY_WINDOW_MS: u32 = 100;
/// Held still this long before the release, the fingers had no speed.
const STILL_MS: u32 = 50;
/// Space kept free around the grid, and between its cells.
const MARGIN: f32 = 48.0;
const GAP: f32 = 24.0;

/// Each overview gets its own number, so that one opened right after another closed draws anew.
static EPOCH: AtomicU64 = AtomicU64::new(1);

/// The fingers on an overview swipe.
#[derive(Debug, Clone)]
struct Held {
    /// `progress` when the fingers went down.
    start: f32,
    /// Upward travel since then, in logical pixels.
    travel: f32,
    /// `(time, progress)` of the last updates, oldest first.
    samples: VecDeque<(u32, f32)>,
}

/// The overview as a mode: how far it is open, the window under the pointer or chosen with the
/// arrow keys, and the grid as last drawn.
#[derive(Debug, Clone)]
pub struct OverviewMode {
    /// 0 closed, 1 open. While held, where the fingers have it; after, where it settles to.
    pub progress: f32,
    /// `Follow` while the fingers hold it, `Settle` when it finds its place.
    pub motion: Motion,
    held: Option<Held>,
    /// The highlighted window: under the pointer, or chosen with the arrow keys.
    pub hovered: Option<WindowId>,
    /// The windows in the grid, in reading order, as [`apply`] last laid them out.
    pub tiles: Vec<WindowId>,
    epoch: u64,
}

impl Default for OverviewMode {
    /// Opened by a key: settles open.
    fn default() -> Self {
        Self {
            progress: 1.0,
            motion: Motion::Settle,
            held: None,
            hovered: None,
            tiles: Vec::new(),
            epoch: EPOCH.fetch_add(1, Ordering::Relaxed),
        }
    }
}

/// What the drawn overview depends on: its number, its progress, its motion, the hovered window.
pub type OverviewKey = (u64, u32, Motion, Option<WindowId>);

/// What a release did with the overview.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Released {
    Open,
    Closed,
}

impl OverviewMode {
    /// Opened by fingers that hold it, from closed.
    #[must_use]
    pub fn held(time_ms: u32) -> Self {
        let mut mode = Self {
            progress: 0.0,
            ..Self::default()
        };
        mode.hold(time_ms);
        mode
    }

    /// Fingers take hold of it where it is.
    pub fn hold(&mut self, time_ms: u32) {
        self.held = Some(Held {
            start: self.progress,
            travel: 0.0,
            samples: VecDeque::from([(time_ms, self.progress)]),
        });
        self.motion = Motion::Follow;
    }

    #[must_use]
    pub fn is_held(&self) -> bool {
        self.held.is_some()
    }

    /// The fingers moved by `dy` (down is positive): up opens, down closes.
    pub fn follow(&mut self, dy: f32, time_ms: u32) {
        let Some(held) = self.held.as_mut() else {
            return;
        };
        held.travel -= dy;
        self.progress = (held.start + held.travel / SWIPE_DISTANCE).clamp(0.0, 1.0);
        held.samples.push_back((time_ms, self.progress));
        while held
            .samples
            .front()
            .is_some_and(|&(t, _)| time_ms.saturating_sub(t) > VELOCITY_WINDOW_MS)
            && held.samples.len() > 2
        {
            held.samples.pop_front();
        }
    }

    /// How fast the fingers moved it at `time_ms`, in progress per second.
    #[must_use]
    pub fn velocity(&self, time_ms: u32) -> f32 {
        let Some(held) = &self.held else {
            return 0.0;
        };
        let (Some(&(t1, p1)), Some(&(t0, p0))) = (held.samples.back(), held.samples.front()) else {
            return 0.0;
        };
        if time_ms.saturating_sub(t1) >= STILL_MS || t1 <= t0 {
            return 0.0;
        }
        (p1 - p0) / ((t1 - t0) as f32 / 1000.0)
    }

    /// The fingers let go. A cancelled swipe goes back to where it started; otherwise the
    /// position and the speed decide.
    pub fn release(&mut self, cancelled: bool, time_ms: u32) -> Released {
        let start = self.held.as_ref().map_or(self.progress, |h| h.start);
        let ahead = if cancelled {
            start
        } else {
            self.progress + self.velocity(time_ms) * FLICK_TAU_S
        };
        self.held = None;
        self.motion = Motion::Settle;
        if ahead >= 0.5 {
            self.progress = 1.0;
            Released::Open
        } else {
            self.progress = 0.0;
            Released::Closed
        }
    }

    /// What the drawn desktop depends on besides the WM's desktop: when it changes, the look
    /// draws again.
    #[must_use]
    pub fn key(&self) -> OverviewKey {
        (
            self.epoch,
            self.progress.to_bits(),
            self.motion,
            self.hovered,
        )
    }

    fn step(&mut self, forward: bool) {
        if self.tiles.is_empty() {
            return;
        }
        let n = self.tiles.len();
        let at = self
            .hovered
            .and_then(|w| self.tiles.iter().position(|&t| t == w));
        let next = match (at, forward) {
            (Some(i), true) => (i + 1) % n,
            (Some(i), false) => (i + n - 1) % n,
            (None, true) => 0,
            (None, false) => n - 1,
        };
        self.hovered = Some(self.tiles[next]);
    }

    /// The window to focus on Return: the highlighted one, else the first of the grid.
    fn chosen(&self) -> Option<WindowId> {
        self.hovered.or_else(|| self.tiles.first().copied())
    }
}

/// The overview window under `pos` in the scene as last drawn. The one place where the overview
/// hits; with contract 1's hit tags it reads `HitTag::Shell(n)` instead (step 8).
#[must_use]
pub fn overview_hit(tiles: &[WindowId], scene: &SceneGraph, pos: Point) -> Option<WindowId> {
    hit_test(scene, pos)
        .and_then(|h| h.window_id)
        .filter(|w| tiles.contains(w))
}

impl CompositionMode for OverviewMode {
    fn name(&self) -> &'static str {
        "overview"
    }

    fn as_overview(&self) -> Option<&OverviewMode> {
        Some(self)
    }

    fn as_overview_mut(&mut self) -> Option<&mut OverviewMode> {
        Some(self)
    }

    fn handle_event(
        &mut self,
        event: &InputEvent,
        _wm: &WmState,
        scene: &SceneGraph,
        keymap: &Keymap,
    ) -> ModeOutcome {
        match event {
            InputEvent::PointerMotion { pos } => {
                if let Some(w) = overview_hit(&self.tiles, scene, *pos) {
                    self.hovered = Some(w);
                } else if !self.is_held() {
                    self.hovered = None;
                }
                ModeOutcome::Consumed
            }
            InputEvent::PointerButton {
                pos,
                button: PointerButton::Left,
                pressed: true,
            } => ModeOutcome::Pop {
                commit: overview_hit(&self.tiles, scene, *pos).map(WmCommand::FocusWindow),
            },
            InputEvent::Key {
                modifiers,
                key,
                pressed: true,
            } => {
                if matches!(
                    keymap.lookup(*modifiers, key),
                    Some(InputAction::ToggleOverview)
                ) || key.eq_ignore_ascii_case("escape")
                {
                    return ModeOutcome::Pop { commit: None };
                }
                if key.eq_ignore_ascii_case("return") || key.eq_ignore_ascii_case("kp_enter") {
                    return ModeOutcome::Pop {
                        commit: self.chosen().map(WmCommand::FocusWindow),
                    };
                }
                match key.to_ascii_lowercase().as_str() {
                    "h" | "left" | "k" | "up" => self.step(false),
                    "l" | "right" | "j" | "down" | "tab" => self.step(true),
                    _ => {}
                }
                ModeOutcome::Consumed
            }
            _ => ModeOutcome::Consumed,
        }
    }

    /// The overview draws through the desktop ([`apply`]), not through scene overrides.
    fn scene_overrides(
        &self,
        _wm: &WmState,
        _surfaces: Surfaces<'_>,
        _output_rect: Rect,
    ) -> Vec<SceneOverride> {
        Vec::new()
    }
}

/// Where one window goes in the open overview.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct Tile {
    pub window: WindowId,
    /// The view inside the window's space that puts it in its cell.
    pub view: View,
    /// The cell on screen.
    pub cell: Rect,
}

/// A window of one output's grid: its layout rect and its space.
type Member = (WindowId, Rect, SpaceId);

/// The grid of the open overview: every window that is on screen, or would be if its strip were
/// scrolled to it, of the spaces shown on an output, in a grid on that output. Reading order:
/// rows by height, then left to right, as they were.
#[must_use]
pub fn tiles(desktop: &Desktop, output_rect: impl Fn(OutputId) -> Option<Rect>) -> Vec<Tile> {
    // Per output, the windows with their space.
    let mut per_output: Vec<(OutputId, Rect, Vec<Member>)> = Vec::new();
    for item in &desktop.items {
        let Item::Window(p) = item else { continue };
        let Some(space_id) = p.space else { continue };
        if p.shown != Shown::Normal || !desktop.is_visible(item) {
            continue;
        }
        let Some(space) = desktop.space(space_id) else {
            continue;
        };
        let Some(output) = space.output else { continue };
        let Some(rect) = output_rect(output) else {
            continue;
        };
        if p.outer.w < 1.0 || p.outer.h < 1.0 {
            continue;
        }
        let at = if let Some(at) = per_output.iter().position(|(o, ..)| *o == output) {
            at
        } else {
            per_output.push((output, rect, Vec::new()));
            per_output.len() - 1
        };
        per_output[at].2.push((p.window, p.outer, space_id));
    }

    let mut out = Vec::new();
    for (_, rect, mut windows) in per_output {
        let on_screen = |outer: Rect, space: SpaceId| on_screen(desktop, space, outer);
        let area = Rect::new(
            rect.x + MARGIN,
            rect.y + MARGIN,
            (rect.w - 2.0 * MARGIN).max(1.0),
            (rect.h - 2.0 * MARGIN).max(1.0),
        );
        let n = windows.len();
        let (cols, rows) = best_grid(area, windows.iter().map(|w| w.1), n);
        // Reading order: rows by the top of the window as drawn, then by its left edge.
        windows.sort_by(|a, b| {
            let (ra, rb) = (on_screen(a.1, a.2), on_screen(b.1, b.2));
            ra.center()
                .y
                .total_cmp(&rb.center().y)
                .then(ra.center().x.total_cmp(&rb.center().x))
        });
        let mut rows_of: Vec<Vec<(WindowId, Rect, SpaceId)>> = windows
            .chunks(cols)
            .map(<[(WindowId, Rect, SpaceId)]>::to_vec)
            .collect();
        for row in &mut rows_of {
            row.sort_by(|a, b| {
                on_screen(a.1, a.2)
                    .center()
                    .x
                    .total_cmp(&on_screen(b.1, b.2).center().x)
            });
        }
        let cell_w = (area.w - GAP * (cols as f32 - 1.0)) / cols as f32;
        let cell_h = (area.h - GAP * (rows as f32 - 1.0)) / rows as f32;
        for (r, row) in rows_of.iter().enumerate() {
            // A short last row is centred.
            let row_w = row.len() as f32 * cell_w + (row.len() as f32 - 1.0) * GAP;
            let x0 = area.x + (area.w - row_w) / 2.0;
            for (c, &(window, outer, space)) in row.iter().enumerate() {
                let cell = Rect::new(
                    x0 + c as f32 * (cell_w + GAP),
                    area.y + r as f32 * (cell_h + GAP),
                    cell_w,
                    cell_h,
                );
                out.push(Tile {
                    window,
                    view: view_into(desktop, space, outer, cell),
                    cell,
                });
            }
        }
    }
    out
}

/// The column and row count that shows the windows largest.
fn best_grid(area: Rect, outers: impl Iterator<Item = Rect> + Clone, n: usize) -> (usize, usize) {
    let mut best = (1, n.max(1));
    let mut best_area = -1.0f32;
    for cols in 1..=n.max(1) {
        let rows = n.div_ceil(cols).max(1);
        let cw = (area.w - GAP * (cols as f32 - 1.0)) / cols as f32;
        let ch = (area.h - GAP * (rows as f32 - 1.0)) / rows as f32;
        if cw <= 0.0 || ch <= 0.0 {
            continue;
        }
        let shown: f32 = outers
            .clone()
            .map(|o| {
                let k = (cw / o.w).min(ch / o.h).min(1.0);
                o.w * o.h * k * k
            })
            .sum();
        if shown > best_area + 0.5 {
            best_area = shown;
            best = (cols, rows);
        }
    }
    best
}

/// Where `outer` of a window in `space` is on screen, with the space's view.
fn on_screen(desktop: &Desktop, space: SpaceId, outer: Rect) -> Rect {
    let Some(s) = desktop.space(space) else {
        return outer;
    };
    let v = s.view;
    let x = s.pivot.x + (outer.x - s.pivot.x) * v.scale + v.offset.x;
    let y = s.pivot.y + (outer.y - s.pivot.y) * v.scale + v.offset.y;
    Rect::new(x, y, outer.w * v.scale, outer.h * v.scale)
}

/// The view, inside the window's space, that draws `outer` centred in `cell`, as large as it
/// fits and never larger than it is.
fn view_into(desktop: &Desktop, space: SpaceId, outer: Rect, cell: Rect) -> View {
    let (pivot, sv) = desktop
        .space(space)
        .map_or((Point::ZERO, View::REST), |s| (s.pivot, s.view));
    let space_scale = if sv.scale > 0.0 { sv.scale } else { 1.0 };
    let k = (cell.w / outer.w).min(cell.h / outer.h).min(1.0);
    let c = cell.center();
    // The cell's centre in the space's own coordinates.
    let local = Point::new(
        pivot.x + (c.x - sv.offset.x - pivot.x) / space_scale,
        pivot.y + (c.y - sv.offset.y - pivot.y) / space_scale,
    );
    let center = outer.center();
    View {
        offset: Point::new(local.x - center.x, local.y - center.y),
        scale: k / space_scale,
        opacity: 1.0,
        motion: Motion::Settle,
    }
}

fn lerp(a: f32, b: f32, t: f32) -> f32 {
    a + (b - a) * t
}

/// The highlight of the window under the pointer.
const HOVER: Oklch = Oklch::new(0.78, 0.16, 235.0, 1.0);

/// The desktop the look draws while the overview is up: `desktop` with every tile's view moved
/// `mode.progress` of the way into its cell, the titles of groups on those spaces hidden (they
/// cannot follow single windows), and the hovered window highlighted. Fills `mode.tiles`.
/// Nothing the engine reads changes: `outer`, `content` and `plan` are the WM's.
pub fn apply(
    desktop: &mut Desktop,
    mode: &mut OverviewMode,
    output_rect: impl Fn(OutputId) -> Option<Rect>,
) {
    let tiles = tiles(desktop, output_rect);
    mode.tiles = tiles.iter().map(|t| t.window).collect();
    if mode.hovered.is_some_and(|h| !mode.tiles.contains(&h)) {
        mode.hovered = None;
    }
    let t = mode.progress.clamp(0.0, 1.0);
    let mut spaces: Vec<SpaceId> = Vec::new();
    for item in &mut desktop.items {
        let Item::Window(p) = item else { continue };
        let Some(tile) = tiles.iter().find(|t| t.window == p.window) else {
            continue;
        };
        if let Some(s) = p.space
            && !spaces.contains(&s)
        {
            spaces.push(s);
        }
        let from = p.view.unwrap_or(View::REST);
        p.view = Some(View {
            offset: Point::new(
                lerp(from.offset.x, tile.view.offset.x, t),
                lerp(from.offset.y, tile.view.offset.y, t),
            ),
            scale: lerp(from.scale, tile.view.scale, t),
            opacity: lerp(from.opacity, 1.0, t),
            motion: mode.motion,
        });
        if mode.hovered == Some(p.window) {
            p.frame.style.chosen = true;
            p.frame.style.accent = Some(HOVER);
            p.frame.style.halo = Some(Halo {
                color: HOVER,
                expand: 12.0,
                opacity: 0.6,
                rim: None,
            });
        }
    }
    for item in &mut desktop.items {
        if let Item::Group(g) = item
            && g.space.is_some_and(|s| spaces.contains(&s))
        {
            g.shown = Shown::Hidden;
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use poise_desktop::{Frame, Placement, Space};
    use poise_shell::WindowPlan;

    fn placement(id: u64, outer: Rect) -> Item {
        Item::Window(Placement {
            window: WindowId(id),
            space: Some(SpaceId(1)),
            group: None,
            outer,
            content: outer,
            shown: Shown::Normal,
            in_fullscreen: false,
            view: None,
            motion: Motion::Jump,
            in_focus: false,
            focused_inactive: false,
            resting_focus: false,
            opens_at: None,
            sticky: false,
            scratchpad: false,
            urgent: false,
            lifted: false,
            plan: WindowPlan {
                size: poise_shell::SizeRule::Exact(poise_math::Size::new(outer.w, outer.h)),
                output: Some(OutputId(1)),
                states: poise_shell::WindowStates::default(),
                decoration: poise_shell::Decoration::Server,
                live: true,
                serial: 0,
                frame: Rect::default(),
            },
            frame: Frame {
                kind: poise_desktop::FrameKind::Normal,
                label: String::new(),
                parts: poise_desktop::PartSet::default(),
                style: poise_desktop::StyleOverrides::default(),
            },
        })
    }

    fn desktop(windows: &[Rect]) -> Desktop {
        Desktop {
            spaces: vec![Space {
                id: SpaceId(1),
                output: Some(OutputId(1)),
                clip: Rect::new(0.0, 0.0, 1280.0, 720.0),
                pivot: Point::new(640.0, 360.0),
                view: View::REST,
                enter_from: None,
            }],
            items: windows
                .iter()
                .enumerate()
                .map(|(i, r)| placement(i as u64 + 1, *r))
                .collect(),
            ..Desktop::default()
        }
    }

    const OUT: Rect = Rect::new(0.0, 0.0, 1280.0, 720.0);

    fn drawn(desktop: &Desktop, w: u64) -> Rect {
        let p = desktop.placement(WindowId(w)).unwrap();
        let v = p.view.unwrap_or(View::REST);
        let c = p.outer.center();
        let (w, h) = (p.outer.w * v.scale, p.outer.h * v.scale);
        Rect::new(c.x + v.offset.x - w / 2.0, c.y + v.offset.y - h / 2.0, w, h)
    }

    #[test]
    fn open_tiles_do_not_overlap_and_fit_the_output() {
        let mut d = desktop(&[
            Rect::new(0.0, 0.0, 640.0, 720.0),
            Rect::new(640.0, 0.0, 640.0, 360.0),
            Rect::new(640.0, 360.0, 640.0, 360.0),
            Rect::new(100.0, 100.0, 900.0, 500.0),
        ]);
        let mut mode = OverviewMode::default();
        apply(&mut d, &mut mode, |_| Some(OUT));
        assert_eq!(mode.tiles.len(), 4);
        let rects: Vec<Rect> = (1..=4).map(|w| drawn(&d, w)).collect();
        for (i, a) in rects.iter().enumerate() {
            assert!(
                a.x >= OUT.x && a.y >= OUT.y && a.right() <= OUT.right() + 0.01,
                "{a:?}"
            );
            assert!(a.bottom() <= OUT.bottom() + 0.01, "{a:?}");
            for b in &rects[i + 1..] {
                assert!(
                    a.intersection(*b).is_none_or(|r| r.w * r.h < 0.01),
                    "{a:?} {b:?}"
                );
            }
        }
        // Never larger than the window is.
        for w in 1..=4 {
            assert!(d.placement(WindowId(w)).unwrap().view.unwrap().scale <= 1.0);
        }
    }

    #[test]
    fn progress_moves_views_part_of_the_way() {
        let base = desktop(&[
            Rect::new(0.0, 0.0, 640.0, 720.0),
            Rect::new(640.0, 0.0, 640.0, 720.0),
        ]);
        let mut open = base.clone();
        apply(&mut open, &mut OverviewMode::default(), |_| Some(OUT));
        let mut half = base.clone();
        let mut mode = OverviewMode::held(0);
        mode.follow(-SWIPE_DISTANCE / 2.0, 10);
        assert!((mode.progress - 0.5).abs() < 1e-6);
        apply(&mut half, &mut mode, |_| Some(OUT));
        let o = open.placement(WindowId(1)).unwrap().view.unwrap();
        let h = half.placement(WindowId(1)).unwrap().view.unwrap();
        assert!((h.scale - (1.0 + o.scale) / 2.0).abs() < 1e-5);
        assert!((h.offset.x - o.offset.x / 2.0).abs() < 1e-3);
        assert_eq!(h.motion, Motion::Follow);
        assert_eq!(o.motion, Motion::Settle);
    }

    #[test]
    fn a_flick_opens_and_a_slow_short_drag_does_not() {
        // 90 px in 40 ms: 0.3 of the way, fast.
        let mut flick = OverviewMode::held(0);
        for i in 1..=4 {
            flick.follow(-22.5, i * 10);
        }
        assert!(flick.progress < 0.5);
        assert_eq!(flick.release(false, 45), Released::Open);
        assert_eq!(flick.progress, 1.0);

        // The same travel, then held still before the release: no speed.
        let mut slow = OverviewMode::held(0);
        for i in 1..=4 {
            slow.follow(-22.5, i * 10);
        }
        assert_eq!(slow.release(false, 200), Released::Closed);

        // Past half, slowly: opens.
        let mut far = OverviewMode::held(0);
        far.follow(-200.0, 300);
        assert_eq!(far.release(false, 600), Released::Open);

        // Past half, flicked back down: closes.
        let mut back = OverviewMode::held(0);
        back.follow(-200.0, 100);
        for i in 1..=4 {
            back.follow(10.0, 400 + i * 10);
        }
        assert!(back.progress > 0.5);
        assert_eq!(back.release(false, 445), Released::Closed);
    }

    #[test]
    fn a_cancelled_swipe_goes_back() {
        let mut open = OverviewMode::default();
        open.hold(0);
        open.follow(250.0, 10);
        assert_eq!(open.release(true, 20), Released::Open);
        let mut closed = OverviewMode::held(0);
        closed.follow(-250.0, 10);
        assert_eq!(closed.release(true, 20), Released::Closed);
    }

    #[test]
    fn a_scrolled_strip_space_has_its_view_undone() {
        let mut d = desktop(&[
            Rect::new(0.0, 0.0, 640.0, 720.0),
            Rect::new(2000.0, 0.0, 640.0, 720.0),
        ]);
        d.spaces[0].view.offset = Point::new(-1500.0, 0.0);
        apply(&mut d, &mut OverviewMode::default(), |_| Some(OUT));
        // Drawn through the space's view, both land on the output.
        for w in 1..=2 {
            let r = drawn(&d, w);
            let x = r.x - 1500.0;
            assert!(x >= -0.01 && x + r.w <= 1280.01, "window {w} at {x}");
        }
    }

    #[test]
    fn hidden_windows_get_no_tile() {
        let mut d = desktop(&[
            Rect::new(0.0, 0.0, 640.0, 720.0),
            Rect::new(640.0, 0.0, 640.0, 720.0),
        ]);
        if let Item::Window(p) = &mut d.items[1] {
            p.shown = Shown::Hidden;
        }
        let mut mode = OverviewMode::default();
        apply(&mut d, &mut mode, |_| Some(OUT));
        assert_eq!(mode.tiles, vec![WindowId(1)]);
        assert!(d.placement(WindowId(2)).unwrap().view.is_none());
    }

    #[test]
    fn arrows_step_through_the_grid_and_return_picks() {
        let mut mode = OverviewMode {
            tiles: vec![WindowId(3), WindowId(1), WindowId(2)],
            ..OverviewMode::default()
        };
        mode.step(true);
        assert_eq!(mode.hovered, Some(WindowId(3)));
        mode.step(false);
        assert_eq!(mode.hovered, Some(WindowId(2)));
        assert_eq!(mode.chosen(), Some(WindowId(2)));
    }
}
