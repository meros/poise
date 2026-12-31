//! The settings of the screens: a change that is only tried, a dark screen, and warm colours.

use std::io::Write as _;
use std::time::Duration;

use crate::case::{Case, Group, Need, Outcome, Stop};
use crate::client::A;
use crate::guard::{Guard, Undo};
use crate::stage::Stage;

pub static TEST: Case = Case {
    name: "outputs-test",
    group: Group::Capture,
    title: "Would these screen settings work?",
    to_do: "Nothing.",
    expect: "The compositor says whether they would, and nothing changes.",
    needs: &[Need::Global("zwlr_output_manager_v1", 1)],
    changes: None,
    run: test,
};

pub static POWER: Case = Case {
    name: "output-power",
    group: Group::Capture,
    title: "A screen off, and on again",
    to_do: "Wait. The screen is dark for three seconds.",
    expect: "The screen goes dark and comes back by itself.",
    needs: &[Need::Global("zwlr_output_power_manager_v1", 1)],
    changes: Some("It makes the first screen dark for three seconds."),
    run: power,
};

pub static NIGHT: Case = Case {
    name: "night-colours",
    group: Group::Capture,
    title: "Warm colours for three seconds",
    to_do: "Look at the screen.",
    expect: "The first screen has warm colours for three seconds, and then those of before.",
    needs: &[Need::Global("zwlr_gamma_control_manager_v1", 1)],
    changes: Some("It changes the colours of the first screen for three seconds."),
    run: night,
};

const LIMIT: Duration = Duration::from_secs(3);

fn test(s: &mut Stage) -> Outcome {
    let app = s.app("settings")?;
    let manager = s.global(app, "zwlr_output_manager_v1")?;
    s.expect("The app hears of the screens", |s| {
        s[app].count(manager, "done") > 0
    })?;
    let heads: Vec<u32> = s[app].of(manager, "head").map(|e| e.word(0)).collect();
    let is_on = |h: &u32| {
        let last = s[app].of(*h, "enabled").last();
        last.is_some_and(|e| e.word(0) == 1)
    };
    let on: Vec<u32> = heads.iter().copied().filter(is_on).collect();
    s.check("One of them is on", !on.is_empty())?;
    let told = |s: &Stage| s[app].count(manager, "done");
    let before = told(s);
    let place = |s: &Stage| {
        let last = s[app].of(on[0], "position").last();
        last.map(|e| (e.int(0), e.int(1)))
    };
    let was = place(s);
    let serial = s[app].of(manager, "done").last().map_or(0, |e| e.word(0));
    for (far, what) in [(0, "The same settings would work"), (500, "")] {
        let of = vec![A::U(serial)];
        let wish = s[app].call(manager, "create_configuration", of);
        for head in &heads {
            if !on.contains(head) {
                s[app].call(wish, "disable_head", vec![A::O(*head)]);
                continue;
            }
            let one = s[app].call(wish, "enable_head", vec![A::O(*head)]);
            if far > 0 {
                let (x, y) = was.unwrap_or_default();
                s[app].call(one, "set_position", vec![A::I(x + far), A::I(y)]);
            }
        }
        s[app].call(wish, "test", vec![]);
        s.expect("The app gets an answer", |s| {
            let answers = ["succeeded", "failed", "cancelled"];
            answers.iter().any(|a| s[app].count(wish, a) > 0)
        })?;
        let works = s[app].count(wish, "succeeded") > 0;
        if far == 0 {
            s.check(what, works)?;
        } else {
            s.note(if works {
                "The screens could be further to the right"
            } else {
                "The screens could not be further to the right"
            });
        }
        s[app].call(wish, "destroy", vec![]);
    }
    s.settle(app)?;
    let same = told(s) == before && place(s) == was;
    s.check("Nothing has changed", same)
}

fn power(s: &mut Stage) -> Outcome {
    let app = s.app("settings")?;
    let output = s.global(app, "wl_output")?;
    let manager = s.global(app, "zwlr_output_power_manager_v1")?;
    let power = s[app].call(manager, "get_output_power", vec![A::O(output)]);
    let is = |s: &Stage, on: u32| {
        let last = s[app].of(power, "mode").last();
        last.is_some_and(|e| e.word(0) == on)
    };
    s.expect("The app hears that the screen is on", |s| is(s, 1))?;
    let guard = Guard::start(Undo::DarkScreen);
    s[app].call(power, "set_mode", vec![A::U(0)]);
    let dark = s.expect("The screen goes dark", |s| is(s, 0));
    let limit = if s.has_hands() { Duration::ZERO } else { LIMIT };
    let waited = s.pump_until(limit, |_| false);
    // Also when somebody stopped the case, or the answer was wrong.
    s[app].call(power, "set_mode", vec![A::U(1)]);
    if s[app].try_roundtrip() {
        guard.done();
    }
    dark?;
    waited?;
    s.expect("The screen is on again", |s| is(s, 1))
}

fn night(s: &mut Stage) -> Outcome {
    let app = s.app("night light")?;
    let output = s.global(app, "wl_output")?;
    let manager = s.global(app, "zwlr_gamma_control_manager_v1")?;
    let control = s[app].call(manager, "get_gamma_control", vec![A::O(output)]);
    let failed = |s: &Stage| s[app].count(control, "failed") > 0;
    s.pump_until(s.options.answer, |s| {
        failed(s) || s[app].count(control, "gamma_size") > 0
    })?;
    if failed(s) {
        return Err(Stop::NotOffered(
            "The colours of this screen cannot be changed, or another app does it.".into(),
        ));
    }
    let size = s[app].of(control, "gamma_size").last();
    let size = size.map_or(0, |e| e.word(0));
    s.check("The app hears how many steps there are", size > 1)?;
    let mut table = Vec::new();
    for most in [1.0, 0.8, 0.55] {
        for i in 0..size {
            let v = f64::from(i) / f64::from(size - 1) * most;
            table.extend(((v * 65535.0) as u16).to_ne_bytes());
        }
    }
    let no = |e: std::io::Error| Stop::Failed(format!("No file for the colours: {e}"));
    let mut file = tempfile::tempfile().map_err(no)?;
    file.write_all(&table).map_err(no)?;
    std::io::Seek::rewind(&mut file).map_err(no)?;
    s[app].call(control, "set_gamma", vec![A::Fd(file.into())]);
    s.settle(app)?;
    s.check("The compositor takes the colours", !failed(s))?;

    let second = s.app("another night light")?;
    let output = s.global(second, "wl_output")?;
    let manager = s.global(second, "zwlr_gamma_control_manager_v1")?;
    let other = s[second].call(manager, "get_gamma_control", vec![A::O(output)]);
    s.expect("A second app for it is turned away", |s| {
        s[second].count(other, "failed") > 0
    })?;
    if !s.has_hands() {
        s.pump_until(LIMIT, |_| false)?;
    }
    // The compositor puts them back, also when the app dies.
    s[app].call(control, "destroy", vec![]);
    s.settle(app)
}
