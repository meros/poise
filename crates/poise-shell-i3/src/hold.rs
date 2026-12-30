//! Who has the pointer's buttons. There is one [`Owner`] at a time, so the pointer never holds two
//! things, and one function that ends what it holds ([`ShellI3::end_hold`]), whatever the reason.
//!
//! | It has | A swipe begins | The workspaces are shown as pictures | They no longer are | Lock |
//! |---|---|---|---|---|
//! | a window it carries | goes on; lands on the workspace drawn below it, and the swipe ends there | goes on | goes on | given back |
//! | an edge between tiles | the resize is kept, as one step to undo | the same | the same | put back |
//! | a press | goes on | ends | goes on | ends |
//! | a pin | given back | given back | given back | given back |
//! | nothing, or a client has it | – | – | – | – |
//!
//! A window that a drag of its app carries ([`Carry::by_app`]) goes the way of a window it carries, but
//! the pointer is not the shell's alone: the drag goes on in the app, whose button it is.
//!
//! The switcher ends it as Escape does: a window that is carried goes back.
//!
//! What can't go on so, such as the resize of a floating window, is let go where it is. A button
//! that is still down after an early end is a press on nothing until it comes up.
//!
//! The touchpad has an owner of its own (`gesture::Claim`). How a window is carried is in
//! [`crate::carry`], and the edges are in [`crate::seam_drag`].

use poise_desktop::Part;
use poise_math::Point;
use poise_shell::{Effect, Effects, Engine};
use poise_types::WindowId;
use poise_wm::{Over, TiledDrag, WmCommand};

use crate::ShellI3;
use crate::carry::{Carry, How};
use crate::pins::PinPart;
use crate::pointer::ShellAction;
use crate::stage::{Act, Arrangement};

/// How far the pointer goes with the button down before it picks a tile up: a hand is not quite
/// still when it clicks.
pub(crate) const PICK_UP: f32 = 4.0;

/// Who has the pointer's buttons.
#[derive(Debug, Clone, Copy, Default)]
pub(crate) enum Owner {
    #[default]
    Free,
    /// The shell took `button` when it went down at `at`, and takes it when it comes up.
    Press {
        button: u32,
        at: Point,
        on: On,
    },
    Carry(Carry),
    /// An edge between tiles. `from`: where the button went down, until the edge moves.
    Seam {
        button: u32,
        from: Option<Point>,
    },
    /// A pin that it moves.
    Pin {
        key: u64,
        button: u32,
    },
    /// A client's, as the engine says: a drag of its own, an open menu, a locked pointer.
    ClientGrab,
}

/// What a press is on.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum On {
    /// What it does it did when the button went down.
    Nothing,
    /// An entry of the system menu. It acts when the button comes up on it too.
    Entry(usize),
    /// A button of the title bar of a window. It acts when the button comes up on it too.
    Button(WindowId, Part),
    /// A window that the pointer picks up when it goes further, and else clicks.
    Window(WindowId),
    /// A word on the plate of a window that is put away. It acts when the button comes up on it too.
    Plate(WindowId, Act),
    /// A pin, which is picked up and clicked alike.
    Pin(u64, PinPart),
}

/// Why what the pointer holds ends.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum Why {
    /// The button came up.
    Up,
    Escape,
    Lock,
    /// What it holds is no longer there.
    Gone,
    /// Fingers took the workspaces.
    Swipe,
    /// The workspaces are shown as pictures from now on.
    Pictures,
    /// And here they no longer are.
    Desktop,
}

/// What an end does.
enum End {
    Keep,
    Done,
    GiveBack,
}

impl Owner {
    /// The button whose release ends it, if it is known: a client asks to be moved without one.
    /// `None` when no button of the shell's holds anything.
    const fn button(&self) -> Option<Option<u32>> {
        match self {
            Self::Free | Self::ClientGrab => None,
            Self::Press { button, .. } | Self::Seam { button, .. } | Self::Pin { button, .. } => {
                Some(Some(*button))
            }
            Self::Carry(Carry { by_app: true, .. }) => None,
            Self::Carry(carry) => Some(carry.button),
        }
    }

    /// Whether the pointer goes to the shell alone.
    pub(crate) const fn captures(&self) -> bool {
        match self {
            Self::Free | Self::ClientGrab => false,
            Self::Press { on, .. } => matches!(on, On::Window(_) | On::Pin(..)),
            Self::Carry(carry) => !carry.by_app,
            Self::Seam { .. } | Self::Pin { .. } => true,
        }
    }

    /// Whether a drag of an app carries a window.
    pub(crate) const fn is_app_drag(&self) -> bool {
        matches!(self, Self::Carry(Carry { by_app: true, .. }))
    }

    /// Whether a button may take something else.
    pub(crate) const fn is_free(&self) -> bool {
        match self {
            Self::Free | Self::ClientGrab => true,
            Self::Press { on, .. } => matches!(on, On::Nothing),
            Self::Carry(_) | Self::Seam { .. } | Self::Pin { .. } => false,
        }
    }
}

impl ShellI3 {
    /// From now on the pointer has `owner`.
    pub(crate) fn hold(&mut self, owner: Owner, fx: &mut Effects) {
        let captured = std::mem::replace(&mut self.owner, owner).captures();
        if captured != owner.captures() {
            fx.push(if captured {
                Effect::ReleasePointer
            } else {
                Effect::CapturePointer
            });
            fx.push(Effect::Redraw);
        }
    }

    pub(crate) const fn holds_seam(&self) -> bool {
        matches!(self.owner, Owner::Seam { .. })
    }

    /// The press that the pointer has is on `on`.
    pub(crate) fn press_is_on(&mut self, now: On, fx: &mut Effects) {
        if let Owner::Press { button, at, .. } = self.owner {
            self.hold(
                Owner::Press {
                    button,
                    at,
                    on: now,
                },
                fx,
            );
        }
    }

    /// The button of the press that the pointer has, for what takes over from it.
    pub(crate) const fn pressed_button(&self) -> Option<u32> {
        match self.owner {
            Owner::Press { button, .. } => Some(button),
            Owner::Free
            | Owner::ClientGrab
            | Owner::Carry(_)
            | Owner::Seam { .. }
            | Owner::Pin { .. } => None,
        }
    }

    /// The pointer went to `at`: what it holds comes along. Returns whether it holds anything that
    /// does.
    pub(crate) fn hold_moves(&mut self, eng: &mut dyn Engine, at: Point, fx: &mut Effects) -> bool {
        match self.owner {
            Owner::Free
            | Owner::ClientGrab
            | Owner::Press {
                on: On::Nothing | On::Entry(_) | On::Button(..) | On::Plate(..),
                ..
            } => false,
            Owner::Press {
                button,
                at: from,
                on: On::Window(window),
            } => {
                if (at.x - from.x).hypot(at.y - from.y) >= PICK_UP {
                    self.pick_up(eng, window, (button, from), at, fx);
                }
                true
            }
            Owner::Press {
                button,
                at: from,
                on: On::Pin(key, _),
            } => {
                if (at.x - from.x).hypot(at.y - from.y) >= PICK_UP {
                    self.pick_up_pin(key, button, from, fx);
                }
                true
            }
            Owner::Pin { .. } => {
                fx.push(Effect::Redraw);
                true
            }
            Owner::Carry(carry) => {
                self.carry_to(eng, carry, at, fx);
                true
            }
            Owner::Seam { button, from } => {
                self.carry_seam(eng, (button, from), at, fx);
                true
            }
        }
    }

    /// `button` came up. Returns whether it was one that the shell took.
    pub(crate) fn button_up(
        &mut self,
        eng: &mut dyn Engine,
        button: u32,
        fx: &mut Effects,
    ) -> bool {
        let Some(held) = self.owner.button() else {
            return false;
        };
        // Another button changes nothing while one is held.
        if held.is_none_or(|b| b == button) {
            self.drop_carried(eng, fx);
        }
        true
    }

    /// What the pointer holds is let go where it is now.
    pub(crate) fn drop_carried(&mut self, eng: &mut dyn Engine, fx: &mut Effects) {
        if matches!(self.owner, Owner::Carry(_)) && !self.stage.at_rest() {
            // It lands where the places are now, not where the last frame had them.
            self.settle_scene(eng, fx);
        }
        self.follow_stage(eng, fx);
        self.end_hold(eng, Why::Up, fx);
    }

    /// End what the pointer holds, as far as `why` ends it. Returns whether something ended. This
    /// is the only way for a hold to end.
    pub(crate) fn end_hold(&mut self, eng: &mut dyn Engine, why: Why, fx: &mut Effects) -> bool {
        let owner = self.owner;
        let end = match owner {
            Owner::Free | Owner::ClientGrab => End::Keep,
            Owner::Press { on, .. } => match why {
                Why::Up => End::Done,
                Why::Swipe | Why::Desktop => End::Keep,
                Why::Escape | Why::Lock | Why::Gone | Why::Pictures => match on {
                    // It did already what it does. Only its release is awaited.
                    On::Nothing if why != Why::Lock => End::Keep,
                    On::Entry(_) if why == Why::Escape => End::Keep,
                    On::Nothing
                    | On::Entry(_)
                    | On::Button(..)
                    | On::Window(_)
                    | On::Plate(..)
                    | On::Pin(..) => End::GiveBack,
                },
            },
            Owner::Carry(carry) => match why {
                Why::Up => End::Done,
                Why::Escape | Why::Lock | Why::Gone => End::GiveBack,
                Why::Swipe | Why::Pictures | Why::Desktop if self.goes_along(carry) => End::Keep,
                Why::Swipe | Why::Pictures | Why::Desktop => End::Done,
            },
            Owner::Pin { .. } => match why {
                Why::Up => End::Done,
                _ => End::GiveBack,
            },
            Owner::Seam { .. } => match why {
                Why::Up | Why::Swipe | Why::Pictures | Why::Desktop | Why::Gone => End::Done,
                Why::Escape | Why::Lock => End::GiveBack,
            },
        };
        let done = match end {
            End::Keep => return false,
            End::Done => true,
            End::GiveBack => false,
        };
        let at = eng.world().seat().pointer;
        let rest = match (why, owner.button().flatten()) {
            (Why::Up | Why::Lock, _) | (_, None) => Owner::Free,
            (_, Some(button)) => Owner::Press {
                button,
                at,
                on: On::Nothing,
            },
        };
        self.hold(rest, fx);
        fx.push(Effect::Redraw);
        match owner {
            Owner::Press { on, .. } if done => self.click(eng, on, at, fx),
            Owner::Free | Owner::ClientGrab | Owner::Press { .. } => {}
            Owner::Carry(carry) if done => self.land(eng, carry, fx),
            Owner::Carry(carry) => self.give_back(eng, carry, fx),
            Owner::Seam { .. } => self.end_seam(eng, done, at, fx),
            Owner::Pin { .. } => self.end_pin_drag(eng, done, at, fx),
        }
        true
    }

    /// The button came up where it went down, on `on`.
    fn click(&mut self, eng: &mut dyn Engine, on: On, at: Point, fx: &mut Effects) {
        match on {
            On::Nothing => {}
            On::Entry(entry) => {
                let actions = self.release_on_menu(eng.scene(), at, entry);
                self.run_actions(eng, actions, fx);
            }
            On::Button(window, part) => {
                let actions = self.release_on_button(eng.scene(), at, (window, part));
                self.run_actions(eng, actions, fx);
            }
            On::Pin(key, part) => self.click_pin(eng, key, part, at, fx),
            On::Plate(window, act) => {
                let commands = self.stage.click_plate((window, act), at, &self.wm);
                self.go(eng, commands, fx);
            }
            On::Window(window) if self.stage.on_desktop() => {
                let events = self.focus_tile(window);
                self.handle_wm_events(eng, events, fx);
            }
            On::Window(window) => {
                let commands = self.stage.click(window, &self.wm);
                self.go(eng, commands, fx);
            }
        }
    }

    /// Go where the stage said.
    pub(crate) fn go(&mut self, eng: &mut dyn Engine, commands: Vec<WmCommand>, fx: &mut Effects) {
        fx.push(Effect::Redraw);
        if !commands.is_empty() {
            let list = ShellAction::WmList {
                commands,
                stop_at_list_end: true,
            };
            self.run_actions(eng, vec![list], fx);
        }
    }

    /// After anything happened: what the pointer holds goes on, or ends, with what changed below
    /// it.
    pub(crate) fn check_hold(&mut self, eng: &mut dyn Engine, fx: &mut Effects) {
        let grabbed = eng.world().seat().pointer_grabbed;
        match self.owner {
            Owner::Free if grabbed => self.owner = Owner::ClientGrab,
            Owner::ClientGrab if !grabbed => self.owner = Owner::Free,
            _ => {}
        }
        let now = self.stage.arrangement();
        let was = std::mem::replace(&mut self.held_in, now);
        let why = match (was, now) {
            _ if was == now => None,
            (_, Arrangement::Pictures) => Some(Why::Pictures),
            // The switcher takes the pointer, and is no place to drop anything.
            (_, Arrangement::Row) => Some(Why::Escape),
            (Arrangement::Row, Arrangement::Swipe | Arrangement::Desktop) => None,
            (_, Arrangement::Swipe) => Some(Why::Swipe),
            (Arrangement::Pictures, Arrangement::Desktop) => Some(Why::Desktop),
            (Arrangement::Swipe | Arrangement::Desktop, Arrangement::Desktop) => None,
        };
        if let Some(why) = why {
            if now != Arrangement::Desktop {
                // They take the screen, as a click outside of the popups would.
                fx.push(Effect::DismissPopups);
                self.system_menu = None;
            }
            self.end_hold(eng, why, fx);
        }
        if self.is_hold_gone() {
            self.end_hold(eng, Why::Gone, fx);
        }
        self.follow_stage(eng, fx);
        self.check_seam(fx);
    }

    fn is_hold_gone(&self) -> bool {
        match self.owner {
            Owner::Free | Owner::ClientGrab => false,
            Owner::Press { on, .. } => match on {
                On::Nothing => false,
                On::Entry(_) => self.system_menu.is_none(),
                On::Pin(key, _) => !self.has_pin_card(key),
                On::Window(w) if self.stage.on_desktop() => !self.wm.is_draggable_tile(w),
                On::Button(w, _) | On::Window(w) | On::Plate(w, _) => {
                    !self.wm.window_to_node.contains_key(&w)
                }
            },
            Owner::Carry(carry) => match carry.how {
                How::Floating { .. } => !self.wm.is_floating_drag_of(carry.window),
                How::Copy => self.wm.tiled_drag().is_none(),
            },
            Owner::Seam { .. } => !self.wm.has_seams(),
            Owner::Pin { key, .. } => !self.has_pin_card(key),
        }
    }

    /// The pointer stands still, and what is below it may be another place now. The places are
    /// those of the last frame: a frame that moves them is followed by another look here.
    fn follow_stage(&mut self, eng: &mut dyn Engine, fx: &mut Effects) {
        let Owner::Carry(carry) = self.owner else {
            return;
        };
        let at = eng.world().seat().pointer;
        let carried_over: Option<Over> = match carry.how {
            How::Floating { .. } => None,
            How::Copy => self.wm.tiled_drag().and_then(TiledDrag::over),
        };
        if self.stage.over(at, &self.wm) != carried_over {
            self.carry_to(eng, carry, at, fx);
        }
    }

    /// Let the engine settle and draw, so that what follows hits the scene as it is now.
    pub(crate) fn settle_scene(&mut self, eng: &mut dyn Engine, fx: &mut Effects) {
        fx.push(Effect::Redraw);
        eng.settle(self, fx);
    }
}
