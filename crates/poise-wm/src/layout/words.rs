//! What `poise_layout ...` can say to a layout.

use serde::{Deserialize, Serialize};

use super::ColumnWidth;
use crate::command::Direction;

/// Set a number, or change it by an amount.
#[derive(Debug, Clone, Copy, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Adjust {
    Set(f32),
    By(f32),
}

impl Adjust {
    #[must_use]
    pub fn apply(self, now: f32) -> f32 {
        match self {
            Self::Set(v) => v,
            Self::By(d) => now + d,
        }
    }
}

/// How `column_width` changes the focused column of the scrolling strip.
#[derive(Debug, Clone, Copy, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum WidthChange {
    /// To the next of a third, a half and two thirds of the output.
    Cycle,
    Set(ColumnWidth),
    /// By percent of the output's width.
    Grow(f32),
}

/// What moves the viewport of the scrolling strip.
#[derive(Debug, Clone, Copy, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ScrollCommand {
    /// A key or a finger holds the viewport and moves it by this many pixels. It follows 1:1.
    By(f32),
    /// Let go: settle on the nearest column, which gets the focus when the focus scrolled away.
    End,
    /// Let go moving at this many pixels a second (positive scrolls right): settle on the column
    /// nearest to where that speed would carry the viewport, as a flick does.
    Fling(f32),
    /// Put the focused column in the middle.
    Center,
}

/// How `stack_zoom` changes whether, and how far, the stack is zoomed out.
#[derive(Debug, Clone, Copy, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ZoomChange {
    Toggle,
    On,
    Off,
    /// To this many percent, and on. 100 is off.
    To(Adjust),
}

/// A command for the engine of the focused workspace (`poise_layout ...`).
#[derive(Debug, Clone, Copy, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum EngineCommand {
    /// How many windows the master column holds.
    MasterCount(Adjust),
    /// How wide the master column is, in percent.
    MasterRatio(Adjust),
    /// The windows outside of the master column show more, smaller.
    StackZoom(ZoomChange),
    /// The focused window trades places with the first master.
    Promote,
    ColumnWidth(WidthChange),
    Scroll(ScrollCommand),
    /// The focused window joins the column to its left or right.
    Consume(Direction),
    /// The focused window leaves its column for a new one right of it.
    Expel,
    /// The focused window and what it shares its split with lie the other way.
    ToggleSplit,
    /// The two halves of the focused window's split trade places.
    SwapSplit,
    /// Every window gets the same area.
    Balance,
    /// The next window opens at this side of the focused one. `None` takes that back.
    Preselect(Option<Direction>),
}

impl EngineCommand {
    /// How it starts after `poise_layout`.
    #[must_use]
    pub const fn name(&self) -> &'static str {
        match self {
            Self::MasterCount(_) => "master_count",
            Self::MasterRatio(_) => "master_ratio",
            Self::StackZoom(_) => "stack_zoom",
            Self::Promote => "promote",
            Self::ColumnWidth(_) => "column_width",
            Self::Scroll(ScrollCommand::Center) => "center",
            Self::Scroll(_) => "scroll",
            Self::Consume(_) => "consume",
            Self::Expel => "expel",
            Self::ToggleSplit => "toggle_split",
            Self::SwapSplit => "swap_split",
            Self::Balance => "balance",
            Self::Preselect(_) => "preselect",
        }
    }

    /// Whether windows trade places or join another column: not behind a fullscreen window.
    #[must_use]
    pub const fn reorders(&self) -> bool {
        match self {
            Self::Promote | Self::Consume(_) | Self::Expel | Self::SwapSplit => true,
            Self::MasterCount(_)
            | Self::MasterRatio(_)
            | Self::StackZoom(_)
            | Self::ColumnWidth(_)
            | Self::Scroll(_)
            | Self::ToggleSplit
            | Self::Balance
            | Self::Preselect(_) => false,
        }
    }
}
