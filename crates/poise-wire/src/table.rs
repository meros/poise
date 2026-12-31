//! Protocol tables: what a program must know to speak a protocol by name, and what `poise-host` must
//! know to replay its objects.
//!
//! Poise sends its tables when it connects to the host (`poise_host::control::Hello`), so a protocol
//! that is new in a build of Poise needs no new host. `poise_host::rules` adds what the protocol XML
//! does not say.

use std::collections::{HashMap, HashSet};
use std::rc::Rc;

use serde::{Deserialize, Serialize};

/// One argument in a message.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub enum ArgType {
    /// `int`, `uint` and `fixed`: one word without a meaning for the host.
    #[serde(rename = "u")]
    Word,
    #[serde(rename = "s")]
    Str,
    #[serde(rename = "a")]
    Array,
    #[serde(rename = "h")]
    Fd,
    #[serde(rename = "o")]
    Object,
    #[serde(rename = "?o")]
    NullableObject,
    /// A new object of the message's [`Message::child`] interface.
    #[serde(rename = "n")]
    NewId,
}

/// What a request leaves behind, so that it can be replayed.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Kind {
    /// The last call counts (`set_title`). The default, also for protocols without rules.
    #[default]
    State,
    /// Every call counts (`wl_region.add`).
    Each,
    /// Nothing to replay (`damage`, `move`).
    Once,
    /// Replayed until the object gets one of these events (`params.create` until `created`).
    Until(Vec<u16>),
    /// Belongs to the next commit that attaches a buffer (explicit sync points).
    PerCommit,
    /// A clipboard: replayed last, and only while its source lives.
    Selection,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Message {
    pub name: String,
    #[serde(default)]
    pub args: Vec<ArgType>,
    #[serde(default)]
    pub since: u32,
    #[serde(default)]
    pub destructor: bool,
    /// Interface of the object this message creates; `None` with a `NewId` means `wl_registry.bind`.
    #[serde(default)]
    pub child: Option<String>,
    #[serde(default)]
    pub kind: Kind,
}

/// An argument of an event that the host makes up itself.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum MadeUp {
    Word(u32),
    /// A serial above all that the old Poise used.
    Serial,
    /// The argument with this index of the event that started the state.
    Same(usize),
}

/// A state that events switch on and off (`enter` and `leave`). The host switches it off at a switch.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Pair {
    pub on: u16,
    pub off: u16,
    #[serde(default)]
    pub args: Vec<MadeUp>,
    /// An event that must come before `off`, with its arguments.
    #[serde(default)]
    pub first: Option<(u16, Vec<MadeUp>)>,
    /// An event that must follow (`wl_pointer.frame`), with its arguments.
    #[serde(default)]
    pub then: Option<(u16, Vec<MadeUp>)>,
}

impl Pair {
    /// The events that end it, in their order.
    pub fn ending(&self) -> impl Iterator<Item = (u16, &Vec<MadeUp>)> {
        let first = self.first.iter().map(|(op, args)| (*op, args));
        let then = self.then.iter().map(|(op, args)| (*op, args));
        first
            .chain(std::iter::once((self.off, &self.args)))
            .chain(then)
    }
}

/// A surface role that is configured with a serial.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub struct Shell {
    /// The event; its first argument is the serial.
    pub configure: u16,
    pub ack: u16,
    /// Whether the client commits once without a buffer to get its first configure.
    pub initial_commit: bool,
}

#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct Interface {
    pub name: String,
    pub version: u32,
    pub requests: Vec<Message>,
    pub events: Vec<Message>,
    /// Users copy the content, so it is recreated for them after the app destroyed it (`wl_region`).
    #[serde(default)]
    pub value: bool,
    /// Cannot be replayed: the object ends at a switch with this event.
    #[serde(default)]
    pub cancel: Option<(u16, Vec<u32>)>,
    /// After one of these events the object does nothing any more, so it is not replayed.
    #[serde(default)]
    pub ends: Vec<u16>,
    /// Events that an object gets once in its life; a replay must not repeat them.
    #[serde(default)]
    pub once: Vec<u16>,
    #[serde(default)]
    pub pairs: Vec<Pair>,
    #[serde(default)]
    pub shell: Option<Shell>,
    /// Describes fixed abilities after a bind, which a replay must not repeat (`wl_shm.format`).
    #[serde(default)]
    pub quiet: bool,
}

impl Interface {
    #[must_use]
    pub fn request(&self, name: &str) -> Option<u16> {
        position(&self.requests, name)
    }

    #[must_use]
    pub fn event(&self, name: &str) -> Option<u16> {
        position(&self.events, name)
    }

    /// The destructor without arguments, if there is one for an object of version `version`.
    #[must_use]
    pub fn plain_destructor(&self, version: u32) -> Option<u16> {
        self.requests
            .iter()
            .position(|m| m.destructor && m.args.is_empty() && m.since <= version)
            .and_then(|i| u16::try_from(i).ok())
    }
}

fn position(messages: &[Message], name: &str) -> Option<u16> {
    messages
        .iter()
        .position(|m| m.name == name)
        .and_then(|i| u16::try_from(i).ok())
}

/// The interfaces by name.
#[derive(Debug, Clone, Default)]
pub struct Table {
    interfaces: HashMap<String, Rc<Interface>>,
    /// Interfaces that only an earlier Poise knew. Apps may still have objects of them.
    gone: HashSet<String>,
}

impl Table {
    /// A table with the interfaces every connection starts with, and `interfaces`.
    ///
    /// # Errors
    /// An interface that contradicts itself (an index out of range), so that the relay can index
    /// without checks.
    pub fn new(interfaces: Vec<Interface>) -> Result<Self, String> {
        let mut table = Self::default();
        for i in interfaces.into_iter().chain(core_interfaces()) {
            check(&i)?;
            table.interfaces.insert(i.name.clone(), Rc::new(i));
        }
        Ok(table)
    }

    /// Keep what only `old` knows, for the objects that apps still have.
    pub fn keep_from(&mut self, old: &Self) {
        for (name, iface) in &old.interfaces {
            if !self.interfaces.contains_key(name) {
                self.interfaces.insert(name.clone(), iface.clone());
                self.gone.insert(name.clone());
            }
        }
    }

    /// Whether the running Poise knows the interface.
    #[must_use]
    pub fn is_current(&self, name: &str) -> bool {
        self.interfaces.contains_key(name) && !self.gone.contains(name)
    }

    #[must_use]
    pub fn get(&self, name: &str) -> Option<Rc<Interface>> {
        self.interfaces.get(name).cloned()
    }
}

fn check(i: &Interface) -> Result<(), String> {
    let event = |op: u16| {
        i.events
            .get(usize::from(op))
            .ok_or_else(|| format!("{}: no event {op}", i.name))
    };
    for m in i.requests.iter().chain(&i.events) {
        let new_ids = m.args.iter().filter(|a| **a == ArgType::NewId).count();
        if new_ids > 1 {
            return Err(format!("{}.{}: two new objects", i.name, m.name));
        }
        if new_ids == 1 && m.child.is_none() && i.name != "wl_registry" {
            return Err(format!("{}.{}: untyped object", i.name, m.name));
        }
        if let Kind::Until(ops) = &m.kind {
            ops.iter().try_for_each(|&op| event(op).map(drop))?;
        }
    }
    if let Some((op, args)) = &i.cancel {
        let m = event(*op)?;
        if m.args.len() != args.len() || m.args.iter().any(|a| *a != ArgType::Word) {
            return Err(format!("{}: bad cancel event", i.name));
        }
    }
    for &op in i.ends.iter().chain(&i.once) {
        event(op)?;
    }
    for p in &i.pairs {
        let on = event(p.on)?;
        for (op, args) in p.ending() {
            let m = event(op)?;
            let fits = m.args.len() == args.len()
                && m.args.iter().zip(args).all(|(ty, a)| match a {
                    MadeUp::Word(_) | MadeUp::Serial => *ty == ArgType::Word,
                    MadeUp::Same(n) => on.args.get(*n).is_some_and(|from| {
                        from == ty && matches!(ty, ArgType::Word | ArgType::Object)
                    }),
                });
            if !fits {
                return Err(format!("{}.{}: bad made-up event", i.name, m.name));
            }
        }
    }
    if let Some(s) = i.shell {
        let ack = i.requests.get(usize::from(s.ack));
        if event(s.configure)?.args.first() != Some(&ArgType::Word)
            || ack.is_none_or(|m| m.args != [ArgType::Word])
        {
            return Err(format!("{}: bad configure", i.name));
        }
    }
    Ok(())
}

fn message(name: &str, args: &[ArgType]) -> Message {
    Message {
        name: name.into(),
        args: args.to_vec(),
        since: 1,
        destructor: false,
        child: None,
        kind: Kind::Once,
    }
}

/// `wl_display`, `wl_registry` and `wl_callback`, which libraries do not export as ordinary tables.
fn core_interfaces() -> Vec<Interface> {
    use ArgType::{NewId, Object, Str, Word};
    let child = |name: &str, child: &str| Message {
        child: Some(child.into()),
        ..message(name, &[NewId])
    };
    vec![
        Interface {
            name: "wl_display".into(),
            version: 1,
            requests: vec![
                child("sync", "wl_callback"),
                child("get_registry", "wl_registry"),
            ],
            events: vec![
                message("error", &[Object, Word, Str]),
                message("delete_id", &[Word]),
            ],
            ..Interface::default()
        },
        Interface {
            name: "wl_registry".into(),
            version: 1,
            // On the wire an untyped new_id is preceded by the interface name and the version.
            requests: vec![message("bind", &[Word, Str, Word, NewId])],
            events: vec![
                message("global", &[Word, Str, Word]),
                message("global_remove", &[Word]),
            ],
            ..Interface::default()
        },
        Interface {
            name: "wl_callback".into(),
            version: 1,
            events: vec![Message {
                destructor: true,
                ..message("done", &[Word])
            }],
            cancel: Some((0, vec![0])),
            ..Interface::default()
        },
    ]
}
