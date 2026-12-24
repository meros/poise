//! Tier 3 E2E test of virtual input: it reaches one window and never takes the focus.

use std::time::Duration;

use poise_harness::{
    HeadlessCompositor, RecordedKeyboardEvent, RecordedPointerEvent, WaylandTestClient,
};

#[test]
fn tier3_v04_m1_scoped_virtual_input_without_stealing_human_focus() {
    use std::io::Cursor;

    use poise_ai::{
        AgentCapabilities, AiClientError, AuditOutcome, AuditQueryParams, BTN_LEFT,
        ERR_PERMISSION_DENIED, EventTopic, JsonRpcResponse, KeyAction, McpServer, PointerAction,
        SocketMcpBridge, VirtualPointerButton, XKB_MOD_CTRL, XKB_MOD_SHIFT,
        encode_text_to_keystrokes,
    };

    let comp = HeadlessCompositor::start(1280, 720);

    // 1. Boot Human client focused on Workspace 1, and the agent's client on
    //    a workspace that no output shows.
    let mut human_client = WaylandTestClient::connect(&comp.wayland_socket);
    assert!(
        human_client.state.pointer.is_some(),
        "human wl_pointer bound"
    );
    assert!(
        human_client.state.keyboard.is_some(),
        "human wl_keyboard bound"
    );
    human_client.open_toplevel("human-editor", "human.nvim");
    assert_eq!(human_client.wait_for_size((1280, 720)), (1280, 720));

    let mut admin = comp.ai();
    let snap0 = admin.get_desktop().expect("initial snapshot");
    let human_win = snap0
        .windows
        .iter()
        .find(|w| w.app_id == "human.nvim")
        .expect("human window")
        .id;

    let mut agent_client = WaylandTestClient::connect(&comp.wayland_socket);
    assert!(
        agent_client.state.pointer.is_some(),
        "agent wl_pointer bound"
    );
    assert!(
        agent_client.state.keyboard.is_some(),
        "agent wl_keyboard bound"
    );
    agent_client.open_toplevel("agent-browser", "agent.browser");

    let snap1 = admin.get_desktop().expect("snapshot with both clients");
    let agent_win = snap1
        .windows
        .iter()
        .find(|w| w.app_id == "agent.browser")
        .expect("agent window")
        .id;

    poise_harness::ai_move_window(&mut admin, agent_win, "agent:runner");
    admin
        .focus_window(human_win)
        .expect("restore human focus on workspace 1");

    // Flush initial Wayland focus/configure events and clear both clients' input logs.
    human_client.pump(Duration::from_millis(40));
    agent_client.pump(Duration::from_millis(40));
    human_client.clear_input_events();
    agent_client.clear_input_events();

    let pre_snap = admin.get_desktop().expect("pre-injection snapshot");
    assert_eq!(pre_snap.active_workspace.as_deref(), Some("1"));
    assert_eq!(pre_snap.focused_window, Some(human_win));

    // Subscribe a watcher connection to `input` events to verify `input.injected` broadcasts.
    let mut watcher = comp.ai();
    let sub = watcher
        .subscribe(&["input"])
        .expect("subscribe input topic");
    assert_eq!(sub.topics, vec![EventTopic::Input]);

    // 2. Mint scoped token with `inject_input: true` restricted to `agent:runner`,
    //    and a second default scoped token with `inject_input: false`.
    let tok_runner = admin
        .mint_token(
            "runner",
            Some(AgentCapabilities::scoped_default().with_inject_input(true)),
            Some(vec!["agent:runner".to_string()]),
            Some(60_000),
        )
        .expect("mint runner token with inject_input");
    assert!(tok_runner.capabilities.inject_input);

    let tok_no_input = admin
        .mint_token(
            "observer",
            None,
            Some(vec!["agent:runner".to_string()]),
            Some(60_000),
        )
        .expect("mint observer token with default inject_input=false");
    assert!(!tok_no_input.capabilities.inject_input);

    let mut runner_ai = comp.ai();
    let auth_runner = runner_ai
        .authenticate(&tok_runner.token)
        .expect("authenticate runner");
    assert!(auth_runner.capabilities.inject_input);

    let mut observer_ai = comp.ai();
    let auth_observer = observer_ai
        .authenticate(&tok_no_input.token)
        .expect("authenticate observer");
    assert!(!auth_observer.capabilities.inject_input);

    // 3. Inject click, scroll, send_key, and type_text into offscreen Agent client!
    let click_res = runner_ai
        .click_window(
            agent_win,
            123.5,
            88.25,
            VirtualPointerButton::Left,
            PointerAction::Click,
        )
        .expect("click offscreen agent window");
    assert_eq!(click_res.window_id, agent_win);
    assert_eq!(click_res.workspace.as_deref(), Some("agent:runner"));
    assert!(!click_res.focus_stolen);
    assert_eq!(click_res.target_resources, 1);

    let scroll_res = runner_ai
        .scroll_window(agent_win, 123.5, 88.25, 0.0, -24.0)
        .expect("scroll offscreen agent window");
    assert_eq!(scroll_res.window_id, agent_win);
    assert!(!scroll_res.focus_stolen);

    let key_res = runner_ai
        .send_key(agent_win, "Return", &["ctrl"], KeyAction::Tap)
        .expect("send Ctrl+Return to offscreen agent window");
    assert_eq!(key_res.window_id, agent_win);
    assert!(!key_res.focus_stolen);

    let type_res = runner_ai
        .type_text(agent_win, "Poise!")
        .expect("type text into offscreen agent window");
    assert_eq!(type_res.window_id, agent_win);
    assert!(!type_res.focus_stolen);

    // Pump both real Wayland clients and inspect exact delivered wire events.
    agent_client.pump(Duration::from_millis(60));
    human_client.pump(Duration::from_millis(60));

    // Verify Agent client received exact surface-local coordinates, button press/release,
    // scroll axis, and frame/leave framing.
    assert!(
        agent_client
            .state
            .pointer_events
            .contains(&RecordedPointerEvent::Enter { x: 123.5, y: 88.25 }),
        "missing pointer enter at (123.5, 88.25): {:?}",
        agent_client.state.pointer_events
    );
    assert!(
        agent_client
            .state
            .pointer_events
            .contains(&RecordedPointerEvent::Motion { x: 123.5, y: 88.25 }),
        "missing pointer motion: {:?}",
        agent_client.state.pointer_events
    );
    assert!(
        agent_client
            .state
            .pointer_events
            .contains(&RecordedPointerEvent::Button {
                button: BTN_LEFT,
                pressed: true,
            }),
        "missing BTN_LEFT press: {:?}",
        agent_client.state.pointer_events
    );
    assert!(
        agent_client
            .state
            .pointer_events
            .contains(&RecordedPointerEvent::Button {
                button: BTN_LEFT,
                pressed: false,
            }),
        "missing BTN_LEFT release: {:?}",
        agent_client.state.pointer_events
    );
    assert!(
        agent_client
            .state
            .pointer_events
            .contains(&RecordedPointerEvent::Axis {
                horizontal: false,
                value: -24.0,
            }),
        "missing vertical scroll axis -24.0: {:?}",
        agent_client.state.pointer_events
    );
    assert!(
        agent_client
            .state
            .pointer_events
            .contains(&RecordedPointerEvent::Frame),
        "missing wl_pointer.frame"
    );
    assert!(
        agent_client
            .state
            .pointer_events
            .contains(&RecordedPointerEvent::Leave),
        "missing wl_pointer.leave"
    );

    // Verify Agent client received exact keyboard keycodes & modifiers for Ctrl+Return and "Poise!".
    assert!(
        agent_client
            .state
            .keyboard_events
            .iter()
            .any(|e| matches!(e, RecordedKeyboardEvent::Modifiers { depressed, .. } if *depressed == XKB_MOD_CTRL)),
        "missing Ctrl modifier event: {:?}",
        agent_client.state.keyboard_events
    );
    assert!(
        agent_client
            .state
            .keyboard_events
            .iter()
            .any(|e| matches!(e, RecordedKeyboardEvent::Modifiers { depressed, .. } if *depressed == XKB_MOD_SHIFT)),
        "missing Shift modifier event for uppercase/bang: {:?}",
        agent_client.state.keyboard_events
    );
    let received_pressed_keys: Vec<u32> = agent_client
        .state
        .keyboard_events
        .iter()
        .filter_map(|e| match e {
            RecordedKeyboardEvent::Key { key, pressed: true } => Some(*key),
            _ => None,
        })
        .collect();
    let mut expected_pressed_keys = vec![28u32]; // Return
    expected_pressed_keys.extend(
        encode_text_to_keystrokes("Poise!")
            .unwrap()
            .into_iter()
            .map(|s| s.evdev_code),
    );
    assert_eq!(received_pressed_keys, expected_pressed_keys);

    let received_released_keys: Vec<u32> = agent_client
        .state
        .keyboard_events
        .iter()
        .filter_map(|e| match e {
            RecordedKeyboardEvent::Key {
                key,
                pressed: false,
            } => Some(*key),
            _ => None,
        })
        .collect();
    assert_eq!(received_released_keys, expected_pressed_keys);

    // Verify watcher received 4 structured `input.injected` AiEvents!
    let mut injected_events = Vec::new();
    for _ in 0..4 {
        let ev = watcher.next_event().expect("input.injected notification");
        assert_eq!(ev.topic, EventTopic::Input);
        assert_eq!(ev.kind, "input.injected");
        assert_eq!(ev.window_id, Some(agent_win));
        assert_eq!(ev.workspace.as_deref(), Some("agent:runner"));
        injected_events.push(ev);
    }
    assert_eq!(injected_events.len(), 4);

    // 4. Assert Human client on Workspace 1 received ZERO synthetic pointer/keyboard events
    //    and Workspace 1 + Human focus remain 100% unchanged!
    assert!(
        human_client.state.pointer_events.is_empty(),
        "human client must receive ZERO synthetic pointer events, got: {:?}",
        human_client.state.pointer_events
    );
    assert!(
        human_client.state.keyboard_events.is_empty(),
        "human client must receive ZERO synthetic keyboard events, got: {:?}",
        human_client.state.keyboard_events
    );
    let post_snap = admin.get_desktop().expect("post-injection snapshot");
    assert_eq!(post_snap.active_workspace.as_deref(), Some("1"));
    assert_eq!(post_snap.focused_window, Some(human_win));

    // 5. Assert both (a) calling ai.click_window with inject_input: false and
    //    (b) calling ai.click_window targeting the Human window on Workspace 1 are DENIED
    //    and recorded as `Denied` in `ai.audit_log`!
    match observer_ai.click_window(
        agent_win,
        10.0,
        10.0,
        VirtualPointerButton::Left,
        PointerAction::Click,
    ) {
        Err(AiClientError::Rpc { code, .. }) => assert_eq!(code, ERR_PERMISSION_DENIED),
        other => panic!("expected inject_input=false click to be denied, got {other:?}"),
    }
    match runner_ai.click_window(
        human_win,
        10.0,
        10.0,
        VirtualPointerButton::Left,
        PointerAction::Click,
    ) {
        Err(AiClientError::Rpc { code, .. }) => assert_eq!(code, ERR_PERMISSION_DENIED),
        other => {
            panic!("expected cross-workspace click on human window to be denied, got {other:?}")
        }
    }

    let denied_audit = admin
        .audit_log(&AuditQueryParams {
            outcome: Some(AuditOutcome::Denied),
            ..AuditQueryParams::default()
        })
        .expect("query denied audit log");
    assert!(
        denied_audit.entries.iter().any(|e| {
            e.agent_id == "observer"
                && e.method == "ai.click_window"
                && e.workspace.as_deref() == Some("agent:runner")
                && e.windows == vec![agent_win]
        }),
        "missing observer inject_input=false denial in audit log: {:?}",
        denied_audit.entries
    );
    assert!(
        denied_audit.entries.iter().any(|e| {
            e.agent_id == "runner"
                && e.method == "ai.click_window"
                && e.workspace.as_deref() == Some("1")
                && e.windows == vec![human_win]
        }),
        "missing runner cross-workspace denial in audit log: {:?}",
        denied_audit.entries
    );

    let allowed_audit = admin
        .audit_log(&AuditQueryParams {
            agent_id: Some("runner".to_string()),
            outcome: Some(AuditOutcome::Allowed),
            ..AuditQueryParams::default()
        })
        .expect("query runner allowed audit log");
    for method in [
        "ai.click_window",
        "ai.scroll_window",
        "ai.send_key",
        "ai.type_text",
    ] {
        assert!(
            allowed_audit.entries.iter().any(|e| {
                e.method == method
                    && e.workspace.as_deref() == Some("agent:runner")
                    && e.windows == vec![agent_win]
            }),
            "missing allowed audit entry for {method}: {:?}",
            allowed_audit.entries
        );
    }

    // 6. Verify `poise_click_window` and `poise_type_text` through `poise_ai::mcp` end-to-end!
    agent_client.clear_input_events();
    human_client.clear_input_events();

    let bridge = SocketMcpBridge::connect(&comp.ai_socket).expect("connect MCP bridge");
    let mut mcp = McpServer::new(bridge);
    let mcp_script = format!(
        concat!(
            r#"{{"jsonrpc":"2.0","id":1,"method":"initialize","params":{{"protocolVersion":"2024-11-05"}}}}"#,
            "\n",
            r#"{{"jsonrpc":"2.0","id":2,"method":"tools/list","params":{{}}}}"#,
            "\n",
            r#"{{"jsonrpc":"2.0","id":3,"method":"tools/call","params":{{"name":"poise_click_window","arguments":{{"window_id":{agent_win},"x":55.0,"y":77.0,"button":"right","action":"click"}}}}}}"#,
            "\n",
            r#"{{"jsonrpc":"2.0","id":4,"method":"tools/call","params":{{"name":"poise_type_text","arguments":{{"window_id":{agent_win},"text":"ok"}}}}}}"#,
            "\n",
        ),
        agent_win = agent_win,
    );
    let mut mcp_out = Vec::new();
    mcp.serve_stdio(Cursor::new(mcp_script.as_bytes()), &mut mcp_out)
        .expect("mcp serve_stdio");

    let mcp_responses: Vec<JsonRpcResponse> = String::from_utf8(mcp_out)
        .unwrap()
        .lines()
        .filter_map(|l| serde_json::from_str::<JsonRpcResponse>(l).ok())
        .collect();
    assert_eq!(mcp_responses.len(), 4);
    assert!(mcp_responses.iter().all(|r| r.error.is_none()));
    assert_eq!(
        mcp_responses[1].result.as_ref().unwrap()["tools"]
            .as_array()
            .unwrap()
            .len(),
        poise_ai::mcp_tool_definitions().len()
    );
    assert_eq!(mcp_responses[2].result.as_ref().unwrap()["isError"], false);
    assert_eq!(mcp_responses[3].result.as_ref().unwrap()["isError"], false);

    agent_client.pump(Duration::from_millis(60));
    human_client.pump(Duration::from_millis(60));

    assert!(
        agent_client
            .state
            .pointer_events
            .contains(&RecordedPointerEvent::Motion { x: 55.0, y: 77.0 }),
        "missing MCP poise_click_window motion: {:?}",
        agent_client.state.pointer_events
    );
    let mcp_pressed_keys: Vec<u32> = agent_client
        .state
        .keyboard_events
        .iter()
        .filter_map(|e| match e {
            RecordedKeyboardEvent::Key { key, pressed: true } => Some(*key),
            _ => None,
        })
        .collect();
    assert_eq!(mcp_pressed_keys, vec![24, 37]); // 'o' = 24, 'k' = 37
    assert!(human_client.state.pointer_events.is_empty());
    assert!(human_client.state.keyboard_events.is_empty());

    let final_snap = admin.get_desktop().expect("final snapshot");
    assert_eq!(final_snap.active_workspace.as_deref(), Some("1"));
    assert_eq!(final_snap.focused_window, Some(human_win));
}
