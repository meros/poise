//! What a case is: what it needs, what to do, what should happen, and the function that does it.

use crate::stage::Stage;

/// One thing that an awkward app does.
pub struct Case {
    /// For the command line, in small letters with dashes.
    pub name: &'static str,
    pub group: Group,
    pub title: &'static str,
    /// What a person does, in a sentence.
    pub to_do: &'static str,
    /// What should happen, in a sentence.
    pub expect: &'static str,
    pub needs: &'static [Need],
    /// What it changes outside of its own windows, for a moment. Such a case is not part of `all` in
    /// a session that somebody uses.
    pub changes: Option<&'static str>,
    pub run: fn(&mut Stage) -> Outcome,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
pub enum Group {
    Input,
    Windows,
    Clipboard,
    Picture,
    Capture,
    Poise,
    Notifications,
    Portals,
    System,
}

impl Group {
    pub const ALL: [Self; 9] = [
        Self::Input,
        Self::Windows,
        Self::Clipboard,
        Self::Picture,
        Self::Capture,
        Self::Poise,
        Self::Notifications,
        Self::Portals,
        Self::System,
    ];

    /// For the command line.
    #[must_use]
    pub const fn name(self) -> &'static str {
        match self {
            Self::Input => "input",
            Self::Windows => "windows",
            Self::Clipboard => "clipboard",
            Self::Picture => "picture",
            Self::Capture => "capture",
            Self::Poise => "poise",
            Self::Notifications => "notifications",
            Self::Portals => "portals",
            Self::System => "system",
        }
    }

    #[must_use]
    pub const fn title(self) -> &'static str {
        match self {
            Self::Input => "Input",
            Self::Windows => "Windows",
            Self::Clipboard => "Drag and clipboard",
            Self::Picture => "Picture",
            Self::Capture => "Capture and lists",
            Self::Poise => "Poise's own",
            Self::Notifications => "Notifications, tray and players",
            Self::Portals => "Portals and permissions",
            Self::System => "System services",
        }
    }
}

/// Something that has to be there for a case to run.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Need {
    /// A Wayland global, and the oldest version that will do.
    Global(&'static str, u32),
    /// A name on the session bus, which is running or can be started.
    Service(&'static str),
    /// The system bus of `fussy session`, where the services are made up.
    MadeUpSystem,
}

impl Need {
    /// The interface or the name.
    #[must_use]
    pub const fn name(self) -> &'static str {
        match self {
            Self::Global(name, _) | Self::Service(name) => name,
            Self::MadeUpSystem => "a session of `fussy session`",
        }
    }
}

/// How a case ends when it does not reach its end.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Stop {
    /// The compositor or the shell did something else than it should.
    Failed(String),
    /// Nothing is wrong so far, but the rest needs somebody who does this.
    NeedsPerson(String),
    /// It turned out that something is missing here.
    NotOffered(String),
    /// Somebody stopped it.
    Cancelled,
}

pub type Outcome<T = ()> = Result<T, Stop>;

impl PartialEq for Case {
    fn eq(&self, other: &Self) -> bool {
        self.name == other.name
    }
}
