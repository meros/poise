//! `zwlr_output_power_manager_v1`, as `wlopm` uses it: screens that go off and on, and who hears of it.

use poise_config::sway::parse_sway_config;
use poise_harness::HeadlessCompositor;
use poise_harness::common::{run, still_config};
use poise_harness::hosted::HostedDesk;
use poise_harness::raw_client::{A, RawClient};
use poise_ipc::IpcOutput;

const OFF: u32 = 0;
const ON: u32 = 1;

/// The control of every screen, by the name of the screen.
fn controls(app: &mut RawClient) -> Vec<(String, u32)> {
    let manager = app.global("zwlr_output_power_manager_v1");
    let screens = app.globals["wl_output"].clone();
    let ask = |(name, version)| {
        let screen = app.bind("wl_output", name, version);
        let control = app.call(manager, "get_output_power", vec![A::O(screen)]);
        app.roundtrip();
        let port = app.of(screen, "name").next().expect("a name").text(0);
        (port, control)
    };
    let mut all: Vec<_> = screens.into_iter().map(ask).collect();
    all.sort();
    all
}

fn modes(app: &RawClient, control: u32) -> Vec<u32> {
    app.of(control, "mode").map(|e| e.word(0)).collect()
}

#[track_caller]
fn hears(app: &mut RawClient, control: u32, all: &[u32]) {
    app.wait(|a| a.count(control, "mode") >= all.len());
    assert_eq!(modes(app, control), all);
}

fn lit(outputs: &[IpcOutput]) -> Vec<(&str, bool)> {
    let mut all: Vec<_> = outputs.iter().map(|o| (&*o.name, o.power)).collect();
    all.sort_unstable();
    all
}

/// What `wlopm`, `wlopm --off '*'` and `wlopm --toggle` do.
#[test]
fn a_program_lists_the_screens_and_turns_them_off_and_on() {
    let comp = HeadlessCompositor::start_with_two_outputs(640, 360, still_config());
    let mut app = RawClient::connect(&comp.wayland_socket);
    let all = controls(&mut app);
    let [(first, one), (second, two)] = &all[..] else {
        panic!("{all:?}");
    };
    assert_eq!((&**first, &**second), ("HEADLESS-1", "HEADLESS-2"));
    hears(&mut app, *one, &[ON]);
    hears(&mut app, *two, &[ON]);

    app.call(*two, "set_mode", vec![A::U(OFF)]);
    hears(&mut app, *two, &[ON, OFF]);
    let seen = comp.get_outputs();
    assert_eq!(lit(&seen), [("HEADLESS-1", true), ("HEADLESS-2", false)]);
    app.call(*one, "set_mode", vec![A::U(OFF)]);
    app.call(*two, "set_mode", vec![A::U(ON)]);
    hears(&mut app, *one, &[ON, OFF]);
    hears(&mut app, *two, &[ON, OFF, ON]);
    let seen = comp.get_outputs();
    assert_eq!(lit(&seen), [("HEADLESS-1", false), ("HEADLESS-2", true)]);
}

#[test]
fn a_change_by_command_or_by_the_lid_is_told() {
    let lid = "bindswitch --reload --locked lid:on output HEADLESS-1 power off\n\
               bindswitch --reload --locked lid:off output HEADLESS-1 power on\n";
    let comp = HeadlessCompositor::start_with_config(1280, 720, parse_sway_config(lid));
    let mut app = RawClient::connect(&comp.wayland_socket);
    let control = controls(&mut app)[0].1;
    run(&comp, "output * power off");
    hears(&mut app, control, &[ON, OFF]);
    run(&comp, "output HEADLESS-1 dpms toggle");
    hears(&mut app, control, &[ON, OFF, ON]);
    comp.run_command("poise_switch lid:on");
    hears(&mut app, control, &[ON, OFF, ON, OFF]);
    comp.run_command("poise_switch lid:off");
    hears(&mut app, control, &[ON, OFF, ON, OFF, ON]);

    // Who comes while it is off hears that first.
    run(&comp, "output * power off");
    let mut late = RawClient::connect(&comp.wayland_socket);
    let late_control = controls(&mut late)[0].1;
    hears(&mut late, late_control, &[OFF]);
}

/// With the lid bound to `disable`, as most configs have it, the screen is gone for the apps.
#[test]
fn a_screen_that_the_lid_disables_is_told_as_gone() {
    let lid = "bindswitch --reload --locked lid:on output HEADLESS-1 disable\n\
               bindswitch --reload --locked lid:off output HEADLESS-1 enable\n";
    let comp = HeadlessCompositor::start_with_two_outputs(640, 360, parse_sway_config(lid));
    let mut app = RawClient::connect(&comp.wayland_socket);
    let all = controls(&mut app);
    comp.run_command("poise_switch lid:on");
    app.expect(all[0].1, "failed");
    // It can still be asked, and does nothing.
    app.call(all[0].1, "set_mode", vec![A::U(OFF)]);
    app.call(all[0].1, "destroy", vec![]);
    app.roundtrip();
    assert_eq!(modes(&app, all[1].1), [ON], "the other one stays");
    comp.run_command("poise_switch lid:off");
    assert!(app.wait(|a| a.globals["wl_output"].len() == 2));
    let again = controls(&mut app);
    hears(&mut app, again[0].1, &[ON]);
}

/// Run a command that must succeed.
#[track_caller]
fn tell(desk: &HostedDesk, command: &str) {
    let reply = desk.command(command);
    assert!(!reply.contains("\"success\": false"), "{command}: {reply}");
}

/// A switch keeps what is off. What an app once asked for does not come again: somebody else may have
/// changed it since.
#[test]
fn it_goes_on_over_a_live_switch() {
    let desk = HostedDesk::start_with(&["--probation", "0"], &["--second-output"]);
    let mut app = RawClient::connect(&desk.wayland_socket);
    let all = controls(&mut app);
    let (one, two) = (all[0].1, all[1].1);
    app.call(one, "set_mode", vec![A::U(OFF)]);
    app.call(two, "set_mode", vec![A::U(OFF)]);
    hears(&mut app, two, &[ON, OFF]);
    tell(&desk, "output HEADLESS-2 power on");
    hears(&mut app, two, &[ON, OFF, ON]);
    let dark = |desk: &HostedDesk| {
        let seen = desk.ipc().get_outputs_json().expect("outputs");
        let outputs: Vec<IpcOutput> = serde_json::from_str(&seen).expect("JSON");
        let dark = lit(&outputs).into_iter().filter(|o| !o.1);
        dark.map(|o| o.0.to_owned()).collect::<Vec<_>>()
    };
    for _ in 0..2 {
        desk.wait_until_saved();
        desk.kill_and_wait();
        app.roundtrip();
        assert_eq!(dark(&desk), ["HEADLESS-1"]);
        for control in [one, two] {
            assert_eq!(app.count(control, "failed"), 0);
        }
        assert_eq!(modes(&app, one).last(), Some(&OFF));
        assert_eq!(modes(&app, two).last(), Some(&ON));
    }
    // The same object goes on working.
    app.call(one, "set_mode", vec![A::U(ON)]);
    assert!(app.wait(|a| modes(a, one).last() == Some(&ON)));
    tell(&desk, "output HEADLESS-2 power off");
    assert!(app.wait(|a| modes(a, two).last() == Some(&OFF)));
    assert_eq!(dark(&desk), ["HEADLESS-2"]);
}
