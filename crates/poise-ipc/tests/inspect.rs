//! `IpcClient::inspect` with a Poise that knows the message, and with an older one.

use std::os::unix::net::UnixListener;

use poise_ipc::{IpcClient, IpcMessage, MessageType};

/// A server that answers each of `answers` in turn, and returns the requests it got.
fn ask(what: &str, answers: Vec<&'static str>) -> (String, Vec<(u32, String)>) {
    let dir = tempfile::tempdir().expect("temp dir");
    let path = dir.path().join("sway.sock");
    let listener = UnixListener::bind(&path).expect("bind");
    let server = std::thread::spawn(move || {
        let (mut stream, _) = listener.accept().expect("accept");
        let mut got = Vec::new();
        for answer in answers {
            let request = IpcMessage::read_from(&mut stream).expect("request");
            got.push((
                request.msg_type,
                request.payload_str().expect("text").to_string(),
            ));
            let reply = IpcMessage {
                msg_type: request.msg_type,
                payload: answer.into(),
            };
            reply.write_to(&mut stream).expect("reply");
        }
        got
    });
    let mut client = IpcClient::connect(&path).expect("connect");
    let reply = client.inspect(what).expect("inspect");
    (reply, server.join().expect("server"))
}

const INSPECT: u32 = MessageType::PoiseInspect as u32;
const COMMAND: u32 = MessageType::RunCommand as u32;
const OLD: &str = r#"{"error":"unsupported IPC message type 4096","success":false}"#;

#[test]
fn a_poise_that_knows_the_message_is_asked_once() {
    // A window may be called anything, also this.
    let answer = r#"{"tree":{"name":"unsupported IPC message type 4096"}}"#;
    let (reply, got) = ask("dump", vec![answer]);
    assert_eq!(reply, answer);
    assert_eq!(got, [(INSPECT, "dump".to_string())]);
}

#[test]
fn an_older_poise_gets_the_command_it_knows() {
    for (what, command) in [
        ("dump", "poise_debug_dump"),
        ("layers", "poise_inspect_layers"),
    ] {
        let (reply, got) = ask(what, vec![OLD, "{}"]);
        assert_eq!(reply, "{}");
        assert_eq!(
            got,
            [(INSPECT, what.to_string()), (COMMAND, command.to_string())]
        );
    }
}
