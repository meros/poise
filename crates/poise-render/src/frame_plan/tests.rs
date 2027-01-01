use std::collections::BTreeMap;

use poise_math::{ColorDescription, Point, RenderingIntent, Squircle};
use poise_scene::{SceneNodeId, SceneNodeKind};
use poise_types::OutputTransform;
use proptest::prelude::*;

use super::*;
use crate::{DrawOp, PassKind};

const OUTPUT: Rect = Rect::new(0.0, 0.0, 1000.0, 600.0);
const VIDEO: Rect = Rect::new(300.0, 100.0, 400.0, 300.0);

/// One surface of an app, and how it lies there.
#[derive(Debug, Clone)]
struct Window {
    rect: Rect,
    opaque: bool,
    round: bool,
    opacity: f32,
    /// Its picture, by its own size in pixels.
    picture: (u32, u32),
    turn: OutputTransform,
    color: ColorDescription,
}

fn window(rect: Rect) -> Window {
    Window {
        rect,
        opaque: true,
        round: false,
        opacity: 1.0,
        picture: (rect.w as u32, rect.h as u32),
        turn: OutputTransform::Normal,
        color: ColorDescription::srgb(),
    }
}

/// From the back to the front. A window's buffer has its place in the list as its number, from 1.
fn scene(windows: &[Window]) -> SceneGraph {
    let mut scene = SceneGraph::new();
    for (i, window) in windows.iter().enumerate() {
        let node = put(&mut scene, i as u64 + 1, window);
        scene.get_mut(node).expect("just added").z_index = i as i32;
    }
    scene
}

fn put(scene: &mut SceneGraph, id: u64, window: &Window) -> SceneNodeId {
    let surface = scene.surfaces.create_surface();
    let buffer = BufferHandle {
        id,
        generation: 1,
        width: window.picture.0,
        height: window.picture.1,
        opaque: window.opaque,
        turn: window.turn,
    };
    scene
        .surfaces
        .commit_buffer(surface, Some(buffer), Vec::new());
    scene.surfaces.set_color_description(
        surface,
        Some(window.color.clone()),
        RenderingIntent::Perceptual,
    );
    let kind = SceneNodeKind::SurfaceInstance {
        surface,
        window: None,
        use_frozen_snapshot: false,
    };
    let node = scene.add_node(scene.root, kind, window.rect);
    let of = scene.get_mut(node).expect("just added");
    of.opacity = window.opacity;
    of.clip = window.round.then(|| Squircle::new(12.0, 2.0));
    node
}

fn pointer(size: u32) -> CursorDescriptor {
    CursorDescriptor {
        position: Point::new(50.0, 40.0),
        hotspot: Point::new(2.0, 3.0),
        surface: None,
        buffer: None,
        size: (size, size),
        visible: true,
    }
}

fn caps(overlays: usize) -> KmsCapabilities {
    KmsCapabilities {
        overlay_planes_available: overlays,
        async_flip_supported: true,
        ..KmsCapabilities::default()
    }
}

fn setup(caps: KmsCapabilities) -> FrameSetup {
    FrameSetup {
        output_rect: OUTPUT,
        damage: vec![OUTPUT],
        caps,
        cursor: Some(pointer(24)),
    }
}

fn plan(scene: &SceneGraph, setup: FrameSetup) -> FramePlan {
    Planner::new().plan(scene, setup, |_| false)
}

/// The buffers that the plan draws.
fn drawn(plan: &FramePlan) -> Vec<u64> {
    let mut all = Vec::new();
    for pass in &plan.graph().passes {
        let (PassKind::MainComposite { ops } | PassKind::OffscreenGroup { ops, .. }) = &pass.kind
        else {
            continue;
        };
        for op in ops {
            if let DrawOp::Surface { buffer, .. } = op {
                all.push(buffer.id);
            }
        }
    }
    all.sort_unstable();
    all
}

fn on_overlays(plan: &FramePlan) -> Vec<u64> {
    plan.overlays().iter().map(|o| o.buffer.id).collect()
}

/// What is where: `main: app N`, or the drawn windows; those on overlays; and where the pointer is.
fn told(plan: &FramePlan) -> String {
    let main = match plan.main() {
        MainPicture::Client { buffer, tears, .. } => {
            format!("app {}{}", buffer.id, if tears { " tears" } else { "" })
        }
        MainPicture::Drawn => format!("drawn {:?}", drawn(plan)),
    };
    let pointer = match (plan.cursor_at(), plan.draws_cursor()) {
        (Some(_), false) => "on its plane",
        (None, true) => "drawn",
        (None, false) => "none",
        (Some(_), true) => "twice",
    };
    format!(
        "{main}, overlays {:?}, pointer {pointer}",
        on_overlays(plan)
    )
}

#[test]
fn what_goes_where() {
    let desktop = || window(OUTPUT);
    let video = || window(VIDEO);
    let panel = |rect| Window {
        opaque: false,
        ..window(rect)
    };
    let top = Rect::new(0.0, 0.0, 1000.0, 40.0);
    let over_video = Rect::new(350.0, 90.0, 100.0, 40.0);
    let small = Rect::new(10.0, 500.0, 60.0, 50.0);
    let hdr = ColorDescription::hdr10_bt2020_pq(1000.0, 203.0);
    let one = || setup(caps(1));
    let with = |change: fn(&mut KmsCapabilities)| {
        let mut caps = caps(1);
        change(&mut caps);
        setup(caps)
    };
    let cases = [
        (
            "a window over all of the screen",
            vec![desktop()],
            one(),
            "app 1, overlays [], pointer on its plane",
        ),
        (
            "a picture of another size over all of it",
            vec![Window {
                picture: (1920, 1080),
                ..desktop()
            }],
            one(),
            "app 1, overlays [], pointer on its plane",
        ),
        (
            "a video on the desktop",
            vec![desktop(), video()],
            one(),
            "drawn [1], overlays [2], pointer on its plane",
        ),
        (
            "a video that its plane makes larger",
            vec![
                desktop(),
                Window {
                    picture: (200, 150),
                    ..video()
                },
            ],
            one(),
            "drawn [1], overlays [2], pointer on its plane",
        ),
        (
            "a video beside a panel",
            vec![desktop(), video(), panel(top)],
            one(),
            "drawn [1, 3], overlays [2], pointer on its plane",
        ),
        (
            "a video under a panel",
            vec![desktop(), video(), panel(over_video)],
            one(),
            "drawn [1, 2, 3], overlays [], pointer on its plane",
        ),
        (
            "round corners",
            vec![
                desktop(),
                Window {
                    round: true,
                    ..video()
                },
            ],
            one(),
            "drawn [1, 2], overlays [], pointer on its plane",
        ),
        (
            "one that fades",
            vec![
                desktop(),
                Window {
                    opacity: 0.5,
                    ..video()
                },
            ],
            one(),
            "drawn [1, 2], overlays [], pointer on its plane",
        ),
        (
            "one that lets light through, as the plane may not blend",
            vec![
                desktop(),
                Window {
                    opaque: false,
                    ..video()
                },
            ],
            one(),
            "drawn [1, 2], overlays [], pointer on its plane",
        ),
        (
            "one that its app stores turned",
            vec![
                desktop(),
                Window {
                    turn: OutputTransform::Rotate90,
                    ..video()
                },
            ],
            one(),
            "drawn [1, 2], overlays [], pointer on its plane",
        ),
        (
            "HDR on a screen without",
            vec![
                desktop(),
                Window {
                    color: hdr,
                    ..video()
                },
            ],
            one(),
            "drawn [1, 2], overlays [], pointer on its plane",
        ),
        (
            "one that hangs over the edge",
            vec![desktop(), window(Rect::new(900.0, 50.0, 300.0, 200.0))],
            one(),
            "drawn [1, 2], overlays [], pointer on its plane",
        ),
        (
            "a plane too few: the one in front has it",
            vec![desktop(), video(), window(small)],
            one(),
            "drawn [1, 2], overlays [3], pointer on its plane",
        ),
        (
            "a plane for each",
            vec![desktop(), video(), window(small)],
            setup(caps(2)),
            "drawn [1], overlays [2, 3], pointer on its plane",
        ),
        (
            "overlays are off, or all lie below the drawing",
            vec![desktop(), video()],
            setup(caps(0)),
            "drawn [1, 2], overlays [], pointer on its plane",
        ),
        (
            "no app is shown by itself, as in a locked session",
            vec![desktop(), video()],
            with(|c| c.apps_are_drawn = true),
            "drawn [1, 2], overlays [], pointer on its plane",
        ),
        (
            "a turned screen has its picture turned, and nothing else",
            vec![desktop()],
            with(|c| c.rotated = true),
            "drawn [1], overlays [], pointer drawn",
        ),
        (
            "a night light that Poise applies, in HDR",
            vec![desktop()],
            with(|c| c.sdr_ramp = Some([0, 0xffff].repeat(3).into())),
            "drawn [1], overlays [], pointer on its plane",
        ),
        (
            "no plane for the pointer",
            vec![desktop()],
            with(|c| c.hardware_cursor_enabled = false),
            "drawn [1], overlays [], pointer drawn",
        ),
        (
            "a pointer too large for its plane",
            vec![desktop(), video()],
            FrameSetup {
                cursor: Some(CursorDescriptor {
                    position: Point::new(720.0, 420.0),
                    ..pointer(300)
                }),
                ..one()
            },
            "drawn [1], overlays [2], pointer drawn",
        ),
        (
            "such a pointer over the video, which would hide it",
            vec![desktop(), video()],
            FrameSetup {
                cursor: Some(CursorDescriptor {
                    position: Point::new(310.0, 110.0),
                    ..pointer(300)
                }),
                ..one()
            },
            "drawn [1, 2], overlays [], pointer drawn",
        ),
        (
            "no pointer",
            vec![desktop()],
            FrameSetup {
                cursor: None,
                ..one()
            },
            "app 1, overlays [], pointer none",
        ),
    ];
    for (what, windows, setup, expected) in cases {
        assert_eq!(told(&plan(&scene(&windows), setup)), expected, "{what}");
    }
}

#[test]
fn why_nothing_fills_the_screen_is_told() {
    let scene = scene(&[window(OUTPUT)]);
    let why = |change: fn(&mut KmsCapabilities)| {
        let mut caps = caps(0);
        change(&mut caps);
        plan(&scene, setup(caps)).drawn_because()
    };
    assert_eq!(why(|c| c.rotated = true).as_str(), "rotated");
    assert_eq!(
        why(|c| c.sdr_ramp = Some([].into())).as_str(),
        "ramp_in_hdr"
    );
    assert_eq!(
        why(|c| c.direct_scanout_enabled = false).as_str(),
        "disabled"
    );
}

#[test]
fn only_a_screen_without_its_pointers_plane_tears() {
    let scene = scene(&[window(OUTPUT)]);
    let tears = |cursor, supported| {
        let caps = KmsCapabilities {
            async_flip_supported: supported,
            ..caps(1)
        };
        let setup = FrameSetup {
            cursor,
            ..setup(caps)
        };
        let plan = Planner::new().plan(&scene, setup, |_| true);
        matches!(plan.main(), MainPicture::Client { tears: true, .. })
    };
    assert!(tears(None, true));
    assert!(!tears(None, false));
    assert!(!tears(Some(pointer(24)), true));
}

/// Each refusal takes the next thing into the drawing, and the last plan has nothing but the drawing.
#[test]
fn a_refusal_goes_on_with_less() {
    let steps = |windows: &[Window], first| {
        let scene = scene(windows);
        let mut plan = plan(&scene, setup(caps(1)));
        let mut all = vec![told(&plan)];
        let mut what = first;
        while plan.without(&scene, what) {
            all.push(told(&plan));
            what = Unusable::Refused;
        }
        all
    };
    assert_eq!(
        steps(&[window(OUTPUT), window(VIDEO)], Unusable::Refused),
        [
            "drawn [1], overlays [2], pointer on its plane",
            "drawn [1, 2], overlays [], pointer on its plane",
            "drawn [1, 2], overlays [], pointer drawn",
        ]
    );
    // An overlay may make a picture larger where the main plane does not.
    assert_eq!(
        steps(&[window(OUTPUT)], Unusable::Refused),
        [
            "app 1, overlays [], pointer on its plane",
            "drawn [], overlays [1], pointer on its plane",
            "drawn [1], overlays [], pointer on its plane",
            "drawn [1], overlays [], pointer drawn",
        ]
    );
    // No plane shows shared memory.
    assert_eq!(
        steps(
            &[window(OUTPUT)],
            Unusable::Client(ScanoutDemotionReason::NotADmabuf)
        ),
        [
            "app 1, overlays [], pointer on its plane",
            "drawn [1], overlays [], pointer on its plane",
            "drawn [1], overlays [], pointer drawn",
        ]
    );
}

#[test]
fn a_plan_that_has_nothing_of_it_stays() {
    let scene = scene(&[window(OUTPUT), window(VIDEO)]);
    let mut plan = plan(&scene, setup(caps(0)));
    for what in [
        Unusable::Client(ScanoutDemotionReason::NotADmabuf),
        Unusable::Overlays,
    ] {
        assert!(!plan.without(&scene, what));
    }
    assert!(plan.without(&scene, Unusable::Cursor));
    assert!(!plan.without(&scene, Unusable::Cursor));
    assert!(plan.draws_cursor());
}

/// Each refusal has the frame drawn twice. At 120 frames a second nobody has time for that in each.
#[test]
fn what_was_refused_rests_for_longer_each_time() {
    let scene = scene(&[window(OUTPUT), window(VIDEO)]);
    let mut planner = Planner::new();
    let mut refusals = Vec::new();
    for frame in 0..500 {
        let mut plan = planner.plan(&scene, setup(caps(1)), |_| false);
        if !plan.overlays().is_empty() {
            refusals.push(frame);
            assert!(plan.without(&scene, Unusable::Refused));
        }
        assert!(plan.cursor_at().is_some(), "the pointer was not refused");
        planner.shown(plan);
    }
    assert_eq!(refusals, [0, 64, 192, 448]);

    planner.start_anew();
    let accepted = planner.plan(&scene, setup(caps(1)), |_| false);
    assert_eq!(accepted.overlays().len(), 1);
    planner.shown(accepted);
    let next = planner.plan(&scene, setup(caps(1)), |_| false);
    assert_eq!(next.overlays().len(), 1);
}

/// It is asked again at the next refresh, as it was.
#[test]
fn a_frame_that_did_not_go_out_changes_nothing() {
    let scene = scene(&[window(OUTPUT), window(VIDEO)]);
    let mut planner = Planner::new();
    let plan = planner.plan(&scene, setup(caps(1)), |_| false);
    let before = told(&plan);
    planner.dropped(plan);
    assert_eq!(
        told(&planner.plan(&scene, setup(caps(1)), |_| false)),
        before
    );
}

/// Nothing was drawn while it filled the screen, so the drawing is older than that.
#[test]
fn a_note_over_what_filled_the_screen_has_all_of_it_drawn() {
    let note = Rect::new(900.0, 20.0, 80.0, 60.0);
    let mut planner = Planner::new();
    let full = scene(&[window(OUTPUT)]);
    let direct = planner.plan(&full, setup(caps(0)), |_| false);
    assert!(matches!(direct.main(), MainPicture::Client { .. }));
    planner.shown(direct);

    let below = scene(&[window(OUTPUT), window(note)]);
    let changed = || FrameSetup {
        damage: vec![note],
        ..setup(caps(0))
    };
    let damage = |plan: &FramePlan| plan.graph().expanded_damage.clone();
    let lost = planner.plan(&below, changed(), |_| false);
    assert!(damage(&lost).contains(&OUTPUT));
    planner.dropped(lost);
    let first = planner.plan(&below, changed(), |_| false);
    assert!(damage(&first).contains(&OUTPUT), "the one before was lost");
    planner.shown(first);
    let next = planner.plan(&below, changed(), |_| false);
    assert_eq!(damage(&next), [note]);
}

/// What a place shows: the windows there, from the front to the first that hides the rest, and which
/// of its pictures each has.
type Place = Vec<(u64, u32)>;

fn at(windows: &[(u64, u32, Window)], shown: &[u64], x: f32, y: f32) -> Place {
    let mut place = Vec::new();
    for (id, picture, window) in windows.iter().rev() {
        if shown.contains(id) && window.rect.contains(Point::new(x, y)) {
            place.push((*id, *picture));
            if window.opaque && window.opacity == 1.0 {
                break;
            }
        }
    }
    place
}

fn windows() -> impl Strategy<Value = Vec<Window>> {
    let place = prop_oneof![
        1 => Just(OUTPUT),
        6 => (0..10, 0..6, 1..8, 1..5).prop_map(|(x, y, w, h)| Rect::new(
            x as f32 * 100.0,
            y as f32 * 100.0,
            w as f32 * 100.0,
            h as f32 * 100.0,
        )),
    ];
    let window = (place, any::<bool>(), 0..4, 0..5).prop_map(|(rect, opaque, round, faint)| {
        let plain = window(rect);
        Window {
            opaque,
            round: round == 0,
            opacity: if faint == 0 { 0.6 } else { 1.0 },
            ..plain
        }
    });
    proptest::collection::vec(window, 1..7)
}

proptest! {
    /// On a plane or drawn: never both, and never neither, whatever the card says no to.
    #[test]
    fn every_window_is_shown_once(
        windows in windows(),
        overlays in 0usize..4,
        refusals in proptest::collection::vec(0..4, 0..5),
    ) {
        let scene = scene(&windows);
        let all_drawn = {
            let mut caps = caps(0);
            caps.direct_scanout_enabled = false;
            drawn(&plan(&scene, setup(caps)))
        };
        let mut plan = plan(&scene, setup(caps(overlays)));
        let mut refusals = refusals.into_iter();
        loop {
            let mut shown: BTreeMap<u64, u32> = BTreeMap::new();
            let fills = match plan.main() {
                MainPicture::Client { buffer, .. } => Some(buffer.id),
                MainPicture::Drawn => None,
            };
            let on_planes = fills.into_iter().chain(on_overlays(&plan));
            for id in on_planes.chain(drawn(&plan)) {
                *shown.entry(id).or_default() += 1;
            }
            prop_assert!(shown.values().all(|times| *times == 1), "twice: {shown:?}");
            prop_assert!(plan.overlays().len() <= overlays);
            let opaque = |id: u64| windows[id as usize - 1].opaque;
            prop_assert!(on_overlays(&plan).into_iter().all(opaque));
            match fills {
                // What it hides is not shown.
                Some(id) => prop_assert!(opaque(id) && shown.len() == 1),
                None => prop_assert!(
                    all_drawn.iter().copied().eq(shown.into_keys()),
                    "another picture than with everything drawn"
                ),
            }
            prop_assert!(plan.cursor_at().is_some() != plan.draws_cursor());
            let pointer = Rect::new(48.0, 37.0, 24.0, 24.0);
            if plan.draws_cursor() {
                let mut overlays = plan.overlays().iter();
                prop_assert!(!overlays.any(|o| o.dst_rect.intersects(pointer)), "it hides");
            }

            let what = match refusals.next() {
                None => break,
                Some(0) => Unusable::Client(ScanoutDemotionReason::FramebufferRefused),
                Some(1) => Unusable::Overlays,
                Some(2) => Unusable::Cursor,
                Some(_) => Unusable::Refused,
            };
            plan.without(&scene, what);
        }
        while plan.without(&scene, Unusable::Refused) {}
        prop_assert_eq!(plan.main(), MainPicture::Drawn);
        prop_assert_eq!(drawn(&plan), all_drawn);
    }

    /// A drawing is changed only where the plan has damage. What is on the screen is the newest
    /// picture of each window all the same, as windows come, go, and move between planes.
    #[test]
    fn nothing_old_comes_back(
        all in windows(),
        steps in proptest::collection::vec((0usize..7, any::<bool>(), 0u8..12), 1..40),
        overlays in 0usize..3,
    ) {
        let mut there = vec![true; all.len()];
        let mut pictures = vec![0u32; all.len()];
        let mut planner = Planner::new();
        let mut drawing = vec![Place::new(); 60];
        let middle = |i: usize| ((i % 10) as f32 * 100.0 + 50.0, (i / 10) as f32 * 100.0 + 50.0);
        let mut damage = vec![OUTPUT];
        for (which, comes_or_goes, refused) in steps {
            let which = which % all.len();
            if comes_or_goes {
                there[which] = !there[which];
            } else {
                pictures[which] += 1;
            }
            damage.push(all[which].rect);

            let ids = 1..;
            let now: Vec<_> = ids.zip(&pictures).zip(&all).zip(&there)
                .filter(|(_, there)| **there)
                .map(|(((id, picture), window), _)| (id, *picture, window.clone()))
                .collect();
            let mut scene = SceneGraph::new();
            for (z, (id, _, window)) in now.iter().enumerate() {
                let node = put(&mut scene, *id, window);
                scene.get_mut(node).expect("just added").z_index = z as i32;
            }
            let setup = FrameSetup { damage: damage.clone(), ..setup(caps(overlays)) };
            let mut plan = planner.plan(&scene, setup, |_| false);
            if refused < 2 {
                plan.without(&scene, Unusable::Refused);
            }
            if refused == 2 {
                planner.dropped(plan);
                continue;
            }
            damage.clear();

            let fills = match plan.main() {
                MainPicture::Client { buffer, .. } => Some(buffer.id),
                MainPicture::Drawn => None,
            };
            let drawn = drawn(&plan);
            for (i, place) in drawing.iter_mut().enumerate() {
                let (x, y) = middle(i);
                let mut changed = plan.graph().expanded_damage.iter();
                if fills.is_none() && changed.any(|r| r.contains(Point::new(x, y))) {
                    *place = at(&now, &drawn, x, y);
                }
                let over = plan.overlays().iter().find(|o| o.dst_rect.contains(Point::new(x, y)));
                let shown = match fills.or(over.map(|o| o.buffer.id)) {
                    Some(id) => at(&now, &[id], x, y),
                    None => place.clone(),
                };
                let everything: Vec<_> = now.iter().map(|w| w.0).collect();
                prop_assert_eq!(shown, at(&now, &everything, x, y), "at {}, {}", x, y);
            }
            planner.shown(plan);
        }
    }
}
