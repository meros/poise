//! What apps ask of the screens: another layout (`kanshi`, `wdisplays`), other gamma ramps
//! (`gammastep`), a screen on or off (`wlopm`).

use poise_shell::config::{OutputConfig, OutputModeConfig};
use poise_wayland::{Head, HeadState, HeadWish, LayoutId, LayoutResult, ScreenEvent};

use super::{GammaChange, HeadInfo, OutputRequest, RequestOrigin};
use crate::state::PoiseState;

impl PoiseState {
    pub(crate) fn screen_event(&mut self, event: ScreenEvent) {
        match event {
            ScreenEvent::LayoutAsked {
                layout,
                serial,
                test_only,
                heads,
            } => {
                let om = &mut self.output_mgmt;
                let mut candidate = om.overrides.clone();
                for (name, wish) in &heads {
                    if let Some(head) = om.heads.get(name) {
                        let set = candidate.get(name);
                        let config = head.config_for(wish.as_ref(), set);
                        candidate.insert(name.clone(), config);
                    }
                }
                om.pending.push(OutputRequest {
                    candidate,
                    test_only,
                    origin: RequestOrigin::Protocol {
                        layout,
                        serial,
                        names: heads.into_iter().map(|(name, _)| name).collect(),
                    },
                });
            }
            ScreenEvent::Gamma { screen, table } => {
                let output = screen;
                let change = GammaChange { output, table };
                self.output_mgmt.pending_gamma.push(change);
            }
            ScreenEvent::PowerAsked { screen, on } => {
                let output = screen;
                self.deliver(&poise_shell::Event::OutputPowerAsked { output, on });
            }
        }
    }

    /// The display programs see the heads as they are now.
    pub(super) fn show_heads(&mut self) {
        let mut heads: Vec<_> = self.output_mgmt.heads.values().collect();
        heads.sort_by_key(|h| h.order);
        for head in heads.iter().filter(|h| h.enabled) {
            if let Some(screen) = head.output_id.and_then(|id| self.outputs.get_mut(&id)) {
                screen.info.gamma_size = head.caps.gamma_size;
            }
        }
        let heads = heads.into_iter().map(HeadInfo::for_apps).collect();
        self.clients.set_heads(heads);
        self.tell_screens();
    }

    /// Who asked for `layout`, for the log.
    pub(super) fn layout_program(&self, layout: LayoutId) -> String {
        let client = self.clients.who_asked(layout);
        let pid = client.and_then(|c| self.pid_of(&c));
        let name = pid.and_then(crate::state::process_name);
        format!(
            "wlr-output-management client {} (pid {})",
            name.as_deref().unwrap_or("unknown"),
            pid.map_or_else(|| "unknown".to_string(), |p| p.to_string()),
        )
    }
}

/// What an app hears of a layout that it asked for.
pub(super) fn answer(outcome: &Result<(), String>) -> LayoutResult {
    match outcome {
        Ok(()) => LayoutResult::Done,
        Err(err) if err == "cancelled" => LayoutResult::Stale,
        Err(_) => LayoutResult::Failed,
    }
}

impl HeadInfo {
    fn for_apps(&self) -> Head {
        Head {
            name: self.name.clone(),
            description: self.description(),
            make: self.make.clone(),
            model: self.model.clone(),
            serial: self.serial.clone(),
            size_mm: self.physical_mm,
            modes: self.modes.clone(),
            screen: self.output_id.filter(|_| self.enabled),
            state: HeadState {
                mode: self.current_mode,
                place: self.position,
                transform: self.transform,
                scale: self.scale,
                adaptive_sync: self.adaptive_sync.allowed(),
            },
        }
    }

    /// The setting that an app means by `wish`. `None`: off. What it did not say stays as it is, and
    /// of a head that is off it is for the config to say. `set`: what commands and apps set before.
    fn config_for(&self, wish: Option<&HeadWish>, set: Option<&OutputConfig>) -> OutputConfig {
        let mut config = OutputConfig::named(&self.name);
        // The protocol does not know these, so what a command set stays.
        if let Some(set) = set {
            config.hdr = set.hdr;
            config.sdr_brightness = set.sdr_brightness;
            config.overlays = set.overlays;
        }
        config.enabled = Some(wish.is_some());
        let Some(wish) = wish else {
            return config;
        };
        let is = self.enabled.then_some(self);
        let wished = wish.mode.map(|m| OutputModeConfig {
            width: m.width,
            height: m.height,
            refresh_mhz: m.refresh_mhz,
        });
        config.mode = wished.or_else(|| {
            let mode = is?.current_mode?;
            Some(OutputModeConfig {
                width: mode.width,
                height: mode.height,
                refresh_mhz: Some(mode.refresh_mhz),
            })
        });
        config.position = wish.place.or(is.map(|h| h.position));
        config.scale = wish.scale.or(is.map(|h| h.scale)).map(|s| s as f32);
        config.transform = wish.transform.or(is.map(|h| h.transform));
        let sync = wish.adaptive_sync.map(|on| self.adaptive_sync_asked(on));
        config.adaptive_sync = sync.or(is.map(|h| h.adaptive_sync));
        config
    }
}
