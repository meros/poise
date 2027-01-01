//! What the shell wants to run when it starts waits until the session is up.
//!
//! Pure: names no Wayland type.

#[derive(Debug, Default)]
pub(super) struct Startup {
    shell: Shell,
    commands: Vec<String>,
}

#[derive(Debug, Default, Clone, Copy, PartialEq, Eq)]
enum Shell {
    #[default]
    NotYet,
    Starting,
    Started,
}

impl Startup {
    /// Whether the shell is to start now: it does once.
    pub(super) fn begin(&mut self) -> bool {
        let first = self.shell == Shell::NotYet;
        if first {
            self.shell = Shell::Starting;
        }
        first
    }

    pub(super) fn shell_started(&mut self) {
        self.shell = Shell::Started;
    }

    /// The shell wants `command` to run. Gives it back when it may run at once.
    pub(super) fn hold(&mut self, command: String) -> Option<String> {
        if self.shell != Shell::Starting {
            return Some(command);
        }
        self.commands.push(command);
        None
    }

    /// The session is up: what waited, in its order.
    pub(super) fn take(&mut self) -> Vec<String> {
        std::mem::take(&mut self.commands)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn only_what_the_shell_starts_with_waits() {
        let mut startup = Startup::default();
        assert!(startup.begin());
        assert_eq!(startup.hold("bar".into()), None);
        assert_eq!(startup.hold("wallpaper".into()), None);
        startup.shell_started();
        assert_eq!(startup.hold("editor".into()), Some("editor".into()));
        assert_eq!(startup.take(), ["bar", "wallpaper"]);
        assert!(startup.take().is_empty());
        assert!(!startup.begin(), "a shell starts once");
    }
}
