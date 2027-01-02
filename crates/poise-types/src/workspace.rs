//! A workspace as programs see it that list them.

use crate::{OutputId, define_id};

// How the shell and a bar call a workspace. The shell chooses it, and never uses it again.
define_id!(WorkspaceKey, "ws");

/// A workspace, as a bar shows it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct WorkspaceInfo {
    pub id: WorkspaceKey,
    pub name: String,
    /// The number that its name begins with. Those of an output are shown in the order of their
    /// numbers, and then those without.
    pub num: Option<i32>,
    /// `None`: it waits for a screen.
    pub output: Option<OutputId>,
    /// Its output shows it.
    pub shown: bool,
    /// One of its windows asks for attention.
    pub urgent: bool,
}
