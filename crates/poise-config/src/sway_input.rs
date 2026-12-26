//! Sway's `input <selector> <setting> <value>`. The settings are in `poise_shell::input_settings`,
//! where the `input` command reads them too.

use poise_shell::input_settings::{InputProblem, parse_setting};

use crate::PoiseConfig;
use crate::sway::Refused;

/// Apply one setting. `Err` says what was not applied as written, and what happens instead.
pub(crate) fn apply(
    cfg: &mut PoiseConfig,
    selector: &str,
    key: &str,
    args: &[&str],
) -> Result<(), Refused> {
    let (set, problem) = parse_setting(selector, key, args);
    if let Some(set) = set {
        cfg.input.set_for(selector, &set);
    }
    match problem {
        None => Ok(()),
        Some(InputProblem::Wrong(text)) => Err(Refused::Wrong(text)),
        Some(InputProblem::Without(text)) => Err(Refused::Without(text)),
    }
}
