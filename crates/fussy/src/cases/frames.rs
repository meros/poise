//! When an app is asked to draw, and when its picture was shown.

use std::time::Duration;

use crate::case::{Case, Group, Need, Outcome};
use crate::client::{A, Event};
use crate::paint::Rect;
use crate::stage::{RED, Stage, Tile};

pub static HIDDEN: Case = Case {
    name: "hidden-frames",
    group: Group::Picture,
    title: "A window behind another one",
    to_do: "Nothing.",
    expect: "The hidden window may be left alone. It is asked to draw as soon as it can be seen again.",
    needs: &[Need::Global("xdg_wm_base", 1)],
    changes: None,
    run: hidden,
};

pub static SHOWN: Case = Case {
    name: "presentation",
    group: Group::Picture,
    title: "When a picture was shown",
    to_do: "Nothing.",
    expect: "The app hears of each of its pictures when it was shown, or that it never was.",
    needs: &[Need::Global("wp_presentation", 1)],
    changes: None,
    run: shown,
};

pub static TEARING: Case = Case {
    name: "tearing",
    group: Group::Picture,
    title: "A game that does not wait for the screen",
    to_do: "Look at the window, and say whether it is right.",
    expect: "A bar moves over the window. It may tear in fullscreen, and nothing else may change.",
    needs: &[Need::Global("wp_tearing_control_manager_v1", 1)],
    changes: None,
    run: tearing,
};

fn hidden(s: &mut Stage) -> Outcome {
    let app = s.app("app")?;
    let window = s.window(app, "Behind", "")?;
    let other = s.app("other app")?;
    let above = s.window_before(other, "In front", |c, w| {
        c.call(w.role, "set_fullscreen", vec![A::O(0)]);
    });
    s.show(other, above, "In front", "It goes away by itself.")?;
    s.next_frame(other, above, "The window in front is shown")?;
    let frame = s[app].call(window.surface, "frame", vec![]);
    s[app].call(window.surface, "commit", vec![]);
    let mut asked = false;
    s.pump_until(Duration::from_millis(400), |s| {
        asked |= s[app].count(frame, "done") > 0;
        asked
    })?;
    s.note(if asked {
        "The hidden window is still asked to draw"
    } else {
        "The hidden window is not asked to draw"
    });
    s.close(other, above);
    if asked {
        return s.next_frame(app, window, "It is shown again");
    }
    // The app still waits, and does nothing by itself.
    s.expect("It is asked to draw when it can be seen again", |s| {
        s[app].count(frame, "done") > 0
    })
}

fn shown(s: &mut Stage) -> Outcome {
    /// `wp_presentation_feedback.presented`
    fn time(e: &Event) -> u64 {
        let seconds = (u64::from(e.word(0)) << 32) | u64::from(e.word(1));
        seconds * 1_000_000_000 + u64::from(e.word(2))
    }
    const PICTURES: usize = 10;
    let app = s.app("video")?;
    let window = s.window(app, "Ten pictures", "")?;
    let presentation = s.global(app, "wp_presentation")?;
    s.expect("The app hears which clock is meant", |s| {
        s[app].count(presentation, "clock_id") > 0
    })?;
    let mut times: Vec<u64> = Vec::new();
    let (mut never, mut refresh) = (0, 0);
    for i in 0..PICTURES {
        let of = vec![A::O(window.surface)];
        let feedback = s[app].call(presentation, "feedback", of);
        let bar = Rect::new(20.0 + 30.0 * i as f32, 90.0, 20.0, 80.0);
        // This draws, and with the picture goes the question.
        s.tiles(app, window, vec![Tile::new(bar, RED, "")]);
        let mut end = None;
        let mut heard = |s: &Stage| {
            let mut all = s[app].events.iter();
            let e =
                all.find(|e| e.object == feedback && matches!(&*e.name, "presented" | "discarded"));
            end = e.map(|e| (e.name == "presented").then(|| (time(e), e.word(3))));
            end.is_some()
        };
        if !s.pump_until(s.options.answer, &mut heard)? {
            s.check("The app hears of each picture", false)?;
        }
        match end.flatten() {
            Some((at, each)) => {
                times.push(at);
                refresh = each;
            }
            None => never += 1,
        }
    }
    s.check("The app hears of each picture", true)?;
    s.check("Most of them were shown", times.len() > PICTURES / 2)?;
    s.check(
        "Each was shown after the one before",
        times.windows(2).all(|t| t[1] > t[0]),
    )?;
    let hertz = |ns: f64| format!("{:.1} Hz", 1e9 / ns.max(1.0));
    if refresh > 0 {
        s.note(format!("The screen has {}", hertz(refresh.into())));
    }
    s.note(format!("{never} of {PICTURES} were never shown"));
    Ok(())
}

fn tearing(s: &mut Stage) -> Outcome {
    let app = s.app("game")?;
    let window = s.window(app, "A game", "Make it fullscreen to see it tear.")?;
    let manager = s.global(app, "wp_tearing_control_manager_v1")?;
    let of = vec![A::O(window.surface)];
    let tears = s[app].call(manager, "get_tearing_control", of);
    // `presentation_hint.async`
    s[app].call(tears, "set_presentation_hint", vec![A::U(1)]);
    s.next_frame(app, window, "It is shown")?;
    let start = std::time::Instant::now();
    s.judge_beside("Does only the bar move?", |s| {
        let x = (start.elapsed().as_millis() / 2 % 360) as f32;
        let (w, h) = s.size_of(app, window);
        let mut canvas = crate::paint::Canvas::new(w as usize, h as usize, 1.0, 0xff20_2830);
        canvas.fill(Rect::new(20.0 + x, 0.0, 12.0, h as f32), 0.0, 0xffff_ffff);
        s[app].draw_pixels(window.surface, w, h, &canvas.pixels);
        Ok(())
    })?;
    s[app].call(tears, "destroy", vec![]);
    s.next_frame(app, window, "It is shown when it waits again")
}
