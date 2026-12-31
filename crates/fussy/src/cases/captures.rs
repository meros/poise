//! Pictures of a screen and of a window, as a recorder and a video call take them.

use std::time::Instant;

use crate::case::{Case, Group, Need, Outcome, Stop};
use crate::client::{A, Window};
use crate::look::{Shot, is_near};
use crate::stage::{App, Stage};

pub static SCREEN: Case = Case {
    name: "capture-screen",
    group: Group::Capture,
    title: "A video call shows the screen",
    to_do: "Nothing.",
    expect: "There is a picture at once, and another one when something changes.",
    needs: &[
        Need::Global("ext_image_copy_capture_manager_v1", 1),
        Need::Global("ext_output_image_capture_source_manager_v1", 1),
    ],
    changes: None,
    run: screen,
};

pub static WINDOW: Case = Case {
    name: "capture-window",
    group: Group::Capture,
    title: "A video call shows one window",
    to_do: "Nothing.",
    expect: "The picture has only that window, also when another one is on top.",
    needs: &[
        Need::Global("ext_image_copy_capture_manager_v1", 1),
        Need::Global("ext_foreign_toplevel_image_capture_source_manager_v1", 1),
        Need::Global("ext_foreign_toplevel_list_v1", 1),
    ],
    changes: None,
    run: window,
};

pub static COPY: Case = Case {
    name: "screencopy",
    group: Group::Capture,
    title: "A screenshot, as grim takes it",
    to_do: "Nothing.",
    expect: "A part of the screen is the same as in the whole, and a recorder hears what changed.",
    needs: &[Need::Global("zwlr_screencopy_manager_v1", 3)],
    changes: None,
    run: screencopy,
};

/// Colours that hardly anything else on a desktop has.
const FIRST: u32 = 0xffd0_20b0;
const SECOND: u32 = 0xff10_c0a0;
/// `wl_shm.format`: xrgb8888. Every compositor has it.
const XRGB: u32 = 1;

fn paint(s: &mut Stage, app: App, window: Window, colour: u32) {
    let (w, h) = s.size_of(app, window);
    s.draw_own(app, window, (w, h), &vec![colour; (w * h) as usize]);
}

fn coloured(s: &mut Stage) -> Outcome<(App, Window)> {
    let app = s.app("app")?;
    let window = s.window(app, "This is in the picture", "")?;
    s.settle(app)?;
    paint(s, app, window, FIRST);
    s.next_frame(app, window, "The window is shown")?;
    Ok((app, window))
}

/// An `ext_image_copy_capture_session_v1` of a source, and the size it wants.
fn session(s: &mut Stage, app: App, source: u32) -> Outcome<(u32, (u32, u32))> {
    let manager = s.global(app, "ext_image_copy_capture_manager_v1")?;
    let of = vec![A::O(source), A::U(0)];
    let session = s[app].call(manager, "create_session", of);
    s.expect("The recorder hears what pictures it can have", |s| {
        s[app].count(session, "done") > 0
    })?;
    let size = s[app].of(session, "buffer_size").last();
    let size = size.map_or((0, 0), |e| (e.word(0), e.word(1)));
    s.note(format!("They have {} x {} pixels", size.0, size.1));
    let plain = s[app].of(session, "shm_format").any(|e| e.word(0) <= XRGB);
    s.check("It can have them in plain memory", plain)?;
    Ok((session, size))
}

/// The next picture of a session. With `change` that is done after it was asked for.
fn picture(
    s: &mut Stage,
    app: App,
    (session, size): (u32, (u32, u32)),
    change: impl FnOnce(&mut Stage) -> Outcome,
) -> Outcome<Shot> {
    let formats: Vec<u32> = s[app]
        .of(session, "shm_format")
        .map(|e| e.word(0))
        .collect();
    let format = if formats.contains(&XRGB) { XRGB } else { 0 };
    let shot = Shot::new(&mut s[app], format, size, size.0 * 4);
    let shot = shot.ok_or_else(|| Stop::Failed("There is no memory for a picture.".into()))?;
    let frame = s[app].call(session, "create_frame", vec![]);
    s[app].call(frame, "attach_buffer", vec![A::O(shot.buffer)]);
    let all = [0, 0, size.0 as i32, size.1 as i32].map(A::I);
    s[app].call(frame, "damage_buffer", all.into());
    s[app].call(frame, "capture", vec![]);
    change(s)?;
    s.expect("A picture comes", |s| s[app].count(frame, "ready") > 0)?;
    s.check(
        "It says what is new in it",
        s[app].count(frame, "damage") > 0,
    )?;
    s[app].call(frame, "destroy", vec![]);
    Ok(shot)
}

fn screen(s: &mut Stage) -> Outcome {
    let (app, window) = coloured(s)?;
    let recorder = s.app("recorder")?;
    let output = s.global(recorder, "wl_output")?;
    let sources = s.global(recorder, "ext_output_image_capture_source_manager_v1")?;
    let source = s[recorder].call(sources, "create_source", vec![A::O(output)]);
    let session = session(s, recorder, source)?;
    let shot = picture(s, recorder, session, |_| Ok(()))?;
    s.check("The window is in it", shot.count(FIRST) > 1000)?;
    let shot = picture(s, recorder, session, |s| {
        paint(s, app, window, SECOND);
        Ok(())
    })?;
    s.check(
        "The next one has what changed",
        shot.count(SECOND) > 1000 && shot.count(FIRST) < 1000,
    )
}

fn window(s: &mut Stage) -> Outcome {
    let (app, window) = coloured(s)?;
    let recorder = s.app("recorder")?;
    let list = s.global(recorder, "ext_foreign_toplevel_list_v1")?;
    s.settle(recorder)?;
    let title = "This is in the picture";
    let named = |s: &Stage| {
        let of = s[recorder].of(list, "toplevel").map(|e| e.word(0));
        let mut of = of.filter(|h| s[recorder].of(*h, "title").any(|e| e.text(0) == title));
        of.next()
    };
    s.expect("The window is in the list", |s| named(s).is_some())?;
    let handle = named(s).unwrap_or_default();
    let sources = s.global(
        recorder,
        "ext_foreign_toplevel_image_capture_source_manager_v1",
    )?;
    let source = s[recorder].call(sources, "create_source", vec![A::O(handle)]);
    let mut session = session(s, recorder, source)?;
    let middle = |shot: &Shot| shot.at(shot.width / 2, shot.height / 2);
    let shot = picture(s, recorder, session, |_| Ok(()))?;
    s.check("It is the window", is_near(middle(&shot), FIRST))?;

    let other = s.app("other app")?;
    let above = s.window_before(other, "In front", |c, w| {
        c.call(w.role, "set_fullscreen", vec![A::O(0)]);
    });
    s.show(other, above, "In front", "It goes away by itself.")?;
    s.next_frame(other, above, "Another window is in front of it")?;
    s.settle(recorder)?;
    // Another window can have changed its size.
    let size = s[recorder].of(session.0, "buffer_size").last();
    session.1 = size.map_or(session.1, |e| (e.word(0), e.word(1)));
    let shot = picture(s, recorder, session, |s| {
        paint(s, app, window, SECOND);
        Ok(())
    })?;
    s.check(
        "The picture still has the window that it is of",
        is_near(middle(&shot), SECOND),
    )?;
    s.close(app, window);
    s.expect("The recorder hears that the window is gone", |s| {
        s[recorder].count(session.0, "stopped") > 0
    })
}

fn screencopy(s: &mut Stage) -> Outcome {
    let (app, window) = coloured(s)?;
    let grim = s.app("screenshot")?;
    // A window that opens may still fade in.
    let until = Instant::now() + s.options.answer;
    let mut whole = s.screen(grim)?;
    while whole.count(FIRST) <= 1000 && Instant::now() < until {
        whole = s.screen(grim)?;
    }
    s.check("The window is in the picture", whole.count(FIRST) > 1000)?;
    let manager = s.global(grim, "zwlr_screencopy_manager_v1")?;
    let output = s.global(grim, "wl_output")?;
    s.settle(grim)?;
    let mode = s[grim].of(output, "mode").last();
    let mode = mode.map_or((1, 1), |e| (e.word(1), e.word(2)));
    s.check(
        "The picture is as large as the screen",
        (whole.width, whole.height) == mode || (whole.height, whole.width) == mode,
    )?;
    let mut of = vec![A::I(0), A::O(output)];
    of.extend([100, 80, 64, 48].map(A::I));
    let frame = s[grim].call(manager, "capture_output_region", of);
    let part = s.copy_frame(grim, frame)?;
    // In points, so a screen with a scale gives more.
    let scale = f64::from(part.width) / 64.0;
    let at = |v: u32| (f64::from(v) * scale) as u32;
    let same = [(0, 0), (31, 23), (63, 0), (0, 47), (63, 47)]
        .iter()
        .all(|(x, y)| is_near(part.at(at(*x), at(*y)), whole.at(at(100 + x), at(80 + y))));
    s.check("A part is the same as in the whole", same)?;

    let next = |s: &mut Stage, what: &str, change: Option<u32>| -> Outcome {
        let of = vec![A::I(0), A::O(output)];
        let frame = s[grim].call(manager, "capture_output", of);
        s.pump_until(s.options.answer, |s| s[grim].count(frame, "buffer") > 0)?;
        let how = s[grim].of(frame, "buffer").next();
        let how = how.map_or((0, (0, 0), 0), |e| {
            (e.word(0), (e.word(1), e.word(2)), e.word(3))
        });
        let shot = Shot::new(&mut s[grim], how.0, how.1, how.2);
        let shot =
            shot.ok_or_else(|| Stop::Failed("The screen gives no picture to read.".into()))?;
        s[grim].call(frame, "copy_with_damage", vec![A::O(shot.buffer)]);
        if let Some(colour) = change {
            s.settle(grim)?;
            paint(s, app, window, colour);
        }
        s.expect(what, |s| s[grim].count(frame, "ready") > 0)?;
        s.check(
            "It says what is new in it",
            s[grim].count(frame, "damage") > 0,
        )?;
        s[grim].call(frame, "destroy", vec![]);
        Ok(())
    };
    next(
        s,
        "A recorder gets a picture when something changes",
        Some(SECOND),
    )?;
    // While it was busy with that one.
    paint(s, app, window, FIRST);
    s.next_frame(app, window, "The window has changed again")?;
    next(s, "What changed between two pictures is not lost", None)
}
