//! Every event we send must decode with the types of swayipc: a missing field ends the event
//! stream of the client.

use poise_ipc::features::FEATURES;
use poise_ipc::{EventType, IpcMessage, IpcRouter, IpcSessionInfo, MessageType};
use poise_math::Rect;
use poise_wm::{WindowId, WmEvent, WmState};
use swayipc_types::{
    BindingEvent, InputEvent, ModeEvent, Node, NodeLayout, NodeType, OutputEvent, TickEvent,
    WindowChange, WindowEvent, WorkspaceChange, WorkspaceEvent,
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
                // Not sway's: swayipc has no type for it, and only who asks for it by name gets it.
                EventType::PoiseOverview => {
                    let event: serde_json::Value = parse(payload);
                    assert!(event["change"] == "open" || event["change"] == "close");
                }
                EventType::Input => drop(parse::<InputEvent>(payload)),
                EventType::PoiseConfig | EventType::PoisePins | EventType::PoiseNews => {
                    drop(parse::<serde_json::Value>(payload))
                }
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

/// Bars that read the workspaces only on `workspace` events, as Noctalia does, need this one.
#[test]
fn urgent_comes_when_a_workspace_becomes_urgent_and_when_it_ends() {
    let urgent = |wm: &WmState, events: &[WmEvent]| -> Vec<(Option<String>, bool)> {
        let events = decode(wm, events);
        workspaces(&events, WorkspaceChange::Urgent)
            .iter()
            .map(|ws| (ws.name.clone(), ws.urgent))
            .collect()
    };
    let one = |name: &str, is: bool| vec![(Some(name.to_string()), is)];
    let mut wm = session();
    open(&mut wm, "a");
    open(&mut wm, "b");
    run(&mut wm, "workspace 2");
    open(&mut wm, "c");

    let events = run(&mut wm, "[app_id=a] urgent enable");
    assert_eq!(urgent(&wm, &events), one("1", true));
    // The workspace is urgent already.
    let events = run(&mut wm, "[app_id=b] urgent enable");
    assert_eq!(urgent(&wm, &events), []);
    let events = run(&mut wm, "[app_id=b] urgent disable");
    assert_eq!(urgent(&wm, &events), []);
    let events = run(&mut wm, "[app_id=a] focus");
    assert_eq!(urgent(&wm, &events), one("1", false));

    // It goes along with the window, also a floating one.
    run(&mut wm, "[app_id=c] floating enable, urgent enable");
    let events = run(&mut wm, "[app_id=c] move container to workspace 3");
    let mut told = urgent(&wm, &events);
    told.sort();
    assert!(told.contains(&(Some("3".to_string()), true)), "{told:?}");
    let window = wm.window_to_node.keys().copied().max().expect("c");
    let events = wm.close_window(window);
    assert!(urgent(&wm, &events).iter().all(|(_, is)| !is));
}

/// As sway's `view_set_urgent`: what is hidden is on no workspace.
#[test]
fn a_window_in_the_scratchpad_marks_no_workspace() {
    let mut wm = session();
    open(&mut wm, "a");
    open(&mut wm, "b");
    run(&mut wm, "[app_id=a] move scratchpad");
    let events = run(&mut wm, "[app_id=a] urgent enable");
    let told = decode(&wm, &events);
    assert_eq!(windows(&told, WindowChange::Urgent).len(), 1);
    assert!(workspaces(&told, WorkspaceChange::Urgent).is_empty());
    let events = run(&mut wm, "[app_id=a] urgent disable");
    assert!(workspaces(&decode(&wm, &events), WorkspaceChange::Urgent).is_empty());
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

/// The `workspace` events as `change name`.
fn workspace_changes(wm: &WmState, events: &[WmEvent]) -> Vec<String> {
    let told = decode(wm, events).into_iter().filter_map(|e| match e {
        Event::Workspace(e) => e.current.map(|ws| {
            let change = format!("{:?}", e.change).to_lowercase();
            format!("{change} {}", ws.name.unwrap_or_default())
        }),
        _ => None,
    });
    told.collect()
}

#[test]
fn a_new_workspace_is_told_before_anything_else_about_it() {
    let mut wm = WmState::new();
    let screen = Rect::new(0.0, 0.0, 1280.0, 720.0);
    let (_, events) = wm.add_output("HEADLESS-1", screen, 1.0);
    assert_eq!(workspace_changes(&wm, &events)[0], "init 1");

    open(&mut wm, "a");
    open(&mut wm, "b");
    let events = run(&mut wm, "workspace 2");
    assert_eq!(workspace_changes(&wm, &events), ["init 2", "focus 2"]);
    assert!(IpcRouter::events_carry_nodes(&events));
    // The one that is there already is not new, and an empty one goes away.
    let events = run(&mut wm, "workspace 1");
    let told = workspace_changes(&wm, &events);
    assert!(!told.iter().any(|t| t.starts_with("init")), "{told:?}");
    // Nor does it have to be shown.
    let events = run(&mut wm, "move container to workspace 3");
    assert_eq!(workspace_changes(&wm, &events), ["init 3"]);
    // Undone it is gone, and done again it is new once more.
    let line = poise_wm::parse_sway_commands("workspace 4").expect("a command");
    wm.apply_transaction("away", line);
    wm.undo().expect("a step to undo");
    let events = wm.redo().expect("a step to redo").events;
    assert_eq!(workspace_changes(&wm, &events)[0], "init 4");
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
    step(&wm, vec![WmEvent::OverviewShown(true)]);
    for window in ids {
        let events = wm.close_window(window);
        step(&wm, events);
    }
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
            set: poise_wm::DeviceSettings {
                repeat_delay: Some(180),
                repeat_rate: Some(45),
                ..Default::default()
            },
            layouts: vec!["English (US)".to_string(), "Swedish".to_string()],
            active_layout: 1,
        },
        poise_wm::InputDeviceInfo {
            identifier: "30:40:Touchscreen".to_string(),
            name: "Touchscreen".to_string(),
            input_type: "touch".to_string(),
            vendor: 30,
            product: 40,
            ..Default::default()
        },
    ];
    let _w = open(&mut wm, "foot");
    let tree = poise_ipc::types::serialize_tree(&wm);
    let tree: Node = parse(&serde_json::to_vec(&tree).unwrap());
    let win_node = &tree.nodes[1].nodes[0].nodes[0];
    assert_eq!(win_node.current_border_width, 4);

    let info = IpcSessionInfo::default();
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
    assert_eq!(raw_inputs[0]["xkb_active_layout_name"], "Swedish");
    assert_eq!(raw_inputs[1].get("libinput"), None);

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

/// The types of the library swayipc take every answer: a field it needs and does not find is an
/// error for the whole answer.
#[test]
fn swayipc_reads_every_answer() {
    use MessageType as M;
    let mut wm = WmState::new();
    let area = Rect::new(0.0, 0.0, 1280.0, 720.0);
    let output = wm.add_output("DP-1", area, 1.0);
    let _w = open(&mut wm, "foot");
    wm.run_commands("mark here");
    wm.disabled_outputs.push(poise_wm::DisabledOutput {
        name: "DP-2".to_string(),
        make: "Maker".to_string(),
        model: "Model".to_string(),
        serial: "1".to_string(),
        modes: Vec::new(),
    });
    let session = IpcSessionInfo {
        config_path: "/home/me/.config/poise/config",
        config_text: "gaps inner 4",
        ..IpcSessionInfo::default()
    };
    let mut ask = |kind, payload: &str| -> Vec<u8> {
        let msg = IpcMessage::new(kind, payload.as_bytes());
        let answer = IpcRouter::handle_message(&msg, &mut wm, &session).expect("an answer");
        answer.reply.payload
    };

    let version: swayipc_types::Version = parse(&ask(M::GetVersion, ""));
    assert_eq!(version.loaded_config_file_name, session.config_path);
    let version: serde_json::Value = parse(&ask(M::GetVersion, ""));
    assert_eq!(version["poise_features"], serde_json::json!(FEATURES));
    let config: swayipc_types::Config = parse(&ask(M::GetConfig, ""));
    assert_eq!(config.config, session.config_text);
    let state: swayipc_types::BindingState = parse(&ask(M::GetBindingState, ""));
    assert_eq!(state.name, "default");
    parse::<Vec<String>>(&ask(M::GetBindingModes, ""));
    parse::<Vec<String>>(&ask(M::GetBarConfig, ""));
    assert_eq!(parse::<Vec<String>>(&ask(M::GetMarks, "")), ["here"]);
    for (kind, payload) in [(M::Subscribe, r#"["window"]"#), (M::SendTick, "hello")] {
        let done: swayipc_types::Success = parse(&ask(kind, payload));
        assert!(done.success, "{kind:?}");
    }
    let done: Vec<swayipc_types::CommandOutcome> = parse(&ask(M::RunCommand, "nop; no_such"));
    assert!(done[0].success && done[0].error.is_none(), "{done:?}");
    assert!(done[1].error.as_ref().expect("an error").parse_error);

    let tree: Node = parse(&ask(M::GetTree, ""));
    let outputs: Vec<swayipc_types::Output> = parse(&ask(M::GetOutputs, ""));
    let workspaces: Vec<swayipc_types::Workspace> = parse(&ask(M::GetWorkspaces, ""));
    assert_eq!((outputs.len(), workspaces.len()), (2, 1));
    // One thing has one id in all answers.
    let in_tree = &tree.nodes[1];
    assert_eq!(outputs[0].id, Some(in_tree.id), "{output:?}");
    assert_eq!(workspaces[0].id, in_tree.nodes[0].id);
    assert_eq!(workspaces[0].focus, in_tree.nodes[0].focus);
    assert_eq!(workspaces[0].layout, in_tree.nodes[0].layout);
    assert!(workspaces[0].focused, "its window has the focus");
    // What the library does not ask for, sway sends too.
    let raw: serde_json::Value = parse(&ask(M::GetWorkspaces, ""));
    assert_eq!(raw[0]["type"], "workspace");
    assert_eq!(raw[0]["nodes"], serde_json::json!([]));
    assert_eq!(raw[0]["fullscreen_mode"], 1);
}

/// Send `payload` as `kind`; the bytes that go to the client.
fn sent(
    wm: &mut WmState,
    session: &IpcSessionInfo<'_>,
    kind: MessageType,
    payload: &str,
) -> String {
    let msg = IpcMessage::new(kind, payload.as_bytes());
    let out = IpcRouter::handle_message(&msg, wm, session).expect("an answer");
    String::from_utf8(out.reply.encode_for_client()[14..].to_vec()).expect("utf-8")
}

/// The right sides are what sway 1.12 sent. Waybar compares the first one as text, and turns all
/// its sway modules off when a byte differs.
#[test]
fn answers_have_the_same_bytes_as_in_sway() {
    use MessageType as M;
    let mut wm = WmState::new();
    let session = IpcSessionInfo {
        binding_modes: &["default", "resize"],
        ..IpcSessionInfo::default()
    };
    let nope = r#"[app_id="nope"] focus"#;
    let refused = r#"[ { "success": false, "parse_error": false, "error": "No matching node." } ]"#;
    let no_bar = r#"{ "success": false, "error": "No bar with that ID" }"#;
    for (kind, payload, expected) in [
        (
            M::Subscribe,
            r#"["workspace","tick"]"#,
            r#"{"success": true}"#,
        ),
        (M::Subscribe, r#"["nosuch"]"#, r#"{"success": false}"#),
        (M::Subscribe, "nojson", r#"{"success": false}"#),
        (M::SendTick, "a", r#"{"success": true}"#),
        (M::Sync, "", r#"{"success": false}"#),
        (M::RunCommand, "nop", r#"[ { "success": true } ]"#),
        (M::RunCommand, nope, refused),
        (M::GetMarks, "", "[ ]"),
        (M::GetBindingModes, "", r#"[ "default", "resize" ]"#),
        (M::GetBindingState, "", r#"{ "name": "default" }"#),
        (M::GetBarConfig, "", "[ ]"),
        (M::GetBarConfig, "bar-0", no_bar),
    ] {
        let got = sent(&mut wm, &session, kind, payload);
        let same: serde_json::Value = serde_json::from_str(&got).expect("json");
        // The order of the keys has no meaning, but the spelling has.
        if kind == M::GetBarConfig && !payload.is_empty() {
            assert_eq!(
                same,
                serde_json::from_str::<serde_json::Value>(expected).expect("json")
            );
        } else {
            assert_eq!(got, expected, "{kind:?} {payload}");
        }
    }
}

/// swayr's daemon ends when a split container has a name: it takes it for a window then.
#[test]
fn split_containers_have_no_name_as_in_sway() {
    let mut wm = WmState::new();
    wm.add_output("DP-1", Rect::new(0.0, 0.0, 1280.0, 720.0), 1.0);
    for (name, then) in [("a", "nop"), ("b", "splitv"), ("c", "splith"), ("d", "nop")] {
        let _ = wm.open_window(name, name);
        let _ = wm.run_commands(then);
    }
    let tree = serde_json::to_value(poise_ipc::types::serialize_tree(&wm)).expect("tree");
    fn splits(node: &serde_json::Value, found: &mut usize) {
        let children = node["nodes"].as_array().expect("nodes");
        if node["type"] == "con" && !children.is_empty() {
            *found += 1;
            assert!(node["name"].is_null(), "{}", node["name"]);
        }
        children.iter().for_each(|n| splits(n, found));
    }
    let mut found = 0;
    splits(&tree, &mut found);
    assert!(found >= 2, "nested splits: {found}");
}

/// Waybar's window title looks only into the workspace that the output of the tree names.
#[test]
fn an_output_in_the_tree_names_the_workspace_it_shows() {
    let mut wm = WmState::new();
    wm.add_output("DP-1", Rect::new(0.0, 0.0, 1280.0, 720.0), 1.0);
    let _ = wm.run_commands("workspace 3");
    let tree = serde_json::to_value(poise_ipc::types::serialize_tree(&wm)).expect("tree");
    let output = &tree["nodes"][1];
    assert_eq!(output["name"], "DP-1");
    assert_eq!(output["current_workspace"], "3");
}

/// The `poise_news` events that `line` sends.
fn news(wm: &mut WmState, line: &str) -> Vec<serde_json::Value> {
    let (events, _) = wm.run_commands(line);
    news_in(wm, &events)
}

fn news_in(wm: &WmState, events: &[WmEvent]) -> Vec<serde_json::Value> {
    let sent = IpcRouter::encode_wm_events(events, wm, None);
    let news = sent
        .iter()
        .filter(|(kind, _)| *kind == EventType::PoiseNews);
    news.map(|(_, msg)| parse(&msg.payload)).collect()
}

#[test]
fn a_chosen_layout_is_news_with_what_it_was_before() {
    let mut wm = session();
    let told = news(&mut wm, "poise_engine dwindle");
    let expected = serde_json::json!({
        "topic": "layout", "text": "Dwindle", "done": true, "by": "command",
        "workspace": "1", "output": wm.outputs.values().next().unwrap().name, "visible": true,
        "layout": "dwindle", "old": "manual", "container": null, "old_container": null, "asked": null,
    });
    assert_eq!(told, [expected]);

    for (line, layout, old, text) in [
        ("poise_engine dwindle", "dwindle", "dwindle", "Dwindle"),
        (
            "poise_engine master",
            "master-stack",
            "dwindle",
            "Master-stack",
        ),
        (
            "poise_engine floating",
            "floating",
            "master-stack",
            "Floating desktop",
        ),
        (
            "poise_engine scrolling",
            "scrolling",
            "floating",
            "Scrolling",
        ),
        ("poise_engine manual", "manual", "scrolling", "Manual"),
    ] {
        let told = news(&mut wm, line);
        assert_eq!(told.len(), 1, "{line}");
        assert_eq!(told[0]["layout"], layout, "{line}");
        assert_eq!(told[0]["old"], old, "{line}");
        assert_eq!(told[0]["text"], text, "{line}");
    }
}

#[test]
fn a_binding_says_that_it_was_one() {
    let mut wm = session();
    wm.active_binding_trigger = Some(poise_wm::BindingEventInfo::keyboard(Vec::new(), 0, None));
    assert_eq!(news(&mut wm, "poise_engine dwindle")[0]["by"], "binding");
}

#[test]
fn a_workspace_that_was_left_again_is_not_visible() {
    let mut wm = session();
    let _a = open(&mut wm, "a");
    let line = "workspace 2; poise_engine scrolling; exec true; workspace 1";
    let _b = {
        wm.run_commands("workspace 2");
        open(&mut wm, "b")
    };
    wm.run_commands("workspace 1");
    let told = news(&mut wm, line);
    assert_eq!(told[0]["workspace"], "2");
    assert_eq!(told[0]["visible"], false);
}

#[test]
fn a_layout_of_the_tree_is_news_where_the_tree_shows() {
    let mut wm = session();
    let _a = open(&mut wm, "a");
    let _b = open(&mut wm, "b");
    for (line, container, old, text) in [
        ("layout tabbed", "tabbed", "splith", "Tabbed"),
        ("layout tabbed", "tabbed", "tabbed", "Tabbed"),
        ("layout stacking", "stacked", "tabbed", "Stacked"),
        ("layout toggle split", "splith", "stacked", "Side by side"),
        ("layout splitv", "splitv", "splith", "One above the other"),
    ] {
        let told = news(&mut wm, line);
        assert_eq!(told.len(), 1, "{line}");
        assert_eq!(told[0]["container"], container, "{line}");
        assert_eq!(told[0]["old_container"], old, "{line}");
        assert_eq!(told[0]["text"], text, "{line}");
        assert_eq!(told[0]["layout"], "manual", "{line}");
    }
}

#[test]
fn a_command_that_its_layout_cannot_show_says_so() {
    let mut wm = session();
    let _a = open(&mut wm, "a");
    wm.run_commands("poise_engine dwindle");
    for (line, asked, text) in [
        ("layout tabbed", "tabs", "No tabs in Dwindle"),
        ("layout stacking", "stacks", "No stacks in Dwindle"),
        ("splitv", "splits", "No splits in Dwindle"),
        ("focus parent", "groups", "No larger group"),
        ("poise_layout expel", "expel", "Not in Dwindle"),
        ("poise_layout center", "center", "Not in Dwindle"),
    ] {
        let told = news(&mut wm, line);
        assert_eq!(told.len(), 1, "{line}");
        assert_eq!(told[0]["done"], false, "{line}");
        assert_eq!(told[0]["asked"], asked, "{line}");
        assert_eq!(told[0]["text"], text, "{line}");
        assert_eq!(told[0]["layout"], "dwindle", "{line}");
        assert!(told[0]["container"].is_null(), "{line}");
    }
    let fingers = news(&mut wm, "poise_layout scroll 10; poise_layout scroll end");
    assert_eq!(fingers, [] as [serde_json::Value; 0]);
}

#[test]
fn what_nobody_chose_is_no_news() {
    let mut wm = session();
    let nothing: [serde_json::Value; 0] = [];
    wm.run_commands("for_window [app_id=\"x\"] poise_engine dwindle, layout tabbed");
    let (_, events) = wm.open_window("x", "x");
    assert_eq!(news_in(&wm, &events), nothing, "a rule");
    let ws = wm.active_workspace_id().expect("a workspace");
    assert_eq!(wm.layout_shown(ws).name(), "dwindle", "the rule ran");
    for line in [
        "workspace 5",
        "reload",
        "splitv",
        "floating toggle",
        "focus left",
        "poise_engine nosuch",
    ] {
        assert_eq!(news(&mut wm, line), nothing, "{line}");
    }
}

#[test]
fn an_undo_that_brings_a_layout_back_is_news() {
    let mut wm = session();
    let _a = open(&mut wm, "a");
    wm.apply_transaction(
        "layout",
        poise_wm::parse_sway_commands("poise_engine dwindle").unwrap(),
    );
    let told = news(&mut wm, "poise_undo");
    assert_eq!(told.len(), 1);
    assert_eq!(
        (&told[0]["layout"], &told[0]["old"]),
        (&"manual".into(), &"dwindle".into())
    );
    assert_eq!(news(&mut wm, "poise_redo")[0]["text"], "Dwindle");
}
