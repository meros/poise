//! Sway's gaps: between the windows of a workspace, and between them and the edges of it.
//!
//! Three layers, the later one wins: the gaps of all workspaces ([`WmState::inner_gap`],
//! [`WmState::outer_gap`], [`WmState::side_gaps`]), those that `workspace <name> gaps` gives one
//! name ([`WmState::workspace_gaps`]), and what `gaps ... current` set on one workspace
//! ([`crate::Workspace::gaps`]).

use poise_types::BadValue;
use poise_types::setting::number;
use serde::{Deserialize, Serialize};

use crate::command::CommandError;
use crate::id::WorkspaceId;
use crate::state::{WmEvent, WmState};

/// The largest gap, as an amount and as a result.
pub const MAX_GAP: f32 = 500.0;

/// Which gap a `gaps` line is about.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum GapKind {
    Inner,
    /// All four sides.
    Outer,
    /// Left and right.
    Horizontal,
    /// Top and bottom.
    Vertical,
    Top,
    Right,
    Bottom,
    Left,
}

impl GapKind {
    #[must_use]
    pub fn parse(word: &str) -> Option<Self> {
        Some(match word.to_ascii_lowercase().as_str() {
            "inner" => Self::Inner,
            "outer" => Self::Outer,
            "horizontal" => Self::Horizontal,
            "vertical" => Self::Vertical,
            "top" => Self::Top,
            "right" => Self::Right,
            "bottom" => Self::Bottom,
            "left" => Self::Left,
            _ => return None,
        })
    }

    #[must_use]
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Inner => "inner",
            Self::Outer => "outer",
            Self::Horizontal => "horizontal",
            Self::Vertical => "vertical",
            Self::Top => "top",
            Self::Right => "right",
            Self::Bottom => "bottom",
            Self::Left => "left",
        }
    }

    /// The smallest value. An outer gap may take back what the inner one leaves at the edges.
    #[must_use]
    pub const fn min(self) -> f32 {
        match self {
            Self::Inner => 0.0,
            _ => -MAX_GAP,
        }
    }

    /// Top, right, bottom and left: whether this is about them.
    const fn sides(self) -> [bool; 4] {
        match self {
            Self::Inner => [false; 4],
            Self::Outer => [true; 4],
            Self::Horizontal => [false, true, false, true],
            Self::Vertical => [true, false, true, false],
            Self::Top => [true, false, false, false],
            Self::Right => [false, true, false, false],
            Self::Bottom => [false, false, true, false],
            Self::Left => [false, false, false, true],
        }
    }

    fn expects(self) -> String {
        format!("must be {} to {MAX_GAP}", self.min())
    }
}

/// `gaps <kind> <n>` in a config: `args` is what comes after `gaps`.
///
/// # Errors
///
/// The gap cannot be read, or is out of range.
pub fn parse_gap(args: &[&str]) -> Result<(GapKind, f32), BadValue> {
    let kind = args.first().and_then(|w| GapKind::parse(w));
    let bad = |expects: String| BadValue {
        name: kind.map_or("gaps".to_string(), |k| format!("gaps {}", k.as_str())),
        written: format!("gaps {}", args.join(" ")),
        expects,
    };
    let Some(kind) = kind else {
        return Err(bad(
            "must be inner, outer, horizontal, vertical, top, right, bottom or left, with a number"
                .to_string(),
        ));
    };
    match args {
        [_, word] => number(word, kind.min(), MAX_GAP),
        _ => None,
    }
    .map(|value| (kind, value))
    .ok_or_else(|| bad(kind.expects()))
}

/// What `gaps <kind> all|current <change> <n>` does with the gap.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum GapChange {
    Set,
    Plus,
    Minus,
    /// Between nothing and the amount.
    Toggle,
}

impl GapChange {
    #[must_use]
    pub fn parse(word: &str) -> Option<Self> {
        Some(match word.to_ascii_lowercase().as_str() {
            "set" => Self::Set,
            "plus" => Self::Plus,
            "minus" => Self::Minus,
            "toggle" => Self::Toggle,
            _ => return None,
        })
    }

    fn apply(self, gap: f32, amount: f32) -> f32 {
        match self {
            Self::Set => amount,
            Self::Plus => gap + amount,
            Self::Minus => gap - amount,
            Self::Toggle if gap == 0.0 => amount,
            Self::Toggle => 0.0,
        }
    }
}

/// The gaps of one workspace that differ from the others'.
#[derive(Debug, Clone, Copy, Default, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct OwnGaps {
    #[serde(skip_serializing_if = "Option::is_none")]
    pub inner: Option<f32>,
    /// Top, right, bottom and left.
    #[serde(flatten)]
    pub sides: SideGaps,
}

impl OwnGaps {
    #[must_use]
    pub fn is_empty(&self) -> bool {
        *self == Self::default()
    }

    pub fn set(&mut self, kind: GapKind, value: Option<f32>) {
        if kind == GapKind::Inner {
            self.inner = value;
        }
        self.sides.set(kind, value);
    }

    /// These, and `below` for what they do not say.
    #[must_use]
    pub fn over(&self, below: &Self) -> Self {
        let (a, b) = (self.sides.get(), below.sides.get());
        Self {
            inner: self.inner.or(below.inner),
            sides: SideGaps::of(std::array::from_fn(|i| a[i].or(b[i]))),
        }
    }
}

/// Outer gaps by side; `None` is what `gaps outer` says.
#[derive(Debug, Clone, Copy, Default, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct SideGaps {
    #[serde(skip_serializing_if = "Option::is_none")]
    pub top: Option<f32>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub right: Option<f32>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub bottom: Option<f32>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub left: Option<f32>,
}

impl SideGaps {
    #[must_use]
    pub fn is_empty(&self) -> bool {
        *self == Self::default()
    }

    const fn get(self) -> [Option<f32>; 4] {
        [self.top, self.right, self.bottom, self.left]
    }

    const fn of([top, right, bottom, left]: [Option<f32>; 4]) -> Self {
        Self {
            top,
            right,
            bottom,
            left,
        }
    }

    /// Set the sides that `kind` is about.
    pub fn set(&mut self, kind: GapKind, value: Option<f32>) {
        let mut sides = self.get();
        for (side, about) in sides.iter_mut().zip(kind.sides()) {
            if about {
                *side = value;
            }
        }
        *self = Self::of(sides);
    }
}

/// Take over one `gaps <kind> <n>` of a config, whose earlier lines gave these gaps.
pub fn set_gap(
    inner: &mut f32,
    outer: &mut f32,
    sides: &mut SideGaps,
    (kind, value): (GapKind, f32),
) {
    match kind {
        GapKind::Inner => *inner = value,
        GapKind::Outer => {
            *outer = value;
            *sides = SideGaps::default();
        }
        side => sides.set(side, Some(value)),
    }
}

/// The gaps that a workspace has in the end.
#[derive(Debug, Clone, Copy, Default, PartialEq)]
pub struct Gaps {
    pub inner: f32,
    /// Top, right, bottom and left.
    pub outer: [f32; 4],
}

impl Gaps {
    /// With one inner gap and the same outer one on all sides, as a test would write it.
    #[must_use]
    pub const fn even(inner: f32, outer: f32) -> Self {
        Self {
            inner,
            outer: [outer; 4],
        }
    }

    /// From the edges to the windows: top, right, bottom and left. As in sway, the inner gap is
    /// there too, and a negative outer gap takes back no more than that.
    #[must_use]
    pub fn edges(&self) -> [f32; 4] {
        self.outer.map(|gap| (gap + self.inner).max(0.0))
    }

    /// Nothing between the windows, nor around them.
    #[must_use]
    pub fn is_none(&self) -> bool {
        self.inner <= 0.0 && self.edges().iter().all(|gap| *gap <= 0.0)
    }

    /// `kind` of these changed. sway stops an inner gap at 0 as well.
    fn changed(&self, kind: GapKind, change: GapChange, amount: f32) -> Self {
        let mut next = *self;
        if kind == GapKind::Inner {
            next.inner = change.apply(self.inner, amount).max(0.0);
        }
        for (gap, about) in next.outer.iter_mut().zip(kind.sides()) {
            if about {
                *gap = change.apply(*gap, amount);
            }
        }
        next
    }

    fn in_range(&self) -> bool {
        self.inner <= MAX_GAP && self.outer.iter().all(|gap| gap.abs() <= MAX_GAP)
    }

    /// What of these is not in `below`.
    fn own(&self, below: &Self) -> OwnGaps {
        let differs = |a: f32, b: f32| (a != b).then_some(a);
        let side = |i: usize| differs(self.outer[i], below.outer[i]);
        OwnGaps {
            inner: differs(self.inner, below.inner),
            sides: SideGaps::of([side(0), side(1), side(2), side(3)]),
        }
    }

    fn with(mut self, own: &OwnGaps) -> Self {
        self.inner = own.inner.unwrap_or(self.inner);
        for (gap, side) in self.outer.iter_mut().zip(own.sides.get()) {
            *gap = side.unwrap_or(*gap);
        }
        self
    }
}

impl WmState {
    /// The gaps of a workspace without any of its own.
    fn shared_gaps(&self) -> Gaps {
        Gaps::even(self.inner_gap.max(0.0), self.outer_gap).with(&OwnGaps {
            inner: None,
            sides: self.side_gaps,
        })
    }

    /// The gaps that the config gives `workspace`, on `shared`.
    fn named_gaps(&self, workspace: WorkspaceId, shared: Gaps) -> Gaps {
        let named = self
            .workspaces
            .get(&workspace)
            .and_then(|w| self.workspace_gaps.get(&w.name));
        named.map_or(shared, |own| shared.with(own))
    }

    /// The gaps set for `workspace`, before `smart_gaps`.
    #[must_use]
    pub fn set_gaps_of(&self, workspace: WorkspaceId) -> Gaps {
        let named = self.named_gaps(workspace, self.shared_gaps());
        let own = self.workspaces.get(&workspace).map(|w| w.gaps);
        own.map_or(named, |own| named.with(&own))
    }

    /// `gaps <kind> all|current <change> <amount>`.
    pub(crate) fn change_gaps(
        &mut self,
        kind: GapKind,
        current: bool,
        change: GapChange,
        amount: f32,
        events: &mut Vec<WmEvent>,
    ) -> Result<(), CommandError> {
        let active = self.active_workspace_id();
        let shared = self.shared_gaps();
        let next_shared = if current {
            shared
        } else {
            shared.changed(kind, change, amount)
        };
        let next: Vec<(WorkspaceId, Gaps)> = self
            .workspaces
            .keys()
            .filter(|id| !current || active == Some(**id))
            .map(|id| (*id, self.set_gaps_of(*id).changed(kind, change, amount)))
            .collect();
        if !next.iter().all(|(_, gaps)| gaps.in_range()) || !next_shared.in_range() {
            return Err(CommandError::failed(format!(
                "gaps {}: {}",
                kind.as_str(),
                kind.expects()
            )));
        }
        if !current {
            let outer_before = self.outer_gap;
            self.inner_gap = next_shared.inner;
            let [first, rest @ ..] = next_shared.outer;
            if rest.iter().all(|side| *side == first) {
                self.outer_gap = first;
            }
            let base = Gaps::even(self.inner_gap, self.outer_gap);
            self.side_gaps = next_shared.own(&base).sides;
            // Only what the command is about: the rest stays the config's.
            if kind == GapKind::Inner {
                self.overrides.inner_gap = Some(self.inner_gap);
            } else {
                if kind == GapKind::Outer || self.outer_gap != outer_before {
                    self.overrides.outer_gap = Some(self.outer_gap);
                }
                self.overrides.side_gaps = Some(self.side_gaps);
            }
            events.push(WmEvent::SettingsChanged);
        }
        for (id, gaps) in next {
            let own = gaps.own(&self.named_gaps(id, next_shared));
            if let Some(workspace) = self.workspaces.get_mut(&id) {
                workspace.gaps = own;
            }
            self.relayout_workspace(id, events);
        }
        Ok(())
    }

    /// `workspace <name> gaps <kind> <n>`: for that name, also when there is no such workspace yet.
    pub(crate) fn name_gaps(
        &mut self,
        name: &str,
        kind: GapKind,
        value: f32,
        events: &mut Vec<WmEvent>,
    ) {
        for named in [&mut self.workspace_gaps, &mut self.overrides.workspace_gaps] {
            let named = named.entry(name.to_string()).or_default();
            named.set(kind, Some(value));
        }
        events.push(WmEvent::SettingsChanged);
        let id = self.workspaces.values().find(|w| w.name == name);
        if let Some(id) = id.map(|w| w.id) {
            if let Some(workspace) = self.workspaces.get_mut(&id) {
                workspace.gaps.set(kind, None);
            }
            self.relayout_workspace(id, events);
        }
    }

    /// Take back what `gaps ... current` set, for a config that is read again. Whether there was
    /// anything.
    pub fn forget_own_gaps(&mut self) -> bool {
        let gaps = self.workspaces.values_mut().map(|w| &mut w.gaps);
        gaps.fold(false, |any, gaps| any | !std::mem::take(gaps).is_empty())
    }
}

#[cfg(test)]
mod tests {
    use poise_math::Rect;

    use super::*;

    /// Two outputs of 1000x600, workspaces `1` and `2` on them, a window on each.
    fn desk() -> (WmState, WorkspaceId, WorkspaceId) {
        let mut wm = WmState::new();
        let (a, _) = wm.add_output("A", Rect::new(0.0, 0.0, 1000.0, 600.0), 1.0);
        let (b, _) = wm.add_output("B", Rect::new(1000.0, 0.0, 1000.0, 600.0), 1.0);
        let (a, b) = (
            wm.outputs[&a].active_workspace,
            wm.outputs[&b].active_workspace,
        );
        wm.focus_workspace_by_id(b, &mut Vec::new());
        wm.open_window("b", "b");
        wm.focus_workspace_by_id(a, &mut Vec::new());
        wm.open_window("a", "a");
        wm.inner_gap = 4.0;
        (wm, a, b)
    }

    fn run(wm: &mut WmState, line: &str) {
        for result in wm.run_commands(line).1 {
            assert_eq!(result, Ok(()), "{line}");
        }
    }

    #[test]
    fn current_changes_one_workspace_and_all_changes_each() {
        let (mut wm, a, b) = desk();
        let before = wm.workspace_area(b);
        run(&mut wm, "gaps inner current set 20");
        assert_eq!(wm.set_gaps_of(a), Gaps::even(20.0, 0.0));
        assert_eq!(wm.set_gaps_of(b), Gaps::even(4.0, 0.0));
        assert_eq!(wm.workspace_area(b), before, "the other output stays");
        assert_eq!(wm.workspace_area(a), Rect::new(20.0, 20.0, 960.0, 560.0));

        run(&mut wm, "gaps inner all plus 5");
        assert_eq!(wm.set_gaps_of(a).inner, 25.0);
        assert_eq!(wm.set_gaps_of(b).inner, 9.0);
        run(&mut wm, "gaps inner all set 3");
        assert_eq!(
            (wm.set_gaps_of(a).inner, wm.set_gaps_of(b).inner),
            (3.0, 3.0)
        );
        assert!(wm.workspaces.values().all(|w| w.gaps.is_empty()));
        assert_eq!(wm.inner_gap, 3.0);
    }

    #[test]
    fn sides_plus_minus_and_toggle() {
        let (mut wm, a, b) = desk();
        run(
            &mut wm,
            "gaps top current set 30, gaps horizontal current set 10",
        );
        assert_eq!(wm.set_gaps_of(a).outer, [30.0, 10.0, 0.0, 10.0]);
        assert_eq!(wm.workspace_area(a), Rect::new(14.0, 34.0, 972.0, 562.0));
        run(
            &mut wm,
            "gaps left current plus 5; gaps right current minus 5",
        );
        assert_eq!(wm.set_gaps_of(a).outer, [30.0, 5.0, 0.0, 15.0]);
        run(&mut wm, "gaps vertical all toggle 8");
        assert_eq!(wm.set_gaps_of(a).outer, [0.0, 5.0, 8.0, 15.0]);
        assert_eq!(wm.set_gaps_of(b).outer, [8.0, 0.0, 8.0, 0.0]);
        run(&mut wm, "gaps outer all set 6");
        assert_eq!(wm.set_gaps_of(a), Gaps::even(4.0, 6.0));
        assert_eq!((wm.outer_gap, wm.side_gaps), (6.0, SideGaps::default()));
        // An outer gap takes back no more than the inner one, which stops at 0.
        run(&mut wm, "gaps outer all set -10");
        assert_eq!(wm.workspace_area(a), Rect::new(0.0, 0.0, 1000.0, 600.0));
        run(&mut wm, "gaps inner all minus 50");
        assert_eq!(wm.set_gaps_of(a).inner, 0.0);
    }

    #[test]
    fn a_name_has_gaps_of_its_own_before_its_workspace_is_there() {
        let (mut wm, a, _) = desk();
        run(&mut wm, "workspace 7 gaps outer 40; workspace 7 gaps top 1");
        assert_eq!(wm.active_workspace_id(), Some(a), "it switches to nothing");
        run(&mut wm, "workspace 7");
        let seven = wm.active_workspace_id().unwrap();
        assert_eq!(wm.set_gaps_of(seven).outer, [1.0, 40.0, 40.0, 40.0]);
        run(&mut wm, "gaps outer all set 0");
        assert_eq!(wm.set_gaps_of(seven).outer, [0.0; 4]);
        wm.forget_own_gaps();
        assert_eq!(wm.set_gaps_of(seven).outer, [1.0, 40.0, 40.0, 40.0]);
    }

    #[test]
    fn a_bad_gap_fails_and_changes_nothing() {
        let (mut wm, a, _) = desk();
        for (line, error) in [
            ("gaps inner all set 501", "must be 0 to 500"),
            ("gaps inner current plus -1", "must be 0 to 500"),
            ("gaps outer all set -501", "must be -500 to 500"),
            ("gaps inner all plus 499", "must be 0 to 500"),
            ("gaps inner all set x", "must be 0 to 500"),
            ("gaps middle all set 3", "must be inner, outer"),
            ("workspace 3 gaps inner 501", "must be 0 to 500"),
        ] {
            let result = wm.run_commands(line).1.pop().unwrap();
            let text = result.unwrap_err().to_string();
            assert!(text.contains(error), "{line}: {text}");
            assert_eq!(wm.set_gaps_of(a), Gaps::even(4.0, 0.0), "{line}");
        }
    }
}
