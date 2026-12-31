//! Pictures that are put together or cut: windows of several surfaces, a part that is enlarged, a
//! colour without a picture, a part that fades, and buffers that are turned.

use crate::case::{Case, Group, Need, Outcome};
use crate::client::{A, Window};
use crate::stage::{App, Stage};

pub static SUBSURFACES: Case = Case {
    name: "subsurfaces",
    group: Group::Picture,
    title: "A window of several parts",
    to_do: "Look at the window, and say whether it is right.",
    expect: "A red box moves together with its window, and later turns green by itself.",
    needs: &[Need::Global("wl_subcompositor", 1)],
    changes: None,
    run: subsurfaces,
};

pub static VIEWPORT: Case = Case {
    name: "viewport",
    group: Group::Picture,
    title: "A part of a picture, enlarged",
    to_do: "Look at the window, and say whether it is right.",
    expect: "The picture has four colours, and the window shows one of them at a time.",
    needs: &[Need::Global("wp_viewporter", 1)],
    changes: None,
    run: viewport,
};

pub static PIXEL: Case = Case {
    name: "single-pixel",
    group: Group::Picture,
    title: "A colour without a picture",
    to_do: "Look at the window, and say whether it is right.",
    expect: "There is a plain orange box in the window.",
    needs: &[
        Need::Global("wp_single_pixel_buffer_manager_v1", 1),
        Need::Global("wp_viewporter", 1),
        Need::Global("wl_subcompositor", 1),
    ],
    changes: None,
    run: single_pixel,
};

pub static ALPHA: Case = Case {
    name: "alpha",
    group: Group::Picture,
    title: "A part that fades",
    to_do: "Look at the window, and say whether it is right.",
    expect: "The box in the window is half red and half the blue behind it.",
    needs: &[
        Need::Global("wp_alpha_modifier_v1", 1),
        Need::Global("wl_subcompositor", 1),
    ],
    changes: None,
    run: alpha,
};

pub static TURNED: Case = Case {
    name: "turned-picture",
    group: Group::Picture,
    title: "A picture that is turned all eight ways",
    to_do: "Look at the window, and say whether it is right.",
    expect: "However the app stores it, red is at the upper left and green at the upper right.",
    needs: &[Need::Global("wl_compositor", 3)],
    changes: None,
    run: turned,
};

const RED: u32 = 0xffd0_3030;
const GREEN: u32 = 0xff30_a050;
const BLUE: u32 = 0xff30_50c0;
const YELLOW: u32 = 0xffe0_c040;
/// Of the parts, in points.
const SIDE: i32 = 100;
/// Where the part is on its window.
const AT: (i32, i32) = (30, 100);

/// A window in one colour that the app draws itself.
fn plain(s: &mut Stage, title: &str, colour: u32) -> Outcome<(App, Window)> {
    let app = s.app("app")?;
    let window = s.window(app, title, "")?;
    s.settle(app)?;
    let (w, h) = s.size_of(app, window);
    s.draw_own(app, window, (w, h), &vec![colour; (w * h) as usize]);
    Ok((app, window))
}

/// A surface in the window, not drawn yet.
fn part(s: &mut Stage, app: App, window: Window) -> Outcome<(u32, u32)> {
    let manager = s.global(app, "wl_subcompositor")?;
    let surface = s[app].surface();
    let of = vec![A::O(surface), A::O(window.surface)];
    let role = s[app].call(manager, "get_subsurface", of);
    s[app].call(role, "set_position", vec![A::I(AT.0), A::I(AT.1)]);
    Ok((surface, role))
}

/// Near the corner of a window, and inside of it also where corners are round.
const EDGE: (f64, f64) = (24.0, 24.0);

fn middle((x, y): (i32, i32)) -> (f64, f64) {
    (f64::from(x + SIDE / 2), f64::from(y + SIDE / 2))
}

fn subsurfaces(s: &mut Stage) -> Outcome {
    let (app, window) = plain(s, "Two parts", BLUE)?;
    let (surface, role) = part(s, app, window)?;
    s[app].draw(surface, SIDE, SIDE, RED);
    s.settle(app)?;
    let there = (AT.0 + 150, AT.1);
    s.looks(
        app,
        window,
        "Is there nothing on the blue yet?",
        &[(middle(AT), BLUE)],
    )?;
    s[app].call(window.surface, "commit", vec![]);
    s.looks(
        app,
        window,
        "Is there a red box now?",
        &[(EDGE, BLUE), (middle(AT), RED)],
    )?;
    s[app].call(role, "set_position", vec![A::I(there.0), A::I(there.1)]);
    s[app].call(window.surface, "commit", vec![]);
    s.looks(
        app,
        window,
        "Did the red box go to the right, whole?",
        &[(middle(AT), BLUE), (middle(there), RED)],
    )?;
    s[app].call(role, "set_desync", vec![]);
    s[app].draw(surface, SIDE, SIDE, GREEN);
    s.looks(
        app,
        window,
        "Is the box green now?",
        &[(EDGE, BLUE), (middle(there), GREEN)],
    )
}

/// Four colours: red and green, blue and yellow below.
fn quarters(i: (i32, i32), (w, h): (i32, i32)) -> u32 {
    match (i.0 * 2 < w, i.1 * 2 < h) {
        (true, true) => RED,
        (false, true) => GREEN,
        (true, false) => BLUE,
        (false, false) => YELLOW,
    }
}

fn viewport(s: &mut Stage) -> Outcome {
    let (app, window) = plain(s, "A part of a picture", BLUE)?;
    let (w, h) = s.size_of(app, window);
    let manager = s.global(app, "wp_viewporter")?;
    let of = vec![A::O(window.surface)];
    let port = s[app].call(manager, "get_viewport", of);
    s[app].call(port, "set_destination", vec![A::I(w), A::I(h)]);
    let size = (64, 64);
    let at = |i: i32| quarters((i % size.0, i / size.0), size);
    let picture: Vec<u32> = (0..size.0 * size.1).map(at).collect();
    let far = (f64::from(w) - EDGE.0, f64::from(h) / 2.0);
    for (x, y, colour, name) in [
        (0.0, 0.0, RED, "red"),
        (32.0, 0.0, GREEN, "green"),
        (0.0, 32.0, BLUE, "blue"),
        (32.0, 32.0, YELLOW, "yellow"),
    ] {
        // A part of a pixel is fine too.
        let cut = [x + 0.5, y + 0.5, 31.0, 31.0].map(A::F);
        s[app].call(port, "set_source", cut.into());
        s.draw_own(app, window, size, &picture);
        s.looks(
            app,
            window,
            &format!("Is the whole window {name}?"),
            &[(EDGE, colour), (far, colour)],
        )?;
    }
    Ok(())
}

fn single_pixel(s: &mut Stage) -> Outcome {
    let (app, window) = plain(s, "A colour", BLUE)?;
    let (surface, _) = part(s, app, window)?;
    let manager = s.global(app, "wp_single_pixel_buffer_manager_v1")?;
    // 32 bits for each colour: 0xe0, 0x80, 0x20.
    let colour = [0xe0e0_e0e0, 0x8080_8080, 0x2020_2020, u32::MAX].map(A::U);
    let buffer = s[app].call(manager, "create_u32_rgba_buffer", colour.into());
    let viewporter = s.global(app, "wp_viewporter")?;
    let port = s[app].call(viewporter, "get_viewport", vec![A::O(surface)]);
    s[app].call(port, "set_destination", vec![A::I(SIDE), A::I(SIDE)]);
    s[app].call(surface, "attach", vec![A::O(buffer), A::I(0), A::I(0)]);
    s[app].call(surface, "commit", vec![]);
    s[app].call(window.surface, "commit", vec![]);
    s.looks(
        app,
        window,
        "Is there a plain orange box?",
        &[(EDGE, BLUE), (middle(AT), 0xe0_8020)],
    )
}

fn alpha(s: &mut Stage) -> Outcome {
    let (app, window) = plain(s, "A part that fades", BLUE)?;
    let (surface, _) = part(s, app, window)?;
    let manager = s.global(app, "wp_alpha_modifier_v1")?;
    let fade = s[app].call(manager, "get_surface", vec![A::O(surface)]);
    s[app].call(fade, "set_multiplier", vec![A::U(u32::MAX / 2)]);
    s[app].draw(surface, SIDE, SIDE, RED);
    s[app].call(window.surface, "commit", vec![]);
    s.looks(
        app,
        window,
        "Is the box half red and half blue?",
        &[(EDGE, BLUE), (middle(AT), 0x80_4078)],
    )?;
    s[app].call(fade, "destroy", vec![]);
    s[app].call(surface, "commit", vec![]);
    s[app].call(window.surface, "commit", vec![]);
    s.looks(
        app,
        window,
        "Is it all red without that?",
        &[(EDGE, BLUE), (middle(AT), RED)],
    )
}

fn turned(s: &mut Stage) -> Outcome {
    let (app, window) = plain(s, "Turned", BLUE)?;
    let (w, h) = s.size_of(app, window);
    // `wl_output.transform`, in its order.
    let names = [
        "as it is",
        "turned by 90",
        "turned by 180",
        "turned by 270",
        "mirrored",
        "mirrored and turned by 90",
        "mirrored and turned by 180",
        "mirrored and turned by 270",
    ];
    for (turn, name) in names.iter().enumerate() {
        let (bw, bh) = if turn % 2 == 1 { (h, w) } else { (w, h) };
        let mut picture = vec![0; (w * h) as usize];
        for y in 0..h {
            for x in 0..w {
                let (right, below) = (w - 1 - x, h - 1 - y);
                let (bx, by) = [
                    (x, y),
                    (y, right),
                    (right, below),
                    (below, x),
                    (right, y),
                    (y, x),
                    (x, below),
                    (below, right),
                ][turn];
                picture[(by * bw + bx) as usize] = quarters((x, y), (w, h));
            }
        }
        let turn = vec![A::I(turn as i32)];
        s[app].call(window.surface, "set_buffer_transform", turn);
        s.draw_own(app, window, (bw, bh), &picture);
        let (far, low) = (f64::from(w) - EDGE.0, f64::from(h) - EDGE.1);
        s.looks(
            app,
            window,
            &format!("Stored {name}: is red upper left, green upper right, blue lower left?"),
            &[
                (EDGE, RED),
                ((far, EDGE.1), GREEN),
                ((EDGE.0, low), BLUE),
                ((far, low), YELLOW),
            ],
        )?;
    }
    Ok(())
}
