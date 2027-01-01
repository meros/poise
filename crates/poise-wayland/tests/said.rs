//! What holds for every protocol with which an app says something of a surface: it has one object
//! for that, and what it says counts from the surface's commit on.

use std::sync::Arc;

use fussy::client::{A, RawClient};
use poise_types::SurfaceId;
use poise_wayland::{Coding, ContentType, Said};

use crate::support::{Desk, orders};

struct Extra {
    manager: &'static str,
    get: &'static str,
    /// Of the manager, for a second object.
    taken: u32,
    say: &'static str,
    args: fn() -> Vec<A<'static>>,
    change: fn(&mut Said),
    /// The object's error once the surface is gone, and whether `destroy` is one too.
    /// `None`: nothing happens.
    gone: Option<(&'static str, bool)>,
}

const EXTRAS: [Extra; 6] = [
    Extra {
        manager: "wp_content_type_manager_v1",
        get: "get_surface_content_type",
        taken: 0,
        say: "set_content_type",
        args: || vec![A::U(2)],
        change: |said| said.content = ContentType::Video,
        gone: None,
    },
    Extra {
        manager: "wp_alpha_modifier_v1",
        get: "get_surface",
        taken: 0,
        say: "set_multiplier",
        args: || vec![A::U(0x7fff_ffff)],
        change: |said| said.alpha = 0.5,
        gone: Some(("wp_alpha_modifier_surface_v1 error 0", true)),
    },
    Extra {
        manager: "wp_tearing_control_manager_v1",
        get: "get_tearing_control",
        taken: 0,
        say: "set_presentation_hint",
        args: || vec![A::U(1)],
        change: |said| said.tears = true,
        gone: None,
    },
    Extra {
        manager: "wp_color_representation_manager_v1",
        get: "get_surface",
        taken: 1,
        say: "set_coefficients_and_range",
        args: || vec![A::U(1), A::U(1)],
        change: |said| said.coding = Some(Coding::Rgb),
        gone: Some(("wp_color_representation_surface_v1 error 4", false)),
    },
    Extra {
        manager: "ext_background_effect_manager_v1",
        get: "get_background_effect",
        taken: 0,
        say: "set_blur_region",
        args: || vec![A::O(0)],
        change: |said| said.blur = Some(Arc::default()),
        gone: Some(("ext_background_effect_surface_v1 error 0", false)),
    },
    Extra {
        manager: "wlrfx_background_effect_shape_manager_v1",
        get: "get_shape",
        taken: 0,
        say: "set_shapes",
        args: || vec![A::Bytes(vec![])],
        change: |said| said.shapes = Some(Arc::default()),
        gone: Some(("wlrfx_background_effect_shape_v1 error 2", true)),
    },
];

impl Extra {
    fn object(&self, app: &mut RawClient, surface: u32) -> u32 {
        let manager = app.global(self.manager);
        app.call(manager, self.get, vec![A::O(surface)])
    }

    fn say(&self, app: &mut RawClient, object: u32) {
        app.call(object, self.say, (self.args)());
    }

    fn said(&self) -> Said {
        let mut said = Said::default();
        (self.change)(&mut said);
        said
    }
}

/// What counts now. That nothing was ever said is the same as saying the usual.
fn said(desk: &Desk, surface: SurfaceId) -> Said {
    let said = desk.host.clients.said(surface, Clone::clone);
    said.unwrap_or_default()
}

#[test]
fn it_counts_from_the_commit_on() {
    for extra in &EXTRAS {
        let mut desk = Desk::new();
        let mut app = desk.app();
        let surface = app.surface();
        app.call(surface, "commit", vec![]);
        desk.roundtrip(&mut app);
        let object = extra.object(&mut app, surface);
        extra.say(&mut app, object);
        desk.roundtrip(&mut app);
        let id = desk.only_surface();
        assert_eq!(said(&desk, id), Said::default(), "{}", extra.say);
        app.call(surface, "commit", vec![]);
        desk.roundtrip(&mut app);
        assert_eq!(said(&desk, id), extra.said());

        app.call(object, "destroy", vec![]);
        desk.roundtrip(&mut app);
        assert_eq!(said(&desk, id), extra.said(), "until the commit");
        app.call(surface, "commit", vec![]);
        desk.roundtrip(&mut app);
        assert_eq!(said(&desk, id), Said::default());
    }
}

/// A part of a window that moves together with it shows nothing of its own before the window does.
#[test]
fn a_synced_part_waits_for_its_window() {
    for extra in &EXTRAS {
        let mut desk = Desk::new();
        let mut app = desk.app();
        let (window, part) = (app.surface(), app.surface());
        let subcompositor = app.global("wl_subcompositor");
        app.call(
            subcompositor,
            "get_subsurface",
            vec![A::O(part), A::O(window)],
        );
        let object = extra.object(&mut app, part);
        extra.say(&mut app, object);
        app.call(part, "commit", vec![]);
        // Said after the commit, so it is not for the picture that the window waits for.
        app.call(object, "destroy", vec![]);
        desk.roundtrip(&mut app);
        let id = desk.only_surface();
        assert_eq!(said(&desk, id), Said::default(), "{}", extra.say);
        app.call(window, "commit", vec![]);
        desk.roundtrip(&mut app);
        assert_eq!(said(&desk, id), extra.said(), "{}", extra.say);
    }
}

#[test]
fn a_surface_has_one_at_a_time() {
    for extra in &EXTRAS {
        let mut desk = Desk::new();
        let mut app = desk.app();
        let (one, other) = (app.surface(), app.surface());
        let object = extra.object(&mut app, one);
        extra.object(&mut app, other);
        app.call(object, "destroy", vec![]);
        extra.object(&mut app, one);
        desk.roundtrip(&mut app);
        extra.object(&mut app, one);
        desk.refuses(
            &mut app,
            &format!("{} error {}", extra.manager, extra.taken),
        );
        desk.is_as_new();
    }
}

#[test]
fn the_surface_goes_first() {
    for extra in &EXTRAS {
        for destroy in [false, true] {
            let mut desk = Desk::new();
            let mut app = desk.app();
            let surface = app.surface();
            let object = extra.object(&mut app, surface);
            app.call(surface, "destroy", vec![]);
            desk.roundtrip(&mut app);
            if destroy {
                app.call(object, "destroy", vec![]);
            } else {
                extra.say(&mut app, object);
            }
            match extra.gone {
                Some((error, also_destroy)) if also_destroy || !destroy => {
                    desk.refuses(&mut app, error);
                }
                _ => desk.roundtrip(&mut app),
            }
        }
    }
}

#[test]
fn the_objects_go_in_any_order() {
    for extra in &EXTRAS {
        let mut desk = Desk::new();
        // The object last is a mistake with some.
        let all = orders().into_iter();
        for order in all.filter(|o| o[2] != 2 && o[1..] != [2, 0]) {
            let mut app = desk.app();
            let manager = app.global(extra.manager);
            let surface = app.surface();
            let object = extra.object(&mut app, surface);
            extra.say(&mut app, object);
            app.call(surface, "commit", vec![]);
            for at in order {
                app.call([manager, surface, object][at], "destroy", vec![]);
                desk.roundtrip(&mut app);
                if at == 0 && app.live().contains_key(&object) {
                    extra.say(&mut app, object);
                    desk.roundtrip(&mut app);
                }
            }
            desk.is_as_new();
        }
        let mut app = desk.app();
        let surface = app.surface();
        let object = extra.object(&mut app, surface);
        extra.say(&mut app, object);
        desk.roundtrip(&mut app);
        desk.crash(app);
        desk.is_as_new();
    }
}
