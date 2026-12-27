//! Tier 3: real clients on a dwindle workspace are told the halves they get.

use std::time::Duration;

use poise_harness::common::{flat_config, run};
use poise_harness::{HeadlessCompositor, WaylandTestClient};

fn open(comp: &HeadlessCompositor, name: &str, size: (i32, i32)) -> WaylandTestClient {
    let mut client = WaylandTestClient::connect(&comp.wayland_socket);
    client.open_toplevel(name, name);
    draw_at(&mut client, size);
    client
}

fn draw_at(client: &mut WaylandTestClient, size: (i32, i32)) {
    assert_eq!(client.wait_for_size(size), size);
    client.commit_solid_shm_buffer(0xFF20_40D0);
    client.pump(Duration::from_millis(60));
}

#[test]
fn clients_are_told_their_half() {
    let comp = HeadlessCompositor::start_with_config(1000, 600, flat_config());
    run(&comp, "poise_engine dwindle");
    let mut a = open(&comp, "a", (1000, 600));
    let mut b = open(&comp, "b", (500, 600));
    draw_at(&mut a, (500, 600));
    // Half of a tall place lies below, unless the user picks a side.
    let c = open(&comp, "c", (500, 300));
    draw_at(&mut b, (500, 300));
    run(&comp, "poise_layout preselect left");
    let mut d = open(&comp, "d", (250, 300));
    // What is beside a closed window fills its place.
    run(&comp, "[title=b] focus");
    drop(c);
    drop(b);
    draw_at(&mut d, (500, 600));
    let _e = open(&comp, "e", (500, 300));
}
