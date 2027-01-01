//! Windows in plain values: what their apps say of them, and what they are told.

use poise_types::SurfaceId;

use super::Place;
use crate::Serial;

/// Some of the four edges of a rectangle.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct Sides {
    pub left: bool,
    pub right: bool,
    pub top: bool,
    pub bottom: bool,
}

/// Who draws the title bar.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum TitleBar {
    App,
    Host,
}

/// What an app said about the title bar of its window.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum TitleBarWish {
    /// The host may choose.
    Open,
    /// This one is to draw it.
    Drawn(TitleBar),
}

/// What the app of a window is told of it, all at once.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct ToplevelState {
    /// Without what is around the window, such as shadows. 0: the app chooses. `None`: nobody has
    /// said yet, which the app hears as 0.
    pub size: Option<(i32, i32)>,
    pub fullscreen: bool,
    pub maximised: bool,
    /// The edges that touch something. The app draws no shadow there.
    pub tiled: Sides,
    /// The app may offer that.
    pub can_maximise: bool,
    pub can_minimise: bool,
    /// It is the one that the user works with.
    pub activated: bool,
    /// The user drags an edge of it.
    pub resizing: bool,
    /// Nobody sees it, and it need not draw.
    pub suspended: bool,
    /// `None`: it never asked.
    pub title_bar: Option<TitleBar>,
}

/// What the app of a window says of it.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct ToplevelWish {
    pub title: Option<String>,
    pub app_id: Option<String>,
    /// The window that it belongs to, as a dialog does.
    pub parent: Option<SurfaceId>,
    /// 0: there is none.
    pub min_size: (i32, i32),
    pub max_size: (i32, i32),
    /// The part of the surface that is the window, without shadows. `None`: all of it.
    pub geometry: Option<Place>,
}

/// How far an app is with what it was told.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Answers {
    /// The size that it was told last.
    pub latest: (i32, i32),
    /// The one that its last commit answers.
    pub answered: (i32, i32),
    /// That commit answers the last of all.
    pub all: bool,
}

/// What an app did with one of its windows.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ToplevelAct {
    /// It gave it another title.
    Title,
    /// It gave it another parent, or none.
    Parent,
    /// It asks for the whole of `screen`, or of where the window is, or for its place back.
    Fullscreen {
        on: bool,
        screen: Option<poise_types::OutputId>,
    },
    Maximise(bool),
    Minimise,
    /// The user drags the window, by something that the app draws.
    Move,
    /// The same with one or two edges of it.
    Resize(Sides),
    TitleBar(TitleBarWish),
    /// It answers what it was told with `serial`. That counts from its next commit.
    Answered(Serial),
    /// The window it belongs to takes no input as long as this one is open.
    Modal(bool),
}
