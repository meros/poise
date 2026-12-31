//! Makes tables from what the protocol crates say about their interfaces.

use std::collections::BTreeMap;

use wayland_backend::protocol::{
    AllowNull, ArgumentType, Interface as WaylandInterface, MessageDesc,
};

use crate::table::{ArgType, Interface, Kind, Message};

/// Every interface that an app can reach from `globals`, by its name.
#[must_use]
pub fn reachable(
    globals: Vec<&'static WaylandInterface>,
) -> BTreeMap<&'static str, &'static WaylandInterface> {
    let mut found = BTreeMap::new();
    let mut todo = globals;
    while let Some(i) = todo.pop() {
        // `Table::new` brings these itself.
        let core = matches!(
            i.name,
            "wl_display" | "wl_registry" | "wl_callback" | "<anonymous>"
        );
        if core || found.contains_key(i.name) {
            continue;
        }
        for m in i.requests.iter().chain(i.events) {
            todo.extend(m.child_interface);
            todo.extend(m.arg_interfaces);
        }
        found.insert(i.name, i);
    }
    found
}

/// The table of one interface, without rules for a replay.
#[must_use]
pub fn interface(i: &WaylandInterface) -> Interface {
    Interface {
        name: i.name.to_owned(),
        version: i.version,
        requests: i.requests.iter().map(message).collect(),
        events: i.events.iter().map(message).collect(),
        ..Interface::default()
    }
}

fn message(m: &MessageDesc) -> Message {
    let arg = |a: &ArgumentType| match a {
        ArgumentType::Int | ArgumentType::Uint | ArgumentType::Fixed => ArgType::Word,
        ArgumentType::Str(_) => ArgType::Str,
        ArgumentType::Object(AllowNull::Yes) => ArgType::NullableObject,
        ArgumentType::Object(AllowNull::No) => ArgType::Object,
        ArgumentType::NewId => ArgType::NewId,
        ArgumentType::Array => ArgType::Array,
        ArgumentType::Fd => ArgType::Fd,
    };
    Message {
        name: m.name.to_owned(),
        args: m.signature.iter().map(arg).collect(),
        since: m.since,
        destructor: m.is_destructor,
        child: m.child_interface.map(|c| c.name.to_owned()),
        kind: Kind::default(),
    }
}
