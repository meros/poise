//! What of a frame each plane shows, what has to be drawn for it, and what to do when the card says no.
//!
//! A screen has a [`Planner`]. For each frame it makes a [`FramePlan`] from the scene and from what the
//! planes can do ([`KmsCapabilities`]). The plan starts with the cheapest way: an app's own buffer fills
//! the screen, or windows and the pointer have planes of their own. Whoever shows the frame says what
//! did not work ([`FramePlan::without`]), and the plan goes on with more in the drawing. Every window is
//! on a plane or in the drawing at any time, never both.
//!
//! It is pure: no card, renderer or app is asked here.

use poise_math::Rect;
use poise_scene::{BufferHandle, SceneGraph, SceneNodeId};
use poise_types::SurfaceId;

use crate::{
    CursorDescriptor, CursorPlanePlan, KeptGraph, KmsCapabilities, OverlayPlanePlan,
    PrimaryPlanePlan, RenderGraph, ScanoutDemotionReason,
};

/// What a frame starts from.
#[derive(Debug, Clone)]
pub struct FrameSetup {
    pub output_rect: Rect,
    /// What changed since the last frame.
    pub damage: Vec<Rect>,
    /// What the planes can do now.
    pub caps: KmsCapabilities,
    pub cursor: Option<CursorDescriptor>,
}

/// What fills the screen.
#[derive(Debug, Clone, Copy, PartialEq)]
pub enum MainPicture {
    /// An app's own buffer. Nothing is drawn.
    Client {
        buffer: BufferHandle,
        /// The part that shows, in pixels of the buffer.
        src: Rect,
        /// Where, in pixels of the screen.
        dst: Rect,
        /// It may be shown in the middle of a refresh.
        tears: bool,
    },
    /// A drawing of [`FramePlan::graph`].
    Drawn,
}

/// What cannot be shown as planned.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Unusable {
    /// The app's buffer that would fill the screen, before the card was asked.
    Client(ScanoutDemotionReason),
    /// The buffer of a window with a plane of its own, before the card was asked.
    Overlays,
    /// The pointer's picture, before the card was asked.
    Cursor,
    /// The card refused all of it together.
    Refused,
}

/// The plan for one frame. See the [module](self).
#[derive(Debug)]
pub struct FramePlan {
    graph: RenderGraph,
    setup: FrameSetup,
    /// The graph is the planner's own and not changed.
    kept: bool,
    /// Why an app's buffer does not fill the screen.
    drawn_because: ScanoutDemotionReason,
    undrawn: Undrawn,
    refused_overlays: bool,
    refused_cursor: bool,
}

impl FramePlan {
    /// What is drawn, if anything is.
    #[must_use]
    pub const fn graph(&self) -> &RenderGraph {
        &self.graph
    }

    #[must_use]
    pub const fn output_rect(&self) -> Rect {
        self.setup.output_rect
    }

    #[must_use]
    pub fn main(&self) -> MainPicture {
        match &self.graph.kms_plan.primary {
            PrimaryPlanePlan::DirectScanout {
                buffer,
                src_rect,
                dst_rect,
                ..
            } => MainPicture::Client {
                buffer: *buffer,
                src: *src_rect,
                dst: *dst_rect,
                // Nothing else may change in such a flip, and no other plane be on.
                tears: self.graph.kms_plan.async_flip && self.cursor_at().is_none(),
            },
            PrimaryPlanePlan::GpuComposite { .. } => MainPicture::Drawn,
        }
    }

    /// The windows with a plane of their own, which is the n-th that lies above the main picture.
    #[must_use]
    pub fn overlays(&self) -> &[OverlayPlanePlan] {
        &self.graph.kms_plan.overlays
    }

    /// Where the pointer's plane goes, in pixels of the screen. `None`: it is off.
    #[must_use]
    pub const fn cursor_at(&self) -> Option<(i32, i32)> {
        match self.graph.kms_plan.cursor {
            CursorPlanePlan::HardwarePlane { dst_x, dst_y, .. } => Some((dst_x, dst_y)),
            CursorPlanePlan::Hidden | CursorPlanePlan::SoftwareComposite { .. } => None,
        }
    }

    /// Whether the pointer is a part of the drawing.
    #[must_use]
    pub const fn draws_cursor(&self) -> bool {
        matches!(
            self.graph.kms_plan.cursor,
            CursorPlanePlan::SoftwareComposite { .. }
        )
    }

    fn compile_drawn(&self, scene: &SceneGraph) -> RenderGraph {
        RenderGraph::compile_composited_fallback(
            scene,
            self.setup.output_rect,
            self.setup.damage.clone(),
            self.setup.caps.clone(),
            self.setup.cursor,
            self.drawn_because,
        )
    }

    fn overlay_places(&self) -> impl Iterator<Item = (SceneNodeId, Rect)> {
        let (output, scale) = (self.setup.output_rect, self.graph.kms_plan.scale);
        self.overlays().iter().map(move |o| {
            let on = o.dst_rect;
            let (x, y) = (output.x + on.x / scale, output.y + on.y / scale);
            (o.node_id, Rect::new(x, y, on.w / scale, on.h / scale))
        })
    }

    /// Why no app's buffer fills the screen, for the health log.
    #[must_use]
    pub const fn drawn_because(&self) -> ScanoutDemotionReason {
        self.drawn_because
    }

    /// Plans on, with what did not work in the drawing. If this frame was drawn before, all of it must
    /// be drawn again, as the buffer has the other picture. `false`: nothing is left to go without, and
    /// the plan is as it was.
    pub fn without(&mut self, scene: &SceneGraph, what: Unusable) -> bool {
        let direct = self.graph.direct_scanout;
        let caps = &mut self.setup.caps;
        match what {
            Unusable::Client(why) if direct => {
                self.drawn_because = why;
                // What the card cannot read, no other plane shows either. How it reads a video is up to
                // each plane.
                if why != ScanoutDemotionReason::VideoCoding {
                    caps.overlay_planes_available = 0;
                }
            }
            Unusable::Refused if direct => {
                self.drawn_because = ScanoutDemotionReason::AtomicTestRejected;
            }
            Unusable::Overlays | Unusable::Refused if !self.graph.kms_plan.overlays.is_empty() => {
                self.refused_overlays = what == Unusable::Refused;
                caps.overlay_planes_available = 0;
            }
            Unusable::Cursor | Unusable::Refused if self.cursor_at().is_some() => {
                self.refused_cursor = what == Unusable::Refused;
                self.setup.caps.hardware_cursor_enabled = false;
                self.drawn_because = ScanoutDemotionReason::SoftwareCursorRequired;
            }
            _ => return false,
        }
        self.graph = self.compile_drawn(scene);
        let due = self.undrawn.due(self);
        if !due.is_empty() {
            self.setup.damage.extend(due);
            self.graph = self.compile_drawn(scene);
        }
        self.kept = false;
        true
    }
}

/// How long what the card refused is not asked for again. Each time costs a second drawing of a whole
/// frame, so that is not for every frame. What a card takes can change: another screen goes off.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
struct Pause {
    /// Frames until it is asked for again.
    left: u32,
    /// How long the last one was.
    length: u32,
}

impl Pause {
    /// About a second.
    const FIRST: u32 = 64;
    /// About a minute.
    const LONGEST: u32 = 4096;

    fn next_frame(&mut self) -> bool {
        self.left = self.left.saturating_sub(1);
        self.left == 0
    }

    fn refused(&mut self) {
        self.length = (self.length * 2).clamp(Self::FIRST, Self::LONGEST);
        self.left = self.length;
    }
}

/// Where the last drawing is out of date, as a plane showed what is there: an app's own buffer over all of
/// it, or windows with a plane of their own. Only what changed is drawn again, and that is not known to
/// have.
#[derive(Debug, Clone, Default)]
struct Undrawn {
    everything: bool,
    /// What each plane shows, and where in the scene.
    windows: Vec<(SceneNodeId, Rect)>,
}

impl Undrawn {
    fn shown(&mut self, plan: &FramePlan) {
        self.windows.clear();
        self.everything = matches!(plan.main(), MainPicture::Client { .. });
        self.windows.extend(plan.overlay_places());
    }

    /// What has to be drawn for `plan` beside what changed.
    fn due(&self, plan: &FramePlan) -> Vec<Rect> {
        if matches!(plan.main(), MainPicture::Client { .. }) {
            return Vec::new();
        }
        if self.everything {
            return vec![plan.output_rect()];
        }
        let left = |was: &&(SceneNodeId, Rect)| plan.overlay_places().all(|is| is != **was);
        self.windows.iter().filter(left).map(|w| w.1).collect()
    }
}

/// Plans the frames of one screen, always from the same scene.
#[derive(Debug, Default)]
pub struct Planner {
    graph: KeptGraph,
    undrawn: Undrawn,
    overlays: Pause,
    cursor: Pause,
}

impl Planner {
    #[must_use]
    pub fn new() -> Self {
        Self::default()
    }

    /// The plan for the next frame. `tears`: whether the app of a surface asks for its pictures in the
    /// middle of a refresh (`wp_tearing_control_v1`).
    #[must_use]
    pub fn plan(
        &mut self,
        scene: &SceneGraph,
        mut setup: FrameSetup,
        tears: impl FnOnce(SurfaceId) -> bool,
    ) -> FramePlan {
        if !self.overlays.next_frame() {
            setup.caps.overlay_planes_available = 0;
        }
        if !self.cursor.next_frame() {
            setup.caps.hardware_cursor_enabled = false;
        }
        let plan = self.compile(scene, setup, tears);
        let due = self.undrawn.due(&plan);
        if due.is_empty() {
            return plan;
        }
        let mut setup = plan.setup.clone();
        setup.damage.extend(due);
        self.dropped(plan);
        // Nothing tears here: it is drawn.
        self.compile(scene, setup, |_| false)
    }

    fn compile(
        &mut self,
        scene: &SceneGraph,
        setup: FrameSetup,
        tears: impl FnOnce(SurfaceId) -> bool,
    ) -> FramePlan {
        let mut graph = self.graph.take(
            scene,
            setup.output_rect,
            setup.damage.clone(),
            setup.caps.clone(),
            setup.cursor,
        );
        let drawn_because = match &graph.kms_plan.primary {
            PrimaryPlanePlan::DirectScanout { surface, .. } => {
                graph.kms_plan.async_flip = setup.caps.async_flip_supported && tears(*surface);
                ScanoutDemotionReason::AtomicTestRejected
            }
            PrimaryPlanePlan::GpuComposite { reason } => *reason,
        };
        FramePlan {
            kept: !graph.direct_scanout,
            graph,
            setup,
            drawn_because,
            undrawn: self.undrawn.clone(),
            refused_overlays: false,
            refused_cursor: false,
        }
    }

    /// The frame went out as `plan` has it now: what it went without is not asked for again at once.
    pub fn shown(&mut self, plan: FramePlan) {
        if plan.refused_overlays {
            self.overlays.refused();
        } else if !plan.overlays().is_empty() {
            self.overlays = Pause::default();
        }
        if plan.refused_cursor {
            self.cursor.refused();
        } else if plan.cursor_at().is_some() {
            self.cursor = Pause::default();
        }
        self.undrawn.shown(&plan);
        self.dropped(plan);
    }

    /// The frame did not go out. The next one is asked for all of it again.
    pub fn dropped(&mut self, plan: FramePlan) {
        if plan.kept {
            self.graph.give_back(plan.graph);
        }
    }

    /// Another mode, screen or card: what it refused it may take now.
    pub fn start_anew(&mut self) {
        self.overlays = Pause::default();
        self.cursor = Pause::default();
    }

    /// Whether the pointer's plane is used at the moment.
    #[must_use]
    pub const fn uses_cursor_plane(&self) -> bool {
        self.cursor.left == 0
    }
}

#[cfg(test)]
mod tests;
