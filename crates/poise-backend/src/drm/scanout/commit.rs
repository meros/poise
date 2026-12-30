//! Hands a frame to the kernel: which picture goes on which plane, and the page flip.

use std::os::fd::{AsFd, AsRawFd};

use poise_math::Rect;
use poise_render::OverlayPlanePlan;
use poise_types::OutputTransform;
use smithay::backend::drm::exporter::ExportBuffer;
use smithay::backend::drm::exporter::ExportFramebuffer;
use smithay::backend::drm::{DrmError, PlaneConfig, PlaneDamageClips, PlaneState};
use smithay::backend::renderer::utils::Buffer as RendererBuffer;
use smithay::reexports::drm::control::Device as ControlDevice;
use smithay::reexports::drm::control::atomic::AtomicModeReq;
use smithay::reexports::drm::control::{AtomicCommitFlags, plane, property};
use smithay::utils::{Buffer as BufferCoords, Physical, Rectangle, Transform};

use super::KmsOutputPresenter;
use super::framebuffer::KmsFramebuffer;
use crate::state::PoiseState;

pub(super) struct PreparedOverlay {
    plane_handle: plane::Handle,
    pub(super) fb: KmsFramebuffer,
    pub(super) src: Rectangle<f64, BufferCoords>,
    pub(super) dst: Rectangle<i32, Physical>,
    pub(super) alpha: f32,
    pub(super) acquire_fence: Option<std::os::fd::OwnedFd>,
    pub(super) buffer: RendererBuffer,
}

impl KmsOutputPresenter {
    /// Build a `DRM_MODE_FB_DAMAGE_CLIPS` kernel blob for the primary plane when supported by the
    /// driver and damage is a strict subset of the output.
    pub(super) fn build_damage_clips(
        &self,
        expanded_damage: &[Rect],
        output_rect: Rect,
        primary_src: Rectangle<f64, BufferCoords>,
        primary_dst: Rectangle<i32, Physical>,
    ) -> Option<PlaneDamageClips> {
        if !self.has_fb_damage_clips
            || self.surface.is_legacy()
            || self.transform != OutputTransform::Normal
            || expanded_damage.is_empty()
        {
            return None;
        }
        let scale = self.scale.clamp(0.25, 8.0);
        let mut phys_rects = Vec::with_capacity(expanded_damage.len());
        for d in expanded_damage {
            let Some(clipped) = d.intersection(output_rect) else {
                continue;
            };
            let x0 =
                (((clipped.x - output_rect.x) * scale).floor() as i32).clamp(0, primary_dst.size.w);
            let y0 =
                (((clipped.y - output_rect.y) * scale).floor() as i32).clamp(0, primary_dst.size.h);
            let x1 = (((clipped.right() - output_rect.x) * scale).ceil() as i32)
                .clamp(0, primary_dst.size.w);
            let y1 = (((clipped.bottom() - output_rect.y) * scale).ceil() as i32)
                .clamp(0, primary_dst.size.h);
            if x1 > x0 && y1 > y0 {
                phys_rects.push(Rectangle::new((x0, y0).into(), (x1 - x0, y1 - y0).into()));
            }
        }
        if phys_rects.is_empty() {
            return None;
        }
        let is_full = phys_rects.iter().any(|r| {
            r.loc.x <= 0
                && r.loc.y <= 0
                && r.size.w >= primary_dst.size.w
                && r.size.h >= primary_dst.size.h
        });
        if is_full {
            return None;
        }
        PlaneDamageClips::from_damage(
            self.surface.device_fd(),
            primary_src,
            primary_dst,
            phys_rects,
        )
        .ok()
        .flatten()
    }

    /// Export DMA-BUF framebuffers for all promoted KMS overlay plane candidates.
    /// Returns `None` if any candidate lacks a DMA-BUF or fails framebuffer export.
    pub(super) fn prepare_overlay_planes(
        &mut self,
        state: &PoiseState,
        plans: &[OverlayPlanePlan],
    ) -> Option<Vec<PreparedOverlay>> {
        if plans.len() > self.overlay_planes.len() {
            return None;
        }
        let mut out = Vec::with_capacity(plans.len());
        for (idx, plan) in plans.iter().enumerate() {
            let rec = state.committed_buffers.get(&plan.buffer.id)?;
            rec.dmabuf.as_ref()?;
            if !self.plane_reads(idx + 1, rec) {
                return None;
            }
            let fb = self
                .exporter
                .add_framebuffer(
                    self.surface.device_fd(),
                    ExportBuffer::Wayland(&rec.renderer_buffer),
                    plan.buffer.opaque,
                )
                .ok()??;
            let acquire_fence = rec
                .acquire_point
                .as_ref()
                .and_then(|pt| pt.export_sync_file().ok());
            let (plane_handle, _) = self.overlay_planes[idx];
            let src = Rectangle::<f64, BufferCoords>::new(
                (f64::from(plan.src_rect.x), f64::from(plan.src_rect.y)).into(),
                (f64::from(plan.src_rect.w), f64::from(plan.src_rect.h)).into(),
            );
            let dst = Rectangle::<i32, Physical>::new(
                (
                    plan.dst_rect.x.round() as i32,
                    plan.dst_rect.y.round() as i32,
                )
                    .into(),
                (
                    plan.dst_rect.w.round().max(1.0) as i32,
                    plan.dst_rect.h.round().max(1.0) as i32,
                )
                    .into(),
            );
            out.push(PreparedOverlay {
                plane_handle,
                fb,
                src,
                dst,
                alpha: plan.alpha,
                acquire_fence,
                buffer: rec.renderer_buffer.clone(),
            });
        }
        Some(out)
    }

    /// Submit a tearing asynchronous page flip (`DRM_MODE_PAGE_FLIP_ASYNC`) on the primary plane
    /// via atomic commit after validating with `TEST_ONLY | PAGE_FLIP_ASYNC`.
    pub(super) fn try_submit_async_flip(
        &self,
        primary_fb: &KmsFramebuffer,
        primary_fence: Option<std::os::fd::BorrowedFd<'_>>,
    ) -> bool {
        if self.surface.is_legacy() || !self.async_flip_supported || self.surface.commit_pending() {
            return false;
        }
        let Some(fb_prop) = self.primary_fb_id_prop else {
            return false;
        };
        let mut req = AtomicModeReq::new();
        req.add_property(
            self.surface.plane(),
            fb_prop,
            property::Value::Framebuffer(Some(*primary_fb.as_ref())),
        );
        if let Some(fence_prop) = self.primary_in_fence_prop {
            let val = primary_fence.map_or(-1_i64, |f| i64::from(f.as_raw_fd()));
            req.add_property(
                self.surface.plane(),
                fence_prop,
                property::Value::SignedRange(val),
            );
        }
        let fd = self.surface.device_fd();
        if fd
            .atomic_commit(
                AtomicCommitFlags::TEST_ONLY | AtomicCommitFlags::PAGE_FLIP_ASYNC,
                req.clone(),
            )
            .is_err()
        {
            return false;
        }
        fd.atomic_commit(
            AtomicCommitFlags::PAGE_FLIP_EVENT
                | AtomicCommitFlags::NONBLOCK
                | AtomicCommitFlags::PAGE_FLIP_ASYNC,
            req,
        )
        .is_ok()
    }

    pub(super) fn submit_primary_no_cursor(
        &self,
        primary_fb: &KmsFramebuffer,
        primary_src: Rectangle<f64, BufferCoords>,
        primary_dst: Rectangle<i32, Physical>,
        primary_fence: Option<std::os::fd::BorrowedFd<'_>>,
        damage_clips: Option<&PlaneDamageClips>,
    ) -> Result<(), String> {
        if self.hdr.pretend_refusal() {
            return Err("drm commit failed: refused by POISE_TEST_HDR".to_string());
        }
        let mut planes = Vec::with_capacity(2 + self.overlay_planes.len());
        planes.push(PlaneState {
            handle: self.surface.plane(),
            config: Some(PlaneConfig {
                src: primary_src,
                dst: primary_dst,
                transform: crate::outputs::to_smithay_transform(self.transform),
                alpha: 1.0,
                damage_clips: damage_clips.map(PlaneDamageClips::blob),
                fb: *primary_fb.as_ref(),
                fence: primary_fence,
            }),
        });
        for (ov_handle, _) in &self.overlay_planes {
            planes.push(PlaneState {
                handle: *ov_handle,
                config: None,
            });
        }
        if let Some((cursor_handle, _)) = &self.cursor_plane {
            planes.push(PlaneState {
                handle: *cursor_handle,
                config: None,
            });
        }
        if self.surface.commit_pending() {
            self.modesets.set(self.modesets.get() + 1);
            let result = if self.pretend_late_refusal() {
                Err(DrmError::TestFailed(self.crtc))
            } else {
                self.surface.commit(planes.clone(), true)
            };
            result.map_err(|err| format!("drm commit failed: {}", self.with_errno(err, planes)))?;
        } else {
            self.surface
                .page_flip(planes, true)
                .map_err(|e| format!("drm page_flip failed: {e}"))?;
        }
        Ok(())
    }

    /// Smithay tests a frame that sets a mode before it commits it, and leaves the kernel's error
    /// number out of its answer. Asking again gives the number, which tells a refusal from a card
    /// that is away (`drm/health.rs`).
    fn with_errno(&self, err: DrmError, planes: Vec<PlaneState<'_>>) -> String {
        if !matches!(err, DrmError::TestFailed(_)) {
            return err.to_string();
        }
        if self.pretend_late_refusal() {
            return format!("{err}: {}", std::io::Error::from_raw_os_error(28));
        }
        match self.surface.test_state(planes, true) {
            Err(why) => format!("{err}: {why}"),
            Ok(()) => err.to_string(),
        }
    }

    #[allow(clippy::too_many_arguments)]
    pub(super) fn try_submit_planes(
        &self,
        primary_fb: &KmsFramebuffer,
        primary_src: Rectangle<f64, BufferCoords>,
        primary_dst: Rectangle<i32, Physical>,
        primary_fence: Option<std::os::fd::BorrowedFd<'_>>,
        damage_clips: Option<&PlaneDamageClips>,
        overlays: &[PreparedOverlay],
        cursor_geom: Option<(i32, i32)>,
    ) -> bool {
        if self.hdr.pretend_refusal() || self.pretend_late_refusal() {
            return false;
        }
        let mut planes = Vec::with_capacity(2 + self.overlay_planes.len());
        planes.push(PlaneState {
            handle: self.surface.plane(),
            config: Some(PlaneConfig {
                src: primary_src,
                dst: primary_dst,
                transform: crate::outputs::to_smithay_transform(self.transform),
                alpha: 1.0,
                damage_clips: damage_clips.map(PlaneDamageClips::blob),
                fb: *primary_fb.as_ref(),
                fence: primary_fence,
            }),
        });

        for (ov_handle, _) in &self.overlay_planes {
            let config = overlays
                .iter()
                .find(|o| o.plane_handle == *ov_handle)
                .map(|o| PlaneConfig {
                    src: o.src,
                    dst: o.dst,
                    transform: Transform::Normal,
                    alpha: o.alpha,
                    damage_clips: None,
                    fb: *o.fb.as_ref(),
                    fence: o.acquire_fence.as_ref().map(|f| f.as_fd()),
                });
            planes.push(PlaneState {
                handle: *ov_handle,
                config,
            });
        }

        if let Some((cursor_handle, _)) = &self.cursor_plane {
            let config = match (cursor_geom, &self.cursor_fb) {
                (Some((dx, dy)), Some(cfb)) => Some(PlaneConfig {
                    src: Rectangle::from_size((f64::from(cfb.width), f64::from(cfb.height)).into()),
                    dst: Rectangle::new(
                        (dx, dy).into(),
                        (cfb.width as i32, cfb.height as i32).into(),
                    ),
                    transform: Transform::Normal,
                    alpha: 1.0,
                    damage_clips: None,
                    fb: *cfb.fb.as_ref(),
                    fence: None,
                }),
                _ => None,
            };
            planes.push(PlaneState {
                handle: *cursor_handle,
                config,
            });
        }

        let allow_modeset = self.surface.commit_pending();
        if self
            .surface
            .test_state(planes.clone(), allow_modeset)
            .is_err()
        {
            return false;
        }
        let submit = if allow_modeset {
            self.modesets.set(self.modesets.get() + 1);
            self.surface.commit(planes, true)
        } else {
            self.surface.page_flip(planes, true)
        };
        submit.is_ok()
    }
}
