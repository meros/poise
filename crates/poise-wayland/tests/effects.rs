//! `ext_background_effect_v1` and `wlrfx_background_effect_shape_v1`. What holds for all that an app
//! says of a surface: `said.rs`.

use fussy::client::{A, RawClient};
use poise_math::Rect;
use poise_types::InputRegionOp::{Add, Subtract};

use crate::support::Desk;

fn region(app: &mut RawClient, steps: &[(&str, [i32; 4])]) -> u32 {
    let compositor = app.global("wl_compositor");
    let region = app.call(compositor, "create_region", vec![]);
    for (step, rect) in steps {
        app.call(region, step, rect.map(A::I).into());
    }
    region
}

#[test]
fn a_blur_is_where_its_region_was_when_it_was_set() {
    let mut desk = Desk::new();
    let mut app = desk.app();
    let manager = app.global("ext_background_effect_manager_v1");
    desk.roundtrip(&mut app);
    let can = app.of(manager, "capabilities").map(|e| e.word(0));
    assert_eq!(can.collect::<Vec<_>>(), [1], "blur");

    let surface = app.surface();
    let effect = app.call(manager, "get_background_effect", vec![A::O(surface)]);
    let steps = [("add", [0, 0, 90, 50]), ("subtract", [10, 10, 5, 5])];
    let region = region(&mut app, &steps);
    app.call(effect, "set_blur_region", vec![A::O(region)]);
    app.call(region, "add", [500, 500, 1, 1].map(A::I).into());
    app.call(region, "destroy", vec![]);
    app.call(surface, "commit", vec![]);
    desk.roundtrip(&mut app);
    let blur = |desk: &Desk| {
        let said = desk
            .host
            .clients
            .said(desk.only_surface(), |s| s.blur.clone());
        said.expect("it said something").map(|b| b.to_vec())
    };
    let steps = vec![
        Add(Rect::new(0.0, 0.0, 90.0, 50.0)),
        Subtract(Rect::new(10.0, 10.0, 5.0, 5.0)),
    ];
    assert_eq!(blur(&desk), Some(steps));

    // Nowhere is something else than that nothing is said.
    app.call(effect, "set_blur_region", vec![A::O(0)]);
    app.call(surface, "commit", vec![]);
    desk.roundtrip(&mut app);
    assert_eq!(blur(&desk), Some(vec![]));
    app.call(effect, "destroy", vec![]);
    app.call(surface, "commit", vec![]);
    desk.roundtrip(&mut app);
    assert_eq!(blur(&desk), None);
}

#[test]
fn shapes_are_hard_or_soft_or_refused() {
    let fixed = |words: &[i32]| -> Vec<u8> {
        let words = words.iter().map(|w| w * 256);
        words.flat_map(i32::to_ne_bytes).collect()
    };
    let hard = [1, 2, 30, 40, 5, 6, 7, 8];
    let soft = [1, 2, 30, 40, 5, 6, 7, 8, 9];
    for (request, said, feather) in [
        ("set_shapes", fixed(&hard), Ok(0.0)),
        ("set_feathered_shapes", fixed(&soft), Ok(9.0)),
        ("set_shapes", fixed(&soft), Err(0)),
        ("set_feathered_shapes", fixed(&hard), Err(0)),
        ("set_shapes", fixed(&hard.repeat(17)), Err(1)),
        ("set_feathered_shapes", fixed(&soft.repeat(17)), Err(1)),
    ] {
        let mut desk = Desk::new();
        let mut app = desk.app();
        let manager = app.global("wlrfx_background_effect_shape_manager_v1");
        let surface = app.surface();
        let object = app.call(manager, "get_shape", vec![A::O(surface)]);
        app.call(object, request, vec![A::Bytes(said)]);
        app.call(surface, "commit", vec![]);
        match feather {
            Ok(feather) => {
                desk.roundtrip(&mut app);
                let said = desk
                    .host
                    .clients
                    .said(desk.only_surface(), |s| s.shapes.clone());
                let shapes = said.flatten().expect("shapes");
                assert_eq!(shapes.len(), 1);
                assert_eq!(shapes[0].rect, Rect::new(1.0, 2.0, 30.0, 40.0));
                assert_eq!(shapes[0].radii, [5.0, 6.0, 7.0, 8.0]);
                assert_eq!(shapes[0].feather, feather);
            }
            Err(code) => {
                let error = format!("wlrfx_background_effect_shape_v1 error {code}");
                desk.refuses(&mut app, &error);
            }
        }
    }
}
