//! `wp_color_manager_v1`. What holds for all that an app says of a surface: `said.rs`.

use fussy::client::{A, RawClient};
use poise_math::{ColorDescription, RenderingIntent};
use poise_types::SurfaceId;
use poise_wayland::{ClientEvent, ImageId, ScreenInfo, SurfaceEvent};

use crate::support::{Desk, orders, screen};

const PARAMS: &str = "wp_image_description_creator_params_v1";
const VERSIONS: [u32; 2] = [1, 2];
// Of the protocol.
const SRGB: u32 = 1;
const BT2020: u32 = 6;
const GAMMA22: u32 = 2;
const PQ: u32 = 11;
const RELATIVE: u32 = 1;
/// The corners of sRGB, in millionths.
const CORNERS: [i32; 8] = [
    640_000, 330_000, 300_000, 600_000, 150_000, 60_000, 312_700, 329_000,
];

fn bind(app: &mut RawClient, version: u32) -> u32 {
    let name = app.globals["wp_color_manager_v1"][0].0;
    app.bind("wp_color_manager_v1", name, version)
}

fn words(all: &[u32]) -> Vec<A<'static>> {
    all.iter().map(|w| A::U(*w)).collect()
}

/// An image that is described with these requests.
fn describe(app: &mut RawClient, manager: u32, said: &[(&str, &[u32])]) -> u32 {
    let creator = app.call(manager, "create_parametric_creator", vec![]);
    for (request, args) in said {
        app.call(creator, request, words(args));
    }
    app.call(creator, "create", vec![])
}

fn plain(app: &mut RawClient, manager: u32) -> u32 {
    let said: [(_, &[u32]); 2] = [
        ("set_primaries_named", &[SRGB]),
        ("set_tf_named", &[GAMMA22]),
    ];
    describe(app, manager, &said)
}

/// A surface and its object for colours.
fn surface(app: &mut RawClient, manager: u32) -> (u32, u32) {
    let surface = app.surface();
    let object = app.call(manager, "get_surface", vec![A::O(surface)]);
    (surface, object)
}

/// The number of an image that is ready, or of `preferred_changed`.
fn identity(app: &RawClient, object: u32, event: &str) -> u64 {
    let mut all = app.of(object, event).chain(
        // Version 2 has it in two words.
        app.events
            .iter()
            .filter(|e| e.object == object && e.name == format!("{event}2")),
    );
    let event = all.next().expect("an identity");
    assert!(all.next().is_none(), "one identity");
    if event.args.len() == 2 {
        (u64::from(event.word(0)) << 32) | u64::from(event.word(1))
    } else {
        u64::from(event.word(0))
    }
}

fn numbers(app: &RawClient, object: u32, event: &str) -> Vec<u32> {
    app.of(object, event).map(|e| e.word(0)).collect()
}

/// What an app is told of a description: each event with its numbers, the least significant as they are.
fn info(desk: &mut Desk, app: &mut RawClient, image: u32) -> Vec<(String, Vec<i32>)> {
    let info = app.call(image, "get_information", vec![]);
    desk.roundtrip(app);
    let all = app.events.iter().filter(|e| e.object == info);
    all.map(|e| {
        let args = (0..e.args.len()).map(|i| e.int(i)).collect();
        (e.name.clone(), args)
    })
    .collect()
}

#[test]
fn each_version_hears_what_it_knows() {
    let mut desk = Desk::new();
    for version in VERSIONS {
        let mut app = desk.app();
        let manager = bind(&mut app, version);
        desk.roundtrip(&mut app);
        let all = |event: &str| numbers(&app, manager, event);
        assert_eq!(all("supported_feature"), [1, 2, 3, 4, 5, 6, 7]);
        let primaries = all("supported_primaries_named");
        assert_eq!(primaries, (1..=10).collect::<Vec<_>>());
        let (intents, transfers) = (all("supported_intent"), all("supported_tf_named"));
        if version == 1 {
            assert_eq!(intents, [0, 1, 2, 3, 4]);
            assert_eq!(transfers, [1, 2, 3, 5, 11, 13, 9, 10]);
        } else {
            assert_eq!(intents, [0, 1, 2, 3, 4, 5]);
            assert_eq!(transfers, [1, 2, 3, 5, 11, 13, 14]);
        }
        assert_eq!(app.count(manager, "done"), 1);

        // What is offered is taken, and nothing else.
        for (request, offered, error) in [
            ("set_tf_named", &transfers, 3),
            ("set_primaries_named", &primaries, 4),
        ] {
            for word in 0..16 {
                let mut app = desk.app();
                let manager = bind(&mut app, version);
                let creator = app.call(manager, "create_parametric_creator", vec![]);
                app.call(creator, request, vec![A::U(word)]);
                if offered.contains(&word) {
                    desk.roundtrip(&mut app);
                } else {
                    desk.refuses(&mut app, &format!("{PARAMS} error {error}"));
                }
            }
        }
        for word in 0..8 {
            let mut app = desk.app();
            let manager = bind(&mut app, version);
            let image = plain(&mut app, manager);
            let (_, object) = surface(&mut app, manager);
            let args = vec![A::O(image), A::U(word)];
            app.call(object, "set_image_description", args);
            if intents.contains(&word) {
                desk.roundtrip(&mut app);
            } else {
                desk.refuses(&mut app, "wp_color_management_surface_v1 error 0");
            }
        }
    }
    desk.is_as_new();
}

#[test]
fn a_surface_has_the_colors_that_it_was_given() {
    let mut desk = Desk::new();
    let mut app = desk.app();
    let manager = bind(&mut app, 2);
    let (one, object) = surface(&mut app, manager);
    desk.roundtrip(&mut app);
    let id = desk.only_surface();
    let said = |desk: &Desk| desk.host.clients.said(id, |s| s.colors.clone()).flatten();
    let scrgb = app.call(manager, "create_windows_scrgb", vec![]);
    let args = vec![A::O(scrgb), A::U(RELATIVE)];
    app.call(object, "set_image_description", args);
    // What was made of it stays when it goes.
    app.call(scrgb, "destroy", vec![]);
    desk.roundtrip(&mut app);
    assert_eq!(said(&desk), None, "before the commit");
    app.call(one, "commit", vec![]);
    desk.roundtrip(&mut app);
    let has = (ColorDescription::windows_scrgb(), RenderingIntent::Relative);
    assert_eq!(said(&desk), Some(has.clone()));

    app.call(object, "unset_image_description", vec![]);
    desk.roundtrip(&mut app);
    assert_eq!(said(&desk), Some(has.clone()), "before the commit");
    app.call(one, "commit", vec![]);
    desk.roundtrip(&mut app);
    assert_eq!(said(&desk), None);

    // The same when the object goes, of which a surface has one at a time.
    let scrgb = app.call(manager, "create_windows_scrgb", vec![]);
    let args = vec![A::O(scrgb), A::U(RELATIVE)];
    app.call(object, "set_image_description", args);
    app.call(one, "commit", vec![]);
    app.call(object, "destroy", vec![]);
    app.call(manager, "get_surface", vec![A::O(one)]);
    desk.roundtrip(&mut app);
    assert_eq!(said(&desk), Some(has));
    app.call(one, "commit", vec![]);
    desk.roundtrip(&mut app);
    assert_eq!(said(&desk), None);
    app.call(manager, "get_surface", vec![A::O(one)]);
    desk.refuses(&mut app, "wp_color_manager_v1 error 1");
    desk.is_as_new();
}

/// Runs `act` in a new app, which is refused with `error`. `None`: it goes on.
fn expect(
    desk: &mut Desk,
    version: u32,
    error: Option<&str>,
    act: impl FnOnce(&mut RawClient, u32),
) {
    let mut app = desk.app();
    let manager = bind(&mut app, version);
    act(&mut app, manager);
    match error {
        Some(error) => desk.refuses(&mut app, error),
        None => desk.roundtrip(&mut app),
    }
    desk.crash(app);
    desk.is_as_new();
}

#[test]
fn what_is_wrong_with_a_description() {
    const TWICE: u32 = 1;
    const TRANSFER: u32 = 3;
    const LIGHT: u32 = 5;
    let mut desk = Desk::new();
    type Said = (&'static str, &'static [u32]);
    let table: &[(&[Said], Option<u32>)] = &[
        (&[("set_tf_power", &[9_999])], Some(TRANSFER)),
        (&[("set_tf_power", &[10_000])], None),
        (&[("set_tf_power", &[100_000])], None),
        (&[("set_tf_power", &[100_001])], Some(TRANSFER)),
        // The least is in ten thousandths.
        (&[("set_luminances", &[10_000, 1, 5])], Some(LIGHT)),
        (&[("set_luminances", &[10_000, 5, 1])], Some(LIGHT)),
        (&[("set_luminances", &[10_000, 2, 2])], None),
        (&[("set_mastering_luminance", &[10_000, 1])], Some(LIGHT)),
        (&[("set_mastering_luminance", &[10_000, 2])], None),
        // That it comes twice goes before that it is wrong.
        (
            &[("set_tf_named", &[PQ]), ("set_tf_power", &[1])],
            Some(TWICE),
        ),
        (
            &[("set_tf_power", &[22_000]), ("set_tf_named", &[999])],
            Some(TWICE),
        ),
    ];
    for version in VERSIONS {
        for (said, error) in table {
            let error = error.map(|e| format!("{PARAMS} error {e}"));
            expect(&mut desk, version, error.as_deref(), |app, manager| {
                let creator = app.call(manager, "create_parametric_creator", vec![]);
                for (request, args) in *said {
                    app.call(creator, request, words(args));
                }
            });
        }
        let corners = || CORNERS.map(A::I).into();
        type Args = fn() -> Vec<A<'static>>;
        let all: [(&str, Args); 7] = [
            ("set_tf_named", || words(&[PQ])),
            ("set_primaries_named", || words(&[SRGB])),
            ("set_luminances", || words(&[1, 2, 2])),
            ("set_mastering_luminance", || words(&[1, 2])),
            ("set_max_cll", || words(&[1])),
            ("set_max_fall", || words(&[1])),
            ("set_mastering_display_primaries", || {
                CORNERS.map(A::I).into()
            }),
        ];
        let twice = format!("{PARAMS} error {TWICE}");
        for (request, args) in all {
            expect(&mut desk, version, Some(&twice), |app, manager| {
                let creator = app.call(manager, "create_parametric_creator", vec![]);
                app.call(creator, request, args());
                app.call(creator, request, args());
            });
        }
        expect(&mut desk, version, Some(&twice), |app, manager| {
            let creator = app.call(manager, "create_parametric_creator", vec![]);
            app.call(creator, "set_primaries", corners());
            app.call(creator, "set_primaries_named", vec![A::U(SRGB)]);
        });
        let only: [&[Said]; 3] = [
            &[],
            &[("set_tf_named", &[PQ])],
            &[("set_primaries_named", &[SRGB])],
        ];
        for said in only {
            let missing = format!("{PARAMS} error 0");
            expect(&mut desk, version, Some(&missing), |app, manager| {
                describe(app, manager, said);
            });
        }
        // Version 2 no longer binds the picture to the mastering display.
        let too_bright: &[Said] = &[
            ("set_primaries_named", &[BT2020]),
            ("set_tf_named", &[PQ]),
            ("set_mastering_luminance", &[50, 1000]),
            ("set_max_cll", &[1001]),
        ];
        let light = format!("{PARAMS} error {LIGHT}");
        let error = (version == 1).then_some(&*light);
        expect(&mut desk, version, error, |app, manager| {
            describe(app, manager, too_bright);
        });
        let uneven: &[Said] = &[
            ("set_primaries_named", &[BT2020]),
            ("set_tf_named", &[PQ]),
            ("set_max_cll", &[1000]),
            ("set_max_fall", &[1001]),
        ];
        expect(&mut desk, version, Some(&light), |app, manager| {
            describe(app, manager, uneven);
        });
    }
}

#[test]
fn what_else_is_refused() {
    let object = "wp_color_management_surface_v1 error";
    let feedback = "wp_color_management_surface_feedback_v1 error 0";
    let mut desk = Desk::new();
    for version in VERSIONS {
        let mut refused = |error: &str, act: &dyn Fn(&mut RawClient, u32)| {
            expect(&mut desk, version, Some(error), act);
        };
        refused("wp_color_manager_v1 error 0", &|app, manager| {
            app.call(manager, "create_icc_creator", vec![]);
        });
        refused(&format!("{object} 2"), &|app, manager| {
            let image = plain(app, manager);
            let (surface, object) = surface(app, manager);
            app.call(surface, "destroy", vec![]);
            let args = vec![A::O(image), A::U(0)];
            app.call(object, "set_image_description", args);
        });
        refused(&format!("{object} 2"), &|app, manager| {
            let (surface, object) = surface(app, manager);
            app.call(surface, "destroy", vec![]);
            app.call(object, "unset_image_description", vec![]);
        });
        for request in ["get_preferred", "get_preferred_parametric"] {
            refused(feedback, &|app, manager| {
                let surface = app.surface();
                let args = vec![A::O(surface)];
                let object = app.call(manager, "get_surface_feedback", args);
                app.call(surface, "destroy", vec![]);
                app.call(object, request, vec![]);
            });
        }
        // What an app made itself it has to know itself.
        refused("wp_image_description_v1 error 1", &|app, manager| {
            let image = plain(app, manager);
            app.call(image, "get_information", vec![]);
        });
        refused("wp_image_description_v1 error 1", &|app, manager| {
            let image = app.call(manager, "create_windows_scrgb", vec![]);
            app.call(image, "get_information", vec![]);
        });
        // To take the object away is no mistake.
        expect(&mut desk, version, None, |app, manager| {
            let (surface, object) = surface(app, manager);
            let args = vec![A::O(surface)];
            let feedback = app.call(manager, "get_surface_feedback", args);
            app.call(surface, "destroy", vec![]);
            app.call(object, "destroy", vec![]);
            app.call(feedback, "destroy", vec![]);
        });
    }
}

/// An image that failed is there, and can be used for nothing.
#[test]
fn colors_that_there_are_not_fail() {
    for version in VERSIONS {
        for use_it in [0, 1, 2] {
            let mut desk = Desk::new();
            let mut app = desk.app();
            let manager = bind(&mut app, version);
            let creator = app.call(manager, "create_parametric_creator", vec![]);
            let line = [1, 1, 2, 2, 3, 3, 4, 4].map(A::I).into();
            app.call(creator, "set_primaries", line);
            app.call(creator, "set_tf_named", vec![A::U(GAMMA22)]);
            let image = app.call(creator, "create", vec![]);
            desk.roundtrip(&mut app);
            assert_eq!(numbers(&app, image, "failed"), [1], "unsupported");
            match use_it {
                0 => {
                    app.call(image, "destroy", vec![]);
                    desk.roundtrip(&mut app);
                }
                1 => {
                    app.call(image, "get_information", vec![]);
                    desk.refuses(&mut app, "wp_image_description_v1 error 0");
                }
                _ => {
                    let (_, object) = surface(&mut app, manager);
                    let args = vec![A::O(image), A::U(0)];
                    app.call(object, "set_image_description", args);
                    desk.refuses(&mut app, "wp_color_management_surface_v1 error 1");
                }
            }
        }
    }
}

const HDR: fn() -> ColorDescription = || ColorDescription::hdr10_bt2020_pq(1000.0, 203.0);

fn hdr(id: u64) -> ScreenInfo {
    let colors = HDR();
    ScreenInfo {
        colors,
        ..screen(id)
    }
}

/// The object for the colours of the screen that is `at`th, and the `wl_output`.
fn of_screen(app: &mut RawClient, manager: u32, at: usize) -> (u32, u32) {
    let name = app.globals["wl_output"][at].0;
    let screen = app.bind("wl_output", name, 4);
    let object = app.call(manager, "get_output", vec![A::O(screen)]);
    (object, screen)
}

#[test]
fn what_is_told_of_a_screen() {
    for version in VERSIONS {
        let mut desk = Desk::new();
        desk.screens(&[screen(1), hdr(2)]);
        let mut app = desk.app();
        let manager = bind(&mut app, version);
        let (plain, _) = of_screen(&mut app, manager, 0);
        let (hdr, _) = of_screen(&mut app, manager, 1);
        let image = app.call(plain, "get_image_description", vec![]);
        let told = info(&mut desk, &mut app, image);
        let told: Vec<_> = told.iter().map(|(name, args)| (&**name, &**args)).collect();
        let srgb = if version == 1 { 9 } else { 14 };
        assert_eq!(told[0], ("primaries", &CORNERS[..]));
        assert_eq!(told[1], ("primaries_named", &[1][..]));
        assert_eq!(told[2], ("tf_named", &[srgb][..]));
        assert_eq!(told[4], ("target_primaries", &CORNERS[..]));
        let names: Vec<_> = told.iter().map(|(name, _)| *name).collect();
        assert_eq!(
            names[3..],
            ["luminances", "target_primaries", "target_luminance", "done"]
        );

        let image = app.call(hdr, "get_image_description", vec![]);
        let told = info(&mut desk, &mut app, image);
        let of = |name: &str| {
            let found = told.iter().find(|(n, _)| n == name);
            found.unwrap_or_else(|| panic!("no {name}")).1.clone()
        };
        assert_eq!(of("primaries_named"), [6]);
        assert_eq!(of("tf_named"), [11]);
        assert_eq!(of("target_luminance"), [50, 1000]);
        assert_eq!(of("target_max_cll"), [1000]);
        assert_eq!(told.last().unwrap().0, "done");
    }
}

#[test]
fn a_change_of_colors_is_told_and_has_another_number() {
    for version in VERSIONS {
        let mut desk = Desk::new();
        desk.screens(&[screen(1), screen(2)]);
        let mut app = desk.app();
        let manager = bind(&mut app, version);
        let (one, wl) = of_screen(&mut app, manager, 0);
        let (other, _) = of_screen(&mut app, manager, 1);
        let surface = app.surface();
        let args = vec![A::O(surface)];
        let feedback = app.call(manager, "get_surface_feedback", args);
        let ask = |app: &mut RawClient, of| app.call(of, "get_image_description", vec![]);
        let images = [ask(&mut app, one), ask(&mut app, one), ask(&mut app, other)];
        desk.roundtrip(&mut app);
        let [a, b, c] = images.map(|i| identity(&app, i, "ready"));
        assert_eq!(a, b, "the same colours");
        assert_ne!(a, c);

        // Anything else of the screen is not for these, and its colours are not for `wl_output`.
        let larger = ScreenInfo {
            size: (2000, 1000),
            ..screen(1)
        };
        desk.screens(&[larger.clone(), screen(2)]);
        desk.roundtrip(&mut app);
        assert_eq!(app.count(one, "image_description_changed"), 0);
        let done = app.count(wl, "done");
        let colors = HDR();
        desk.screens(&[ScreenInfo { colors, ..larger }, screen(2)]);
        desk.roundtrip(&mut app);
        assert_eq!(app.count(wl, "done"), done);
        assert_eq!(app.count(one, "image_description_changed"), 1);
        assert_eq!(app.count(other, "image_description_changed"), 0);
        let preferred = identity(&app, feedback, "preferred_changed");
        let image = ask(&mut app, one);
        desk.roundtrip(&mut app);
        let now = identity(&app, image, "ready");
        assert_ne!(now, a);
        assert_eq!(now, preferred);
    }
}

#[test]
fn a_screen_that_is_gone_has_no_colors() {
    for version in VERSIONS {
        let mut desk = Desk::new();
        desk.screens(&[screen(1)]);
        let mut app = desk.app();
        let manager = bind(&mut app, version);
        let (object, wl) = of_screen(&mut app, manager, 0);
        desk.roundtrip(&mut app);
        desk.screens(&[]);
        // Of the object that the app had, and of one that it makes before it knows.
        let late = app.call(manager, "get_output", vec![A::O(wl)]);
        for object in [object, late] {
            let image = app.call(object, "get_image_description", vec![]);
            desk.roundtrip(&mut app);
            assert_eq!(numbers(&app, image, "failed"), [3], "no output");
        }
    }
}

/// The one question that the host was asked.
#[track_caller]
fn asked(desk: &mut Desk) -> (SurfaceId, ImageId) {
    let heard = desk.heard();
    let [ClientEvent::Surface(SurfaceEvent::ColorsAsked { surface, image })] = &heard[..] else {
        panic!("{heard:?}");
    };
    (*surface, *image)
}

#[test]
fn the_host_says_what_a_surface_would_best_be_in() {
    for version in VERSIONS {
        for request in ["get_preferred", "get_preferred_parametric"] {
            let mut desk = Desk::new();
            let mut app = desk.app();
            let manager = bind(&mut app, version);
            let (one, object) = surface(&mut app, manager);
            let args = vec![A::O(one)];
            let feedback = app.call(manager, "get_surface_feedback", args);
            let image = app.call(feedback, request, vec![]);
            desk.roundtrip(&mut app);
            let (_, id) = asked(&mut desk);
            assert!(
                app.events.iter().all(|e| e.object != image),
                "no answer yet"
            );
            desk.host.clients.prefer_colors(id, HDR());
            // Once.
            desk.host
                .clients
                .prefer_colors(id, ColorDescription::srgb());
            desk.roundtrip(&mut app);
            assert_ne!(identity(&app, image, "ready"), 0);
            let told = info(&mut desk, &mut app, image);
            assert!(told.contains(&("primaries_named".into(), vec![6])));

            // It can be given back as it is.
            let args = vec![A::O(image), A::U(0)];
            app.call(object, "set_image_description", args);
            app.call(one, "commit", vec![]);
            desk.roundtrip(&mut app);
            let id = desk.only_surface();
            let said = desk.host.clients.said(id, |s| s.colors.clone());
            let has = (HDR(), RenderingIntent::Perceptual);
            assert_eq!(said, Some(Some(has)));
        }
    }
}

#[test]
fn who_does_not_wait_for_the_answer_gets_none() {
    let mut desk = Desk::new();
    let mut app = desk.app();
    let manager = bind(&mut app, 2);
    let surface = app.surface();
    let args = vec![A::O(surface)];
    let feedback = app.call(manager, "get_surface_feedback", args);
    let image = app.call(feedback, "get_preferred", vec![]);
    app.call(image, "destroy", vec![]);
    desk.roundtrip(&mut app);
    let (_, id) = asked(&mut desk);
    desk.host.clients.prefer_colors(id, HDR());

    // Before the answer it is not ready.
    let image = app.call(feedback, "get_preferred", vec![]);
    app.call(image, "get_information", vec![]);
    desk.refuses(&mut app, "wp_image_description_v1 error 0");
    let (_, id) = asked(&mut desk);
    desk.host.clients.prefer_colors(id, HDR());
    desk.is_as_new();
}

#[test]
fn the_objects_go_in_any_order() {
    for order in orders() {
        let mut desk = Desk::new();
        desk.screens(&[screen(1)]);
        let mut app = desk.app();
        let manager = bind(&mut app, 2);
        let (screen_colors, _) = of_screen(&mut app, manager, 0);
        let image = app.call(screen_colors, "get_image_description", vec![]);
        app.call(image, "get_information", vec![]);
        desk.roundtrip(&mut app);
        for at in order {
            let object = [manager, screen_colors, image][at];
            app.call(object, "destroy", vec![]);
            desk.roundtrip(&mut app);
        }
        desk.screens(&[hdr(1)]);
        desk.roundtrip(&mut app);
        assert_eq!(app.count(screen_colors, "image_description_changed"), 0);
        desk.screens(&[]);
        desk.crash(app);
    }
    // An app that asks and is gone at once.
    let mut desk = Desk::new();
    let mut app = desk.app();
    let manager = bind(&mut app, 2);
    app.call(manager, "create_parametric_creator", vec![]);
    let (surface, _) = surface(&mut app, manager);
    let args = vec![A::O(surface)];
    let feedback = app.call(manager, "get_surface_feedback", args);
    app.call(feedback, "get_preferred", vec![]);
    plain(&mut app, manager);
    desk.roundtrip(&mut app);
    desk.crash(app);
    desk.is_as_new();
}
