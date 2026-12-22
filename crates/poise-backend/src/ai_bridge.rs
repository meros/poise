//! What the engine does for the palette and timeline keys: the AI event queue, a timeline
//! restore, and the actions bound to keys. The palette itself is the shell's
//! (`poise_shell_i3::palette`); the AI halves (restoring a keyframe, the scrub mode's keyframes,
//! the palette's tool result and its preview) are in `poise_shell_i3::ai`.

use poise_shell_i3::ai::EventTopic;
use poise_wm::TransactionOutcome;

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

    /// Refresh the layout preview of an open command palette.
    pub fn refresh_command_palette_preview(&mut self) {
        self.shell.refresh_palette_preview(&self.wm);
    }

    pub(crate) fn toggle_command_palette_action(&mut self) {
        #[cfg(feature = "ai")]
        {
            let _ = poise_shell_i3::ai::toggle_command_palette(self, None, None);
        }
        #[cfg(not(feature = "ai"))]
        {
            self.shell.set_command_palette(&self.wm, None, None);
            self.sync_scene(0.0);
        }
    }
}
