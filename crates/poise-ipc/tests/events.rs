//! Every event we send must decode with the types of swayipc: a missing field ends the event
//! stream of the client.

use poise_ipc::{EventType, IpcRouter};
use poise_math::{Rect, Size};
use poise_wm::{WindowId, WmEvent, WmState};
use swayipc_types::{
    BindingEvent, ModeEvent, Node, NodeLayout, NodeType, OutputEvent, TickEvent, WindowChange,
    WindowEvent, WorkspaceChange, WorkspaceEvent,
};

#[derive(Debug)]
enum Event {
    Window(Box<WindowEvent>),
    Workspace(Box<WorkspaceEvent>),
    Other,
}

fn parse<T: serde::de::DeserializeOwned>(payload: &[u8]) -> T {
    serde_json::from_slice(payload)
        .unwrap_or_else(|e| panic!("{e}: {}", String::from_utf8_lossy(payload)))
}

/// Encode `events` as one batch and decode them as a client does.
fn decode(wm: &WmState, events: &[WmEvent]) -> Vec<Event> {
    IpcRouter::encode_wm_events(events, wm, None)
        .iter()
        .map(|(event_type, msg)| {
            assert_eq!(msg.msg_type, *event_type as u32);
            let payload = &msg.payload;
            match event_type {
                EventType::Window => return Event::Window(parse(payload)),
                EventType::Workspace => {
                    let event: Box<WorkspaceEvent> = parse(payload);
                    let reload = event.change == WorkspaceChange::Reload;
                    assert_eq!(event.current.is_none(), reload, "only `reload` has none");
                    return Event::Workspace(event);
                }
                EventType::Mode => drop(parse::<ModeEvent>(payload)),
                EventType::Binding => drop(parse::<BindingEvent>(payload)),
                EventType::Output => drop(parse::<OutputEvent>(payload)),
                EventType::Tick => drop(parse::<TickEvent>(payload)),
                other => panic!("unexpected event {other:?}"),
            }
            Event::Other
        })
        .collect()
}

fn windows(events: &[Event], change: WindowChange) -> Vec<&Node> {
    events
        .iter()
        .filter_map(|e| match e {
            Event::Window(e) if e.change == change => Some(&e.container),
            _ => None,
        })
        .collect()
}

fn workspaces(events: &[Event], change: WorkspaceChange) -> Vec<&Node> {
    events
        .iter()
        .filter_map(|e| match e {
            Event::Workspace(e) if e.change == change => e.current.as_ref(),
            _ => None,
        })
        .collect()
}

fn find(node: &Node, id: i64) -> Option<&Node> {
    if node.id == id {
        return Some(node);
    }
    let mut children = node.nodes.iter().chain(&node.floating_nodes);
    children.find_map(|n| find(n, id))
}

fn session() -> WmState {
    let mut wm = WmState::new();
    wm.add_output("HEADLESS-1", Rect::new(0.0, 0.0, 1280.0, 720.0), 1.0);
    wm
}

fn open(wm: &mut WmState, app_id: &str) -> WindowId {
    wm.open_window("title", app_id).0
}

fn run(wm: &mut WmState, line: &str) -> Vec<WmEvent> {
    let (events, results) = wm.run_commands(line);
    assert!(results.iter().all(Result::is_ok), "{line}: {results:?}");
    events
}

#[test]
fn close_has_the_window_as_it_was_in_the_tree() {
    for setup in [
        "mark m",
        "layout tabbed",
        "floating enable",
        "fullscreen enable",
    ] {
        let mut wm = session();
        open(&mut wm, "other");
        let window = open(&mut wm, "foot");
        run(&mut wm, setup);
        let tree = poise_ipc::types::serialize_tree(&wm);
        let tree: Node = parse(&serde_json::to_vec(&tree).expect("json"));
        let id = poise_ipc::types::node_ipc_id(&wm, wm.window_to_node[&window]);
        let before = find(&tree, id as i64).expect("the window in get_tree");

        let closed = wm.close_window(window);
        let events = decode(&wm, &closed);
        let [last] = windows(&events, WindowChange::Close)[..] else {
            panic!("one close event: {events:?}");
        };
        let json = |node: &Node| serde_json::to_value(node).expect("json");
        assert_eq!(json(last), json(before), "{setup}");
        assert!(last.focused);
    }
}

#[test]
fn no_window_event_says_that_nothing_has_the_focus() {
    let mut wm = session();
    let window = open(&mut wm, "foot");
    let switched = run(&mut wm, "workspace 2");
    assert!(switched.contains(&WmEvent::FocusChanged { window: None }));
    let events = decode(&wm, &switched);
    assert!(windows(&events, WindowChange::Focus).is_empty());
    assert_eq!(workspaces(&events, WorkspaceChange::Focus).len(), 1);

    run(&mut wm, "workspace 1");
    let closed = wm.close_window(window);
    let events = decode(&wm, &closed);
    assert_eq!(windows(&events, WindowChange::Close).len(), 1);
    assert!(windows(&events, WindowChange::Focus).is_empty());
}

#[test]
fn empty_has_the_workspace_that_went_away() {
    let mut wm = session();
    run(&mut wm, "workspace 1:t1a");
    let switched = run(&mut wm, "workspace 2");
    let events = decode(&wm, &switched);
    let [gone] = workspaces(&events, WorkspaceChange::Empty)[..] else {
        panic!("one empty event: {events:?}");
    };
    assert_eq!(gone.name.as_deref(), Some("1:t1a"));
    assert_eq!(gone.num, Some(1));
    assert_eq!(gone.output.as_deref(), Some("HEADLESS-1"));
    assert_eq!(gone.node_type, NodeType::Workspace);
    assert_eq!(gone.layout, NodeLayout::SplitH);
    assert_eq!((gone.rect.width, gone.rect.height), (1280, 720));
    assert!(!gone.focused);
    let [current] = workspaces(&events, WorkspaceChange::Focus)[..] else {
        panic!("one focus event: {events:?}");
    };
    assert_ne!(gone.id, current.id);
}

/// The backend sends the events of a whole loop iteration with the state at its end.
#[test]
fn events_about_what_the_same_batch_removed_have_its_node() {
    let mut wm = session();
    open(&mut wm, "stays");
    let batch = run(&mut wm, "workspace 5; rename workspace to 6; workspace 1");
    let events = decode(&wm, &batch);
    let gone = workspaces(&events, WorkspaceChange::Empty)[0].id;
    assert_eq!(workspaces(&events, WorkspaceChange::Focus)[0].id, gone);
    assert_eq!(workspaces(&events, WorkspaceChange::Rename)[0].id, gone);

    let (window, mut batch) = wm.open_window("short", "lived");
    batch.extend(run(&mut wm, "mark m"));
    batch.extend(wm.close_window(window));
    let events = decode(&wm, &batch);
    let gone = windows(&events, WindowChange::Close)[0].id;
    for change in [WindowChange::New, WindowChange::Focus, WindowChange::Mark] {
        assert_eq!(windows(&events, change)[0].id, gone, "{change:?}");
    }
}

/// Bars and shells that set something with commands set it again when they hear this.
#[test]
fn a_reload_is_the_workspace_event_that_sway_sends() {
    let mut wm = session();
    let events = run(&mut wm, "reload");
    let events = decode(&wm, &events);
    let [Event::Workspace(event)] = &events[..] else {
        panic!("{events:?}");
    };
    assert_eq!(event.change, WorkspaceChange::Reload);
    assert!(event.old.is_none());
}

#[test]
fn every_event_of_a_session_decodes() {
    let mut wm = session();
    let mut log = Vec::new();
    let mut step = |wm: &WmState, events: Vec<WmEvent>| {
        // Both as they come and late, when later steps have changed the tree.
        decode(wm, &events);
        log.extend(events);
        decode(wm, &log);
    };
    let (output, events) = wm.add_output("HEADLESS-2", Rect::new(1280.0, 0.0, 1280.0, 720.0), 1.0);
    step(&wm, events);
    let mut ids = Vec::new();
    for app in ["a", "b", "c"] {
        let (window, events) = wm.open_window(app, app);
        ids.push(window);
        step(&wm, events);
    }
    for line in [
        "splitv; mark m; floating toggle; floating toggle; fullscreen; fullscreen",
        "move scratchpad; scratchpad show; move scratchpad",
        "focus parent; layout tabbed",
        "workspace 7; workspace 8; workspace 1",
        "move container to workspace 9; workspace 9; rename workspace to nine",
        "move workspace to output right; workspace 4; nop hello",
        "mode resize; mode default",
        "reload",
    ] {
        let events = run(&mut wm, line);
        step(&wm, events);
    }
    step(&wm, vec![WmEvent::OverviewToggled]);
    for window in ids {
        let events = wm.close_window(window);
        step(&wm, events);
    }
    let size = Size::new(800.0, 600.0);
    let agent = wm.create_agent_workspace("agent-1", "me", size);
    step(&wm, agent.expect("created").1);
    let destroyed = wm.destroy_agent_workspace("agent-1");
    step(&wm, destroyed.expect("destroyed"));
    let events = wm.remove_output(output);
    step(&wm, events);
}

#[test]
fn workspace_focus_populates_old_node_for_live_and_empty_workspaces() {
    let mut wm = session();
    let _w1 = open(&mut wm, "foot");
    let switched_to_2 = run(&mut wm, "workspace 2");
    let events = decode(&wm, &switched_to_2);
    let ws_ev = events
        .iter()
        .find_map(|e| match e {
            Event::Workspace(w) if w.change == WorkspaceChange::Focus => Some(w),
            _ => None,
        })
        .expect("workspace focus event");
    assert_eq!(ws_ev.current.as_ref().unwrap().name.as_deref(), Some("2"));
    assert_eq!(
        ws_ev
            .old
            .as_ref()
            .expect("old workspace populated")
            .name
            .as_deref(),
        Some("1")
    );

    // Switching back from empty workspace 2 reaps 2, yet `old` still carries workspace 2's node!
    let switched_to_1 = run(&mut wm, "workspace 1");
    let events_back = decode(&wm, &switched_to_1);
    let ws_back = events_back
        .iter()
        .find_map(|e| match e {
            Event::Workspace(w) if w.change == WorkspaceChange::Focus => Some(w),
            _ => None,
        })
        .expect("workspace focus back");
    assert_eq!(ws_back.current.as_ref().unwrap().name.as_deref(), Some("1"));
    assert_eq!(
        ws_back
            .old
            .as_ref()
            .expect("old populated even when empty workspace was reaped")
            .name
            .as_deref(),
        Some("2")
    );
}

#[test]
fn send_tick_broadcasts_tick_event_and_nop_does_not_hardcode_mod4_space() {
    use poise_ipc::{IpcMessage, IpcSessionInfo, MessageType};

    let mut wm = session();
    let tick_msg = IpcMessage::new(MessageType::SendTick, b"hello-tick".to_vec());
    let outcome =
        IpcRouter::handle_message(&tick_msg, &mut wm, &IpcSessionInfo::default()).expect("tick");
    let reply: serde_json::Value = serde_json::from_slice(&outcome.reply.payload).unwrap();
    assert_eq!(reply["success"], true);

    let encoded = IpcRouter::encode_wm_events(&outcome.wm_events, &wm, None);
    assert_eq!(encoded.len(), 1);
    assert_eq!(encoded[0].0, EventType::Tick);
    let tick: TickEvent = parse(&encoded[0].1.payload);
    assert!(!tick.first);
    assert_eq!(tick.payload, "hello-tick");

    // IPC `nop foo` must NOT fake `Mod4` + `space`.
    let ipc_nop = run(&mut wm, "nop foo");
    let encoded_nop = IpcRouter::encode_wm_events(&ipc_nop, &wm, None);
    assert_eq!(encoded_nop[0].0, EventType::Binding);
    let b_ipc: BindingEvent = parse(&encoded_nop[0].1.payload);
    assert!(b_ipc.binding.event_state_mask.is_empty());
    assert_eq!(b_ipc.binding.symbol, None);

    // Keybinding-triggered `nop bar` carries the real modifier mask and keysym.
    wm.active_binding_trigger = Some(poise_wm::BindingEventInfo::keyboard(
        vec!["Mod1".to_string(), "Shift".to_string()],
        0,
        Some("Return".to_string()),
    ));
    let bound_nop = run(&mut wm, "nop bar");
    wm.active_binding_trigger = None;
    let encoded_bound = IpcRouter::encode_wm_events(&bound_nop, &wm, None);
    let b_key: BindingEvent = parse(&encoded_bound[0].1.payload);
    assert_eq!(b_key.binding.event_state_mask, vec!["Mod1", "Shift"]);
    assert_eq!(b_key.binding.symbol.as_deref(), Some("Return"));
}

#[test]
fn real_border_width_inputs_and_seats_reported_over_ipc() {
    use poise_ipc::{IpcMessage, IpcSessionInfo, MessageType};

    let mut wm = session();
    wm.border_width = 4.0;
    wm.seat_name = "seat-custom".to_string();
    wm.input_devices = vec![
        poise_wm::InputDeviceInfo {
            identifier: "10:20:Real-Kbd".to_string(),
            name: "Real Kbd".to_string(),
            input_type: "keyboard".to_string(),
            vendor: 10,
            product: 20,
            repeat_delay: Some(180),
            repeat_rate: Some(45),
            natural_scroll: None,
            accel_profile: None,
            pointer_accel: None,
            tap: None,
            dwt: None,
            middle_emulation: None,
            click_method: None,
            scroll_factor: None,
        },
        poise_wm::InputDeviceInfo {
            identifier: "30:40:Touchscreen".to_string(),
            name: "Touchscreen".to_string(),
            input_type: "touch".to_string(),
            vendor: 30,
            product: 40,
            repeat_delay: None,
            repeat_rate: None,
            natural_scroll: None,
            accel_profile: None,
            pointer_accel: None,
            tap: None,
            dwt: None,
            middle_emulation: None,
            click_method: None,
            scroll_factor: None,
        },
    ];
    let _w = open(&mut wm, "foot");
    let tree = poise_ipc::types::serialize_tree(&wm);
    let tree: Node = parse(&serde_json::to_vec(&tree).unwrap());
    let win_node = &tree.nodes[1].nodes[0].nodes[0];
    assert_eq!(win_node.current_border_width, 4);

    let layouts = vec!["English (US)".to_string()];
    let info = IpcSessionInfo {
        xkb_layouts: &layouts,
        ..IpcSessionInfo::default()
    };
    let inputs_out = IpcRouter::handle_message(
        &IpcMessage::new(MessageType::GetInputs, Vec::new()),
        &mut wm,
        &info,
    )
    .unwrap();
    let inputs: Vec<swayipc_types::Input> = parse(&inputs_out.reply.payload);
    assert_eq!(inputs.len(), 2);
    assert_eq!(inputs[0].identifier, "10:20:Real-Kbd");
    assert_eq!(inputs[0].vendor, Some(10));
    assert_eq!(inputs[0].product, Some(20));
    let raw_inputs: Vec<serde_json::Value> = parse(&inputs_out.reply.payload);
    assert_eq!(raw_inputs[0]["repeat_delay"], 180);
    assert_eq!(raw_inputs[0]["repeat_rate"], 45);

    let seats_out = IpcRouter::handle_message(
        &IpcMessage::new(MessageType::GetSeats, Vec::new()),
        &mut wm,
        &info,
    )
    .unwrap();
    let seats: Vec<swayipc_types::Seat> = parse(&seats_out.reply.payload);
    assert_eq!(seats.len(), 1);
    assert_eq!(seats[0].name, "seat-custom");
    // keyboard (2) | touch (4) = 6
    assert_eq!(seats[0].capabilities, 6);
    assert_eq!(seats[0].devices.len(), 2);
}
