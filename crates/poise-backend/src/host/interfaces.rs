//! The protocols that Poise speaks, as `poise-host` needs them to relay and replay.

use poise_host::rules::annotate;
use poise_host::table::Interface;
use poise_wire::describe;

/// Every interface that an app can reach from the globals, with the rules for a replay.
#[must_use]
pub fn interfaces() -> Vec<Interface> {
    describe::reachable(poise_wayland::globals())
        .into_values()
        .map(|i| {
            let mut interface = describe::interface(i);
            annotate(&mut interface);
            interface
        })
        .collect()
}

#[cfg(test)]
mod tests {
    use poise_host::rules;
    use poise_host::table::Table;

    use super::*;

    #[test]
    fn the_tables_are_consistent() {
        Table::new(interfaces()).unwrap();
    }

    #[test]
    fn every_rule_names_a_real_message() {
        let known = Table::new(interfaces()).unwrap();
        for (interface, message) in rules::named_messages() {
            let Some(i) = known.get(interface) else {
                // A protocol that Poise does not speak (yet).
                assert_eq!(interface, "zwlr_export_dmabuf_frame_v1");
                continue;
            };
            let found = message.is_empty()
                || i.request(message).is_some()
                || i.event(message).is_some()
                // Newer than the protocol crates.
                || message == "ready2";
            assert!(found, "{interface} has no {message}");
        }
    }
}
