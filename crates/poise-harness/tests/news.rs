//! What a command did, told to a panel over the socket: the `poise_news` event.

use poise_config::PoiseConfig;
use poise_harness::HeadlessCompositor;
use poise_harness::common::run;
use poise_ipc::IpcClient;
use serde_json::Value;

const CONFIG: &str = "xwayland disable\nbindsym Mod4+d poise_engine dwindle\n";
const SUPER: u32 = 125;
const D: u32 = 32;

fn next(events: &mut IpcClient) -> Value {
    let event = events.next_event().expect("an event");
    serde_json::from_slice(&event.payload).expect("JSON")
}

#[test]
fn a_key_that_changes_the_layout_is_news_and_a_reload_is_not() {
    let config = PoiseConfig::from_sway_config(CONFIG);
    let comp = HeadlessCompositor::start_with_gles(800, 600, config, true);
    let mut events = comp.ipc();
    let reply = events.subscribe(&["poise_news"]).expect("subscribe");
    assert!(reply.contains("true"), "{reply}");

    for (key, down) in [(SUPER, 1), (D, 1), (D, 0), (SUPER, 0)] {
        run(&comp, &format!("poise_key {key} {down}"));
    }
    let news = next(&mut events);
    assert_eq!(news["topic"], "layout");
    assert_eq!(news["text"], "Dwindle");
    assert_eq!(news["by"], "binding");

    // Nothing came in between: the next one is that of the last command.
    run(&comp, "reload");
    run(&comp, "workspace 2");
    run(&comp, "poise_engine manual");
    let news = next(&mut events);
    assert_eq!(
        (&news["workspace"], &news["by"]),
        (&"2".into(), &"command".into())
    );
    assert_eq!(
        (&news["layout"], &news["old"]),
        (&"manual".into(), &"manual".into())
    );
}
