//! What draws next: when Poise starts, and when what drew has failed.
//!
//! Vulkan on the graphics card draws while it can. When it cannot, Vulkan on the processor does
//! (Mesa's Lavapipe), which needs no driver of the card. Only when that fails too Poise ends, and
//! says why: the login screen comes back, and nobody sits before a black one.

use std::time::Duration;

use poise_render::RendererPreference;

/// What failed is made again, but not when it failed this recently before.
const AGAIN_AFTER: Duration = Duration::from_secs(60);

/// What draws the screens.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum Draws {
    Gles,
    /// Vulkan, with the card's driver.
    Card,
    /// Vulkan on the processor.
    Software,
}

/// What happened.
#[derive(Debug, Clone, Copy)]
pub(crate) enum Event {
    Start {
        asked_for: RendererPreference,
        /// The card has a GPU that Vulkan may find.
        gpu: bool,
        /// The user's file or the last starts speak against the card's Vulkan.
        warned: bool,
    },
    /// It did not start, or drew no picture.
    NotStarted(Draws),
    /// It failed while it drew, so long after it did so before.
    Failed(Draws, Option<Duration>),
}

/// What draws from here on; `None` when nothing can.
pub(crate) fn next(event: Event) -> Option<Draws> {
    use RendererPreference as Asked;
    match event {
        Event::Start {
            asked_for,
            gpu,
            warned,
        } => Some(match asked_for {
            Asked::Gles => Draws::Gles,
            Asked::Software => Draws::Software,
            Asked::Vulkan if gpu => Draws::Card,
            Asked::Auto if gpu && !warned => Draws::Card,
            Asked::Vulkan | Asked::Auto => Draws::Software,
        }),
        Event::NotStarted(Draws::Card) => Some(Draws::Software),
        Event::NotStarted(Draws::Software | Draws::Gles) => None,
        Event::Failed(who, last) => match who {
            _ if last.is_none_or(|last| last >= AGAIN_AFTER) => Some(who),
            Draws::Card => Some(Draws::Software),
            Draws::Software | Draws::Gles => None,
        },
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn start(asked_for: RendererPreference, gpu: bool, warned: bool) -> Option<Draws> {
        next(Event::Start {
            asked_for,
            gpu,
            warned,
        })
    }

    #[test]
    fn auto_is_the_card_unless_something_speaks_against_it() {
        let auto = RendererPreference::Auto;
        assert_eq!(start(auto, true, false), Some(Draws::Card));
        assert_eq!(start(auto, true, true), Some(Draws::Software));
        assert_eq!(start(auto, false, false), Some(Draws::Software));
        assert_eq!(start(auto, false, true), Some(Draws::Software));
    }

    #[test]
    fn what_is_asked_for_is_tried_against_every_warning() {
        use RendererPreference as Asked;
        for warned in [false, true] {
            assert_eq!(start(Asked::Vulkan, true, warned), Some(Draws::Card));
            assert_eq!(start(Asked::Vulkan, false, warned), Some(Draws::Software));
            for gpu in [false, true] {
                assert_eq!(start(Asked::Software, gpu, warned), Some(Draws::Software));
                assert_eq!(start(Asked::Gles, gpu, warned), Some(Draws::Gles));
            }
        }
    }

    #[test]
    fn software_stands_in_for_a_card_that_does_not_start() {
        assert_eq!(next(Event::NotStarted(Draws::Card)), Some(Draws::Software));
    }

    #[test]
    fn without_software_poise_ends() {
        assert_eq!(next(Event::NotStarted(Draws::Software)), None);
    }

    #[test]
    fn a_lost_card_is_tried_once_more_a_minute() {
        let failed = |last| next(Event::Failed(Draws::Card, last));
        assert_eq!(failed(None), Some(Draws::Card));
        assert_eq!(failed(Some(AGAIN_AFTER)), Some(Draws::Card));
        let soon = AGAIN_AFTER.saturating_sub(Duration::from_millis(1));
        assert_eq!(failed(Some(soon)), Some(Draws::Software));
    }

    #[test]
    fn software_that_fails_is_made_anew_and_soon_after_poise_ends() {
        let failed = |last| next(Event::Failed(Draws::Software, last));
        assert_eq!(failed(None), Some(Draws::Software));
        assert_eq!(failed(Some(AGAIN_AFTER)), Some(Draws::Software));
        assert_eq!(failed(Some(Duration::from_secs(1))), None);
    }
}
