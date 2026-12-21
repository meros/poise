//! The engine's half of the command palette and the timeline keys: the palette's suggestions
//! and preview, and the actions bound to keys. The AI halves (restoring a keyframe, the scrub
//! mode's keyframes, the palette's tool result and its preview) are in `poise_shell_i3::ai`;
//! step 6d moves the rest into the shell with the modes.

use poise_input::{CommandPaletteMode, PaletteSuggestion};
use poise_shell_i3::ai::EventTopic;
use poise_wm::{LayoutDiff, TransactionOutcome};

use crate::state::PoiseState;

impl PoiseState {
    /// Queue an event for the agents' event stream (nothing without the `ai` feature).
    pub fn push_ai_event(
        &mut self,
        topic: EventTopic,
        kind: impl Into<String>,
        payload: serde_json::Value,
    ) {
        let now = self.now_ms();
        self.shell.ai.push_event(now, topic, kind, payload);
    }

    /// Internal helper used by `commit_layout_preview` and input actions to restore a timeline
    /// keyframe cleanly in both `ai` and `--no-default-features` builds.
    pub(crate) fn restore_timeline_keyframe_for_current_actor(
        &mut self,
        seq: u64,
    ) -> Result<TransactionOutcome, String> {
        #[cfg(feature = "ai")]
        {
            poise_shell_i3::ai::restore_timeline_keyframe_for_current_actor(self, seq)
        }
        #[cfg(not(feature = "ai"))]
        {
            let _ = seq;
            Err("timeline restore requires the `ai` Cargo feature".to_string())
        }
    }

    pub(crate) fn toggle_timeline_scrub_action(&mut self) {
        #[cfg(feature = "ai")]
        {
            let _ = poise_shell_i3::ai::toggle_timeline_scrub(self, None, None);
        }
    }

    /// Build context-aware quick suggestion chips for [`CommandPaletteMode`] from live profiles,
    /// recipes, active offscreen agent workspaces, and built-in compositor modes.
    #[must_use]
    pub fn build_palette_suggestions(&self) -> Vec<PaletteSuggestion> {
        let mut list = Vec::new();
        for name in self.shell.ai.profile_names().into_iter().take(3) {
            list.push(PaletteSuggestion::new(
                name.clone(),
                format!("apply profile {name}"),
                "profile",
            ));
        }
        list.push(PaletteSuggestion::new(
            "side-by-side",
            "recipe side-by-side",
            "recipe",
        ));
        if let Some(agent_ws) = self.wm.workspaces.values().find(|ws| ws.kind.is_agent()) {
            list.push(PaletteSuggestion::new(
                format!("peek {}", agent_ws.name),
                format!("peek {}", agent_ws.name),
                "agent",
            ));
        } else {
            list.push(PaletteSuggestion::new("agent hud", "hud", "mode"));
        }
        list.push(PaletteSuggestion::new(
            "scrub timeline",
            "scrub timeline",
            "timeline",
        ));
        list
    }

    /// Purely compile `query` against the live desktop and compute a side-effect-free spatial
    /// [`LayoutDiff`] preview when `query` resolves to a spatial layout, profile, or recipe.
    #[must_use]
    pub fn compute_palette_spatial_preview(
        &self,
        query: &str,
    ) -> Option<(LayoutDiff, String, f32)> {
        #[cfg(not(feature = "ai"))]
        {
            let _ = query;
            None
        }
        #[cfg(feature = "ai")]
        {
            poise_shell_i3::ai::palette_spatial_preview(&self.shell.ai, &self.wm, query)
        }
    }

    /// Refresh the live spatial ghost layout preview attached to an active [`CommandPaletteMode`].
    pub fn refresh_command_palette_preview(&mut self) {
        let Some(query) = self
            .mode_stack
            .active_command_palette()
            .map(|p| p.query.clone())
        else {
            return;
        };
        let preview = self.compute_palette_spatial_preview(&query);
        if let Some(palette) = self.mode_stack.active_command_palette_mut() {
            match preview {
                Some((diff, summary, conf)) => {
                    palette.set_spatial_preview(Some(diff), Some(summary), Some(conf));
                }
                None => {
                    palette.set_spatial_preview(None, None, None);
                }
            }
        }
    }

    pub(crate) fn set_command_palette_mode(
        &mut self,
        enabled: Option<bool>,
        initial_query: Option<String>,
    ) {
        let want_active = match enabled {
            Some(on) => on,
            None => initial_query.is_some() || !self.mode_stack.is_command_palette_active(),
        };

        if want_active {
            let suggestions = self.build_palette_suggestions();
            let mut mode = CommandPaletteMode::new(suggestions);
            if let Some(q) = initial_query {
                mode = mode.with_query(q);
            }
            self.mode_stack.enter_command_palette(mode);
            self.refresh_command_palette_preview();
        } else {
            self.mode_stack.exit_command_palette();
        }
        self.sync_scene(0.0);
    }

    pub(crate) fn toggle_command_palette_action(&mut self) {
        #[cfg(feature = "ai")]
        {
            let _ = poise_shell_i3::ai::toggle_command_palette(self, None, None);
        }
        #[cfg(not(feature = "ai"))]
        {
            self.set_command_palette_mode(None, None);
        }
    }
}
