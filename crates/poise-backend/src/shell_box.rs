//! The engine's shell: a `Box<dyn Shell>` (contract 1, step 8).
//!
//! For each call through the trait the engine swaps in [`NoShell`] (zero-sized, so nothing is
//! allocated) and passes itself as `&mut dyn Engine`: the shell gets the engine's services and
//! cannot reach itself through them ([`PoiseState::with_shell`]).

use std::ops::{Deref, DerefMut};

use poise_shell::{NoShell, Shell};
use poise_shell_i3::ShellI3;

use crate::state::PoiseState;

pub struct ShellBox(Box<dyn Shell>);

impl ShellBox {
    #[must_use]
    pub fn new(shell: Box<dyn Shell>) -> Self {
        Self(shell)
    }

    /// The shell through its trait.
    #[must_use]
    pub fn get(&self) -> &dyn Shell {
        self.0.as_ref()
    }

    pub fn get_mut(&mut self) -> &mut dyn Shell {
        self.0.as_mut()
    }

    /// The concrete shell, for tests and diagnostics.
    #[must_use]
    pub fn downcast_ref<T: 'static>(&self) -> Option<&T> {
        self.0.as_any().downcast_ref()
    }

    pub fn downcast_mut<T: 'static>(&mut self) -> Option<&mut T> {
        self.0.as_any_mut().downcast_mut()
    }

    fn take(&mut self) -> Box<dyn Shell> {
        std::mem::replace(&mut self.0, NoShell::boxed())
    }
}

// Phase B moves the engine's uses of the i3 shell behind the trait one at a time; until the last
// one goes, the rest reach `ShellI3` through these. Inside `with_shell` they panic: the shell is
// out for the call, and nothing may reach it from there.
impl Deref for ShellBox {
    type Target = ShellI3;

    fn deref(&self) -> &ShellI3 {
        self.downcast_ref()
            .expect("the i3 shell (step 8 transition), and not inside a call to it")
    }
}

impl DerefMut for ShellBox {
    fn deref_mut(&mut self) -> &mut ShellI3 {
        self.downcast_mut()
            .expect("the i3 shell (step 8 transition), and not inside a call to it")
    }
}

impl PoiseState {
    /// Call the shell with the engine: the shell is out of `self` for the call, so the engine
    /// can be lent to it as `&mut dyn Engine`.
    pub fn with_shell<R>(&mut self, f: impl FnOnce(&mut dyn Shell, &mut Self) -> R) -> R {
        let mut shell = self.shell.take();
        let result = f(shell.as_mut(), self);
        self.shell = ShellBox(shell);
        result
    }
}
