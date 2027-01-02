//! What a commit and a motion of the pointer cost in `poise-tiny`, where nothing else is around them: a count that
//! grows here comes from the parts (`poise-wayland` and the copy of Smithay), and not from the desktop.

use crate::probe::{self, Probe, Usage};
use crate::{Metrics, wanted};

#[path = "../../../poise-tiny/tests/rounds.rs"]
mod rounds;
use rounds::Rounds;

pub const NAME: &str = "tiny";
const WARM: usize = 20;
const STEPS: usize = 2000;

/// One part of `tiny_…` for each round of `step`.
fn count(name: &str, metrics: &mut Metrics, mut step: impl FnMut(&mut dyn FnMut(bool))) {
    if !wanted(name) {
        return;
    }
    let probe = Probe::new(probe::gettid(), probe::count_allocations());
    let (mut all, mut before) = (Usage::default(), Usage::default());
    for n in 0..WARM + STEPS {
        step(&mut |starts| {
            if starts {
                before = probe.read();
            } else if n >= WARM {
                all = all.plus(probe.read().since(before));
            }
        });
    }
    let mut put = |what: &str, total: u64| {
        metrics.insert(format!("{name}/1/{what}"), total as f64 / STEPS as f64);
    };
    if probe.counts_instructions() {
        put("instructions", all.instructions);
    }
    put("allocations", all.allocations);
}

pub fn measure(metrics: &mut Metrics) {
    let mut rounds = Rounds::new();
    count("tiny_commit", metrics, |watch| rounds.commit(watch));
    count("tiny_motion", metrics, |watch| rounds.motion(watch));
}
