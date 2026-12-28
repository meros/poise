//! Shortcuts that apps ask for, which work without focus (`poise_global_shortcuts_v1`). The engine
//! speaks with the apps' portal, and the shell has the keys: it decides which shortcuts an app
//! gets and says when they go down and up.

/// The shortcuts that an app asked for at once. Unique in this process.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, PartialOrd, Ord)]
pub struct ShortcutSession(pub u64);

/// One shortcut of an app. Unique in this process.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, PartialOrd, Ord)]
pub struct ShortcutId(pub u64);

/// A shortcut as the app describes it ([`crate::Event::ShortcutsAsked`]). Every text is the app's.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct AskedShortcut {
    pub id: ShortcutId,
    /// Tells the app's shortcuts apart, also in its next session.
    pub name: String,
    /// What it does, for the user.
    pub description: String,
    /// The keys that the app would like, as the freedesktop shortcuts specification writes them
    /// (`CTRL+SHIFT+a`), or nothing.
    pub trigger: String,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ShortcutState {
    Active,
    /// The app named no keys, or none that it can have.
    NoKeys,
    /// The user's config or another app has the keys.
    Taken,
}

/// What an app hears of its shortcuts ([`crate::Effect::TellShortcuts`]).
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ShortcutNews {
    /// `text` names the keys for people.
    Keys {
        shortcut: ShortcutId,
        text: String,
        state: ShortcutState,
    },
    /// The user allows them. Each has its keys already.
    Allowed(ShortcutSession),
    /// It is over: the user said no, or took it back. The shell has forgotten the session.
    Closed(ShortcutSession),
    Pressed(ShortcutId),
    Released(ShortcutId),
}
