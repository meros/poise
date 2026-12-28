//! Which outputs a workspace belongs to while monitors come and go.
//!
//! As in sway, a workspace remembers the outputs it was on, best first, and goes to the best one
//! there is. An output is remembered as a *monitor* (make, model, serial) and the port it was on:
//!
//! - The same monitor is recognised on another port. Docks give ports new names all the time.
//! - Two equal monitors without serials are told apart by their ports. When both come back on new
//!   ports, they take their old places in the order of the ports.
//! - Where the monitor says nothing about itself, and for a monitor that no workspace knows, the
//!   port decides alone.

use std::collections::BTreeSet;

use serde::{Deserialize, Serialize};

use crate::id::{OutputId, WorkspaceId};
use crate::state::WmState;
use crate::tree::Output;

/// A workspace remembers this many outputs.
const MAX_HOMES: usize = 8;

/// An output that may be gone: the monitor, and the port it was on last.
#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord, Serialize, Deserialize)]
pub struct OutputRef {
    pub port: String,
    /// `make model serial`. `None` when the monitor does not say what it is.
    #[serde(default)]
    pub monitor: Option<String>,
}

/// How well an output fits a workspace; the smallest is the best. First whether only the port is
/// the same, then the place in the workspace's list.
type Fit = (bool, usize);

impl OutputRef {
    #[must_use]
    pub fn new(port: &str, make: &str, model: &str, serial: &str) -> Self {
        // Without an EDID the backend says "Unknown" and the port's name. Poise's own virtual
        // outputs are all alike unless they were given a serial.
        let says_nothing = match make {
            "" | "Unknown" => serial.is_empty() && (model.is_empty() || model == port),
            "Poise" => serial.is_empty(),
            _ => false,
        };
        Self {
            port: port.to_string(),
            monitor: (!says_nothing).then(|| format!("{make} {model} {serial}").trim().to_string()),
        }
    }

    /// Known by its port alone.
    #[must_use]
    pub fn port(port: impl Into<String>) -> Self {
        Self {
            port: port.into(),
            monitor: None,
        }
    }

    /// Whether `name` is this output in a command: the port, or `make model serial`.
    #[must_use]
    pub fn is_named(&self, name: &str) -> bool {
        self.port == name || self.monitor.as_deref() == Some(name)
    }

    /// On the same port, and not known to be another monitor.
    #[must_use]
    pub fn may_be(&self, other: &Self) -> bool {
        self.port == other.port
            && (self.monitor == other.monitor || self.monitor.is_none() || other.monitor.is_none())
    }

    fn fit(&self, homes: &[Self]) -> Option<Fit> {
        let exact = homes.iter().position(|h| h == self).map(|i| (false, i));
        let by_port = || homes.iter().position(|h| h.port == self.port);
        exact.or_else(|| by_port().map(|i| (true, i)))
    }
}

impl Output {
    #[must_use]
    pub fn output_ref(&self) -> OutputRef {
        OutputRef::new(&self.name, &self.make, &self.model, &self.serial)
    }
}

impl WmState {
    /// `new` is being connected. If it is a monitor that was here on another port, everything that
    /// is remembered of it moves to the new port.
    pub(crate) fn recognise_monitor(&mut self, new: &OutputRef) {
        if new.monitor.is_none() {
            return;
        }
        // Where an equal monitor is connected now is not where this one was.
        let taken: BTreeSet<String> = self
            .outputs
            .values()
            .map(Output::output_ref)
            .filter(|o| o.monitor == new.monitor && o.port != new.port)
            .map(|o| o.port)
            .collect();
        let known = self
            .workspace_home
            .values()
            .flatten()
            .chain(self.output_last_active.keys())
            .chain(&self.output_powered_off)
            .chain((self.pins.list().iter()).filter_map(|p| Some(&p.place.as_ref()?.output)));
        let ports: BTreeSet<&String> = known
            .filter(|o| o.monitor == new.monitor && !taken.contains(&o.port))
            .map(|o| &o.port)
            .collect();
        if ports.contains(&new.port) {
            return;
        }
        // "DP-9" before "DP-10".
        let Some(old_port) = ports.into_iter().min_by_key(|p| (p.len(), *p)).cloned() else {
            return;
        };
        let old = OutputRef {
            port: old_port,
            monitor: new.monitor.clone(),
        };
        let homes = self.workspace_home.values_mut().flatten();
        for home in homes.chain(self.pins.outputs_mut()) {
            if *home == old {
                home.clone_from(new);
            }
        }
        if let Some(workspace) = self.output_last_active.remove(&old) {
            self.output_last_active.insert(new.clone(), workspace);
        }
        if self.output_powered_off.remove(&old) {
            self.output_powered_off.insert(new.clone());
        }
    }

    /// Whether `workspace` belongs on `new` rather than where it is now.
    pub(crate) fn belongs_on(&self, workspace: WorkspaceId, new: &OutputRef) -> bool {
        let Some(homes) = self.workspace_home.get(&workspace) else {
            return false;
        };
        let now = self
            .workspaces
            .get(&workspace)
            .and_then(|w| self.outputs.get(&w.output?))
            .and_then(|o| o.output_ref().fit(homes));
        new.fit(homes)
            .is_some_and(|new| now.is_none_or(|now| new < now))
    }

    /// `workspace` loses `output`, and belongs there still: behind the outputs it belonged to
    /// before.
    pub(crate) fn remember_home(&mut self, workspace: WorkspaceId, output: OutputRef) {
        let homes = self.workspace_home.entry(workspace).or_default();
        if !homes.contains(&output) {
            homes.truncate(MAX_HOMES - 1);
            homes.push(output);
        }
    }

    /// The user put `workspace` on `output`: from now on it belongs there first.
    pub(crate) fn prefer_home(&mut self, workspace: WorkspaceId, output: OutputId) {
        let Some(output) = self.outputs.get(&output).map(Output::output_ref) else {
            return;
        };
        // Without a list it belongs where it is.
        if let Some(homes) = self.workspace_home.get_mut(&workspace) {
            homes.retain(|h| *h != output);
            homes.insert(0, output);
            homes.truncate(MAX_HOMES);
        }
    }

    /// Drop the list of a workspace that is on the only output it knows.
    pub(crate) fn forget_reached_home(&mut self, workspace: WorkspaceId, output: &OutputRef) {
        if let Some([only]) = self.workspace_home.get(&workspace).map(Vec::as_slice)
            && only == output
        {
            self.workspace_home.remove(&workspace);
        }
    }

    /// The workspace that `output` showed when it went away.
    pub(crate) fn take_last_active(&mut self, output: &OutputRef) -> Option<WorkspaceId> {
        let key = if self.output_last_active.contains_key(output) {
            output.clone()
        } else {
            let mut keys = self.output_last_active.keys();
            keys.find(|o| o.port == output.port)?.clone()
        };
        self.output_last_active.remove(&key)
    }

    /// Whether `output` was powered off when it went away. Another monitor on its port was not.
    pub(crate) fn take_powered_off(&mut self, output: &OutputRef) -> bool {
        let before = self.output_powered_off.len();
        self.output_powered_off.retain(|o| !o.may_be(output));
        self.output_powered_off.len() != before
    }
}
