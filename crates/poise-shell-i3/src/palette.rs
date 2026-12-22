//! The command palette as a mode of the shell: its suggestion chips, the layout it previews for
//! the query typed so far, and opening and closing it. Moved from the backend in v0.8 step 6d.
//! The AI halves (the tool's reply, the spatial preview itself) are in [`crate::ai`].

use poise_wm::{LayoutDiff, WmState};

use crate::ShellI3;
use crate::mode::{CommandPaletteMode, PaletteSuggestion};

impl ShellI3 {
    /// The palette's suggestion chips: up to three profiles, a recipe, the first agent workspace
    /// to peek at (or the agent HUD), and the timeline scrub.
    #[must_use]
    pub fn palette_suggestions(&self, wm: &WmState) -> Vec<PaletteSuggestion> {
        let mut list = Vec::new();
        for name in self.ai.profile_names().into_iter().take(3) {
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
        if let Some(agent_ws) = wm.workspaces.values().find(|ws| ws.kind.is_agent()) {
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

    /// The layout `query` would make, without changing anything; none without the `ai` feature.
    #[must_use]
    pub fn palette_preview(&self, wm: &WmState, query: &str) -> Option<(LayoutDiff, String, f32)> {
        #[cfg(feature = "ai")]
        {
            crate::ai::palette_spatial_preview(&self.ai, wm, query)
        }
        #[cfg(not(feature = "ai"))]
        {
            let _ = (wm, query);
            None
        }
    }

    /// Show the layout that the open palette's query would make, or none.
    pub fn refresh_palette_preview(&mut self, wm: &WmState) {
        let Some(query) = self
            .mode_stack
            .active_command_palette()
            .map(|p| p.query.clone())
        else {
            return;
        };
        let preview = self.palette_preview(wm, &query);
        if let Some(palette) = self.mode_stack.active_command_palette_mut() {
            match preview {
                Some((diff, summary, conf)) => {
                    palette.set_spatial_preview(Some(diff), Some(summary), Some(conf));
                }
                None => palette.set_spatial_preview(None, None, None),
            }
        }
    }

    /// Open the palette (with `initial_query`), close it, or toggle it when `enabled` is `None`
    /// and no query is given. The engine draws afterwards.
    pub fn set_command_palette(
        &mut self,
        wm: &WmState,
        enabled: Option<bool>,
        initial_query: Option<String>,
    ) {
        let want_active = match enabled {
            Some(on) => on,
            None => initial_query.is_some() || !self.mode_stack.is_command_palette_active(),
        };
        if want_active {
            let mut mode = CommandPaletteMode::new(self.palette_suggestions(wm));
            if let Some(q) = initial_query {
                mode = mode.with_query(q);
            }
            self.mode_stack.enter_command_palette(mode);
            self.refresh_palette_preview(wm);
        } else {
            self.mode_stack.exit_command_palette();
        }
    }
}
