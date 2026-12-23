//! The i3 shell across a live switch (`Shell::snapshot` and `Shell::restore`): the WM's session
//! and the layer effects that commands changed. The JSON keys are those the engine wrote before
//! step 8 (`wm`, `layer_effects`), so a switch to and from an older Poise keeps the session.

use poise_shell::config::or_default;
use poise_shell::{Effects, Engine};
use poise_types::LayerEffects;
use poise_wm::WmSession;
use serde::{Deserialize, Serialize};
use tracing::warn;

use crate::ShellI3;
use crate::runtime_settings::RuntimeSettings;

#[derive(Serialize, Deserialize)]
struct Session {
    wm: WmSession,
    /// What `layer_effects` commands changed since the config was read.
    #[serde(default)]
    layer_effects: Vec<(String, LayerEffects)>,
    /// What else commands changed. `settings` is the engine's key.
    #[serde(default, deserialize_with = "or_default")]
    wm_settings: RuntimeSettings,
}

impl ShellI3 {
    pub(crate) fn session_snapshot(&self) -> Vec<u8> {
        let config = &self.config.layer_effects;
        let mut wm = self.wm.session();
        // `World` gives the window ids out; an older Poise goes on from this counter.
        wm.next_window_id = wm.next_window_id.max(self.world_next_window_id);
        let session = Session {
            wm,
            layer_effects: self
                .wm
                .layer_effects
                .iter()
                .filter(|(name, fx)| !config.iter().any(|(n, f)| n == *name && f == *fx))
                .map(|(name, fx)| (name.clone(), fx.clone()))
                .collect(),
            wm_settings: self.runtime_settings(),
        };
        serde_json::to_vec(&session).unwrap_or_default()
    }

    /// Carry on from the last Poise's session (`bytes`; empty when there is none). Nothing
    /// animates until the apps are back ([`Self::restored`]).
    pub(crate) fn restore_session(&mut self, eng: &mut dyn Engine, bytes: &[u8], fx: &mut Effects) {
        if self.animate_after_restore.is_none() {
            self.animate_after_restore = Some(self.animates_layout());
        }
        self.set_animate_layout(false);
        if bytes.is_empty() {
            return;
        }
        let session = match serde_json::from_slice::<Session>(bytes) {
            Ok(session) => session,
            Err(err) => {
                warn!("cannot read the last session, laying it out anew: {err}");
                return;
            }
        };
        self.restore_runtime_settings(eng, session.wm_settings, fx);
        let events = match self.wm.restore_session(session.wm) {
            Ok(events) => events,
            Err(err) => {
                warn!("cannot restore the last session, laying it out anew: {err}");
                return;
            }
        };
        self.handle_wm_events(eng, events, fx);
        for (namespace, effects) in session.layer_effects {
            self.wm.layer_effects.insert(namespace, effects);
        }
    }

    /// The apps are back, or have gone: windows of the session that never came back go (they
    /// were never in `World`, so the WM closes them itself), and then the look animates again.
    pub(crate) fn restored(&mut self, eng: &mut dyn Engine, fx: &mut Effects) {
        let lost: Vec<_> = self
            .wm
            .window_to_node
            .keys()
            .copied()
            .filter(|&w| eng.world().window(w).is_none())
            .collect();
        for window in lost {
            let events = self.wm.close_window(window);
            self.handle_wm_events(eng, events, fx);
        }
        eng.settle(self, fx);
        if let Some(animate) = self.animate_after_restore.take() {
            self.set_animate_layout(animate);
        }
        self.pointer_quiet = true;
    }
}

#[cfg(test)]
mod tests {
    use poise_wm::WmState;
    use serde_json::json;

    use super::*;

    #[test]
    fn a_session_of_a_build_before_the_settings_reads() {
        let wm = WmState::new().session();
        let old = json!({ "wm": wm, "layer_effects": [] });
        let read: Session = serde_json::from_value(old).unwrap();
        assert_eq!(read.wm, wm);
        assert_eq!(read.wm_settings, RuntimeSettings::default());
    }
}
