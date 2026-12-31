//! What the numbers of a picture mean: colours that only some screens have, and light above white.

use crate::case::{Case, Group, Need, Outcome};
use crate::client::A;
use crate::stage::{App, Stage};

pub static DESCRIPTIONS: Case = Case {
    name: "colour-descriptions",
    group: Group::Picture,
    title: "Every kind of colours",
    to_do: "Nothing.",
    expect: "The compositor makes sense of each kind that it says it knows, and shows a window with it.",
    needs: &[Need::Global("wp_color_manager_v1", 1)],
    changes: None,
    run: descriptions,
};

pub static HDR: Case = Case {
    name: "hdr",
    group: Group::Picture,
    title: "A ramp in SDR and one in HDR",
    to_do: "Look at the window, and say whether it is right.",
    expect: "On an HDR screen the lower ramp gets brighter than white. On others both are smooth.",
    needs: &[
        Need::Global("wp_color_manager_v1", 1),
        Need::Global("wl_subcompositor", 1),
    ],
    changes: None,
    run: hdr,
};

pub static REPRESENTATION: Case = Case {
    name: "colour-representation",
    group: Group::Picture,
    title: "How transparent parts are stored",
    to_do: "Nothing.",
    expect: "A window is shown with each way that the compositor says it knows.",
    needs: &[Need::Global("wp_color_representation_manager_v1", 1)],
    changes: None,
    run: representation,
};

/// `wp_color_manager_v1.feature`
const PARAMETRIC: u32 = 1;
/// `transfer_function`: gamma 2.2, and that of HDR10.
const GAMMA22: u32 = 2;
const PQ: u32 = 11;
/// `primaries`: those of nearly every screen, and those of HDR10.
const SRGB: u32 = 1;
const BT2020: u32 = 6;

/// What the manager says it knows.
fn known(s: &mut Stage, app: App, manager: u32, event: &str) -> Outcome<Vec<u32>> {
    s.pump_until(s.options.answer, |s| s[app].count(manager, "done") > 0)?;
    Ok(s[app].of(manager, event).map(|e| e.word(0)).collect())
}

/// A description of colours by name. None when the compositor refuses it.
fn describe(
    s: &mut Stage,
    app: App,
    manager: u32,
    curve: u32,
    colours: u32,
) -> Outcome<Option<u32>> {
    let maker = s[app].call(manager, "create_parametric_creator", vec![]);
    s[app].call(maker, "set_tf_named", vec![A::U(curve)]);
    s[app].call(maker, "set_primaries_named", vec![A::U(colours)]);
    let made = s[app].call(maker, "create", vec![]);
    let ready = move |s: &Stage| s[app].count(made, "ready") + s[app].count(made, "ready2") > 0;
    s.pump_until(s.options.answer, |s| {
        ready(s) || s[app].count(made, "failed") > 0
    })?;
    Ok(ready(s).then_some(made))
}

fn descriptions(s: &mut Stage) -> Outcome {
    let app = s.app("app")?;
    let window = s.window(app, "Colours", "")?;
    let manager = s.global(app, "wp_color_manager_v1")?;
    let features = known(s, app, manager, "supported_feature")?;
    if !features.contains(&PARAMETRIC) {
        s.note("This compositor knows no colours by name");
        return Ok(());
    }
    let curves = known(s, app, manager, "supported_tf_named")?;
    let colours = known(s, app, manager, "supported_primaries_named")?;
    s.check(
        "It names curves and colours",
        !curves.is_empty() && !colours.is_empty(),
    )?;
    let of = vec![A::O(window.surface)];
    let managed = s[app].call(manager, "get_surface", of);
    // Each curve with the first colours, and each of the colours with the first curve.
    let first = (curves[0], colours[0]);
    let all =
        (curves.iter().map(|c| (*c, first.1))).chain(colours.iter().skip(1).map(|c| (first.0, *c)));
    for (curve, colour) in all {
        let made = describe(s, app, manager, curve, colour)?;
        let what = format!("Curve {curve} with colours {colour} is understood");
        s.check(&what, made.is_some())?;
        let how = vec![A::O(made.unwrap_or_default()), A::U(0)];
        s[app].call(managed, "set_image_description", how);
        s.next_frame(app, window, "The window is shown with it")?;
    }
    s[app].call(managed, "destroy", vec![]);
    s.next_frame(app, window, "It is shown without one again")
}

fn hdr(s: &mut Stage) -> Outcome {
    const RAMP: (i32, i32) = (400, 60);
    let app = s.app("app")?;
    let window = s.window(app, "Two ramps", "SDR above, HDR below.")?;
    let manager = s.global(app, "wp_color_manager_v1")?;
    let output = s.global(app, "wl_output")?;
    let screen = s[app].call(manager, "get_output", vec![A::O(output)]);
    let image = s[app].call(screen, "get_image_description", vec![]);
    let ready = move |s: &Stage| s[app].count(image, "ready") + s[app].count(image, "ready2") > 0;
    if s.pump_until(s.options.answer, ready)? {
        let about = s[app].call(image, "get_information", vec![]);
        s.pump_until(s.options.answer, |s| s[app].count(about, "done") > 0)?;
        let light = s[app].of(about, "target_luminance").last();
        if let Some(most) = light.map(|e| e.word(1)) {
            s.note(format!("The screen says that it reaches {most} cd/m2"));
        }
    }
    let parts = s.global(app, "wl_subcompositor")?;
    for (row, curve, colours) in [(0, GAMMA22, SRGB), (1, PQ, BT2020)] {
        let Some(kind) = describe(s, app, manager, curve, colours)? else {
            s.note("This compositor does not take HDR10");
            continue;
        };
        let surface = s[app].surface();
        let of = vec![A::O(surface), A::O(window.surface)];
        let role = s[app].call(parts, "get_subsurface", of);
        let place = vec![A::I(20), A::I(90 + row * (RAMP.1 + 10))];
        s[app].call(role, "set_position", place);
        let managed = s[app].call(manager, "get_surface", vec![A::O(surface)]);
        let how = vec![A::O(kind), A::U(0)];
        s[app].call(managed, "set_image_description", how);
        let at = |i: i32| {
            let v = (i % RAMP.0 * 255 / (RAMP.0 - 1)) as u32;
            0xff00_0000 | (v << 16) | (v << 8) | v
        };
        let ramp: Vec<u32> = (0..RAMP.0 * RAMP.1).map(at).collect();
        s[app].draw_pixels(surface, RAMP.0, RAMP.1, &ramp);
    }
    s.next_frame(app, window, "Both are shown")?;
    s.judge_beside(
        "Are both smooth, and is the lower one brighter at its right end on an HDR screen?",
        |_| Ok(()),
    )
}

fn representation(s: &mut Stage) -> Outcome {
    let app = s.app("app")?;
    let window = s.window(app, "Colours", "")?;
    let manager = s.global(app, "wp_color_representation_manager_v1")?;
    let alphas = known(s, app, manager, "supported_alpha_mode")?;
    let of = vec![A::O(window.surface)];
    let how = s[app].call(manager, "get_surface", of);
    for alpha in alphas {
        s[app].call(how, "set_alpha_mode", vec![A::U(alpha)]);
        s.next_frame(
            app,
            window,
            &format!("The window is shown with way {alpha}"),
        )?;
    }
    s[app].call(how, "destroy", vec![]);
    s.next_frame(app, window, "It is shown without that again")
}
