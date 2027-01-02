//! Monitors that come and go.

use poise_harness::HeadlessCompositor;
use poise_harness::common::run;
use poise_harness::on_card::OnCard;
use poise_kms::fake::{FakeCard, Model, Monitor};

fn monitor(serial: &str) -> Option<Monitor> {
    Some(Monitor {
        serial: serial.to_owned(),
        ..Monitor::default()
    })
}

/// The ports with a picture.
fn lit(on: &OnCard) -> Vec<&'static str> {
    let ports = ["DP-1", "DP-2", "DP-3"];
    ports.into_iter().filter(|p| on.seen(p).is_some()).collect()
}

/// The card has two CRTCs. The third monitor stays dark and is listed, and the others are as if it
/// were not there. It lights when one of them goes.
#[test]
fn three_monitors_on_two_crtcs_light_two() {
    for at_the_start in [true, false] {
        let what = format!("there from the start: {at_the_start}");
        let card = FakeCard::new(Model::Full);
        let third = card.add_connector();
        if at_the_start {
            card.plug(third, monitor("3"));
        }
        let on = OnCard::start_with(card, HeadlessCompositor::plain_config());
        if !at_the_start {
            on.stage.plug(third, monitor("3"));
            on.refresh(3);
        }
        assert_eq!(lit(&on), ["DP-1", "DP-2"], "{what}");
        let told = on.get_outputs();
        let told = told.iter().find(|o| o.name == "DP-3");
        assert!(told.is_some_and(|o| !o.active), "{what}: it is listed");

        let mut app = on.window("app");
        for command in ["output DP-1 scale 1.25", "reload", "output * scale 1"] {
            run(&on, command);
            on.refresh(3);
            assert_eq!(lit(&on), ["DP-1", "DP-2"], "{what}: {command}");
            on.draws_again(&mut app, 2);
        }
        let reply = on.run_command("output DP-3 enable");
        on.refresh(3);
        assert_eq!(lit(&on), ["DP-1", "DP-2"], "{what}: {reply}");

        on.stage.plug(on.stage.card().connector("DP-2"), None);
        on.refresh(5);
        assert_eq!(lit(&on), ["DP-1", "DP-3"], "{what}: one goes");
        run(&on, "output DP-3 disable");
        on.stage
            .plug(on.stage.card().connector("DP-2"), monitor("2"));
        on.refresh(5);
        assert_eq!(lit(&on), ["DP-1", "DP-2"], "{what}: it is off by command");
    }
}
