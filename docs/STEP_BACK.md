# Step back: the overview of all workspaces

All eight steps are built. The owner chose it on 25 December 2026 among three: this one, a strip with
one large workspace, and a grid of all windows. The reason: Super+Tab is already the strip, Posture's
window search is already the large live windows with typing, and a map of everything was missing.

It also says how the features that show a window somewhere other than where it is get one shared
base. That comes first, in small steps that change nothing on the screen.

## Use

| Do | What happens |
| --- | --- |
| Four fingers up | The workspace shrinks into its place in a grid of all workspaces of that screen. It follows the fingers |
| Four fingers down, Escape | Back to where you were |
| Four fingers sideways | The next workspace, as today |
| Tap Super alone | Opens and closes it |
| Click a window, or Enter | Goes there, with the focus on it |
| Arrows | Mark the next window in that direction, also on the other screen |
| Letters | Filter: windows that do not match fade. Escape empties the field first, then closes |
| Super+letter, Super+Shift+letter | The user's own bindings work as always: go to that workspace, move the marked window there |
| Super+arrow (`focus <direction>`) | As the plain arrows: the mark goes on from the marked window |
| Super+Shift+arrow (`move <direction>`) | The marked window goes one step, through the workspaces as they are shown |
| Drag a window | It lands exactly where the preview shows, also on another screen. One that is in the hand when the overview opens or closes stays there |
| The empty last place | A click goes to an empty workspace, a drop moves the window there. It is the empty one you came from, or else a new one with the lowest free number |

- **Order:** as in the bar (sway's order), never the latest used, so that places stay put.
  While it closes they stay too: it goes nearer to the place that was picked, also when the new
  workspace gets a number in the middle or the empty one that was left is gone.
- **One empty place on each screen, always the last.** An empty workspace that the screen shows is
  that place, whatever its number, and there is no second one beside it. So the grid is the same
  when you come from an empty workspace as from one with windows. When the workspace you are on
  loses its last window it becomes the empty place, and when it gets a window it goes to its place
  in the order. The first version showed the empty workspace in the order and a new place as well:
  two empty frames that did the same.
- **The wallpaper stays put,** at its full size, while the overview opens, is open and closes. Only
  the windows shrink. The first version gave each workspace a small wallpaper of its own on a dim
  background; the owner tried it and wanted one wallpaper with only windows on it.
- **Each picture is the windows of a workspace,** in their layout, with their gaps and shadows and
  nothing behind or around them. Titles of tabs show; the windows behind them do not. Typing finds
  them, and marks their title.
- **A strip is shown whole.** A workspace that scrolls sideways has a picture as wide as all its
  columns, and takes that much more of its row. All pictures have one scale, but for a strip that is
  too long for a row at that scale: it gets a row of its own, as wide as the screen allows, and is
  smaller. So a long strip does not make the others small. Twenty columns of half a screen are 85 px
  high on a 1440x900 screen. What floats above a strip is over the part that the screen shows. A
  window in the hand has the size of the picture below it. The first version cut a strip to what
  the screen shows of it.
- **A thin line** shows a workspace only where no window does: around the empty last place, which
  has a plus sign, and around the one that a carried window is over.
- **Under each picture,** on a small plate so that it can be read on any wallpaper: the key that
  goes there, the name, and the marked window's title or the number of windows. The workspace you
  came from has a filled key.
- **Panels** stay in place at full size, above it, and get their clicks and scrolls. The
  layers `bottom` and `background` stay in place too, below the pictures.
- **Screens:** every screen shows its own workspaces. One with a fullscreen window is left alone,
  unless it has the focus: a film goes on.
- **A click** on the frame or the title of a window counts as the window, and beside its windows as
  the workspace. Nothing in a picture gets a click or a scroll.
- **A drag** starts once the pointer went 4 px, so a click acts when the button comes up. The window
  keeps the size it has in its picture and is above all of them, and a floating one goes where it
  is let go. Escape, or a drop beside the pictures, gives it back and leaves the overview open. A
  floating window that is dragged when the overview opens becomes such a picture, and is itself again
  when it closes.
- **After a drop** you stay where you are, as with `move container to workspace`. The mark is on the
  window, so Enter goes to it. Only a window that lands on a workspace that a screen shows gets the
  focus.
- **`move <direction>` by a key** goes by the pictures, since no workspace is "the one on screen"
  here. The marked window moves in its layout first. At the edge, left and right go to the workspace
  before or after it in the order they are shown, from row to row, and up and down to the picture
  above or below. Only past the last one it goes to the next screen, to the workspace nearest to
  where it came from. The window comes in at the side it came from, beside everything there
  however that is laid out (from above or below, a scrolling strip opens it as a new one), and
  keeps the mark. As after a drop, you stay where you are.
  - Not to the empty last place, unless the next screen has nothing else: with a window the
    workspace goes to its place in the order, so the window could jump back to the start.
  - Not to a screen that is left alone for its fullscreen window, where it would be out of sight.
  - A floating window goes some pixels, as always. A held key does not repeat.
  - `move container to workspace next` and its like count from the marked window's workspace.
  - `move workspace to output` by a key takes the marked window's workspace, and a direction counts
    from the screen that one is on. As always the other screen then shows it and it has the focus.
    The window keeps the mark.
  - When something other than a window is marked, keys that move or close a window do nothing.
  - A command means the same however it is given: by a key, a key that is held down since before,
    a tap, a gesture or a switch. Over IPC it means what it always means.
- **`focus <direction>` by a key** moves only the mark, so after a move it goes on from the window
  that moved and not from where the focus is. The focus stays until Enter or a click. A held key
  does not repeat. `focus next`, `focus parent` and `focus output` still act on the focus.
- **What moves while it is open is seen to move.** A window that a key or a command sends to another
  workspace flies there, above the pictures, from where it was. So do the titles of a group with
  its windows, and a whole workspace that goes to another screen. Pictures that make room glide, and
  their names, lines and the mark go along. The way is straight, also between screens of other
  sizes. A new name fades in. All of it is on one spring, and
  starts when the apps have drawn their new sizes (`crates/poise-look-edge/src/journey.rs`).
- **The lowest free number** is one that no workspace has and that is not assigned to another
  screen. When a key of yours goes to that number, the workspace gets the name from there.
- **Typing** looks in the title and the app of every window. Each word has to be there, in any order.
  What it does not find fades, and so does a whole picture with nothing found in it. The mark goes
  to a window that was found, the arrows go among those only, and Enter does nothing when there is
  none. The field is at the top of the screen with the focus. While a window is dragged, letters do
  nothing.
- **A lock** closes it. **A live switch** closes it, as today.

### Gestures and the key

Two things change in the user's Nix configuration, not in this repository:

- The four lines for four-finger swipes have left `libinput-gestures.conf`. That program reads the
  touchpad itself, so Poise and it both acted on the same swipe.
- `bindsym --tap Super_L poise_overview`, only in the config that Poise alone reads: sway does not
  know `--tap`.

**`--tap` is Poise's own.** It runs at the release when the key was down for less than 400 ms and
nothing else happened: no key, button, scroll, swipe, pinch or drag. This document first said
`--release`. But Super held for a second shows Posture's sheet of keys, and its release would have
opened the overview as well. `--release` stays as in sway, where only another key cancels it.

The same tap closes the overview: it is looked at before the overview gets its keys.

## The rule for who owns what

**If the real window moves, it is Poise. If it is a picture inside a panel, it is Posture.**

| Feature | Owner | After this |
| --- | --- | --- |
| Overview | Poise | On the stage |
| Swipe between workspaces | Poise | On the stage |
| `workspace_transform` | Poise shows, a panel decides | Stays in the window manager; the stage starts from it |
| A tile dragged with the mouse | Poise | One carry |
| A floating window dragged, and snap | Poise | One carry |
| A strip that scrolls | Poise | Uses the fingers; its place stays with the layout |
| `poise_window_scale` | Poise | As it is: a setting of one window, kept with the window |
| `poise_window_zoom` | Poise | The same: on the desktop only, with the wheel or a key |
| Picture in picture | Poise | As it is |
| Super+Tab, the workspace switcher | Poise, since December 2026 | On the stage |
| Pins, the bar's peek, window search | Posture | Share one crate for live pictures |
| Screenshot of a window | Posture | As it is |

Names and the search field are drawn by Poise's look, not by a panel on top. They have to move with
the fingers, and a panel is another program that is a frame or more behind. It costs icons, and
input methods: typing in the overview takes plain characters.

Posture works on sway as before, since nothing it uses there changes. Poise works without Posture.

## The shared base

A part is shared only when two features that exist today use it.

```text
 fingers, keys ──▶ Stage ──▶ Desktop with views ──▶ look
                    ▲  │
        pointer ──▶ Carry ──▶ WM: what would a drop do?
```

### Fingers: how far, and how fast

One type for "a finger holds a value": the travel, the rubber band, the speed over the last 100 ms,
none after 50 ms at rest, and where it lands at the release (position plus 0.2 s of the speed).
Used by the overview, the swipe and the strip. Today `overview.rs` and `swipe.rs` have the rule once
each, with the same numbers.

### Stage: how a workspace is shown

The only place in the shell that writes `Space.view`. It holds, for each output:

- an **arrangement**: a `View` for each space. *Rest*; *given* (what `workspace_transform` says),
  both from the window manager; *side by side* (the swipe); *the row* (the switcher); *all* (the
  overview).
- **how far** it is from one arrangement to another, held by fingers or settling.

It gives three things:

- the `Desktop` that the look draws;
- one key that changes when that changes. It takes the place of the pair of keys in `ShownKey` and
  the two counters `EPOCH`;
- the way back: which space is under a point, and where in that space.

An arrangement is a function of the outputs and the list of workspaces, without state, so it can be
tested alone. Going from any arrangement to any other is one rule. So the overview can open from the
middle of a swipe, and nothing has to know both. The switcher and the overview stay apart: while
one is up, the other does not open.

**`workspace_transform` stays in the window manager.** This document first said that its state should
move to the stage. But a switch to a workspace clears it in the middle of a command list, as in
`workspace 2; workspace_transform "1" 0.8 0 -1061 0`, and what it shows decides which windows are
live. So the window manager is its right owner. The stage starts from the views in the window
manager's desktop, which are *rest* or *given* already, and has no part that knows about
`workspace_transform`.

**One place decides at any time.** While the overview is up, that is the stage. It keeps the places
that the workspaces had when it opened. A `workspace_transform` that comes meanwhile is kept by the
window manager, moves nothing, and shows when the overview has closed. The overview starts from the
window manager's places again when an output shows another workspace, or an output changes.
`crates/poise-harness/tests/stage.rs` tests this, and that the overview opens from the middle of
Super+Tab without a jump.

### Carry: the window in the hand

One state for what the pointer holds: pressed, picked up after 4 px, carried, dropped or given back
([who has the pointer](ENGINE_AND_SHELL.md#who-has-the-pointer)). A floating window really moves, a
tile is a small copy. Where the workspaces are not on the desktop, a floating window is a copy too.

A carry asks the stage which workspace and which point is under the pointer, and the window manager
what a drop there does (`tiled_drop`, unchanged: it works in the workspace's own coordinates). So a
drag in the overview needs no new drop rules, only two more places to drop: a new workspace, and
any point for a floating window.

### Not shared

- **Names, the search field, the marked window.** Only the overview has them, so they are a plain
  part of it: words and places in `Desktop`, which each look draws in its own way.
- **`CompositionMode`.** The trait went with step 2, since the overview was its only overlay.
  Picture in picture stays a plain function.

## Rules that must hold

- **Apps are told nothing** by the overview. A drop tells the windows whose size it changes, as any
  move does. Nothing is stretched: a picture is scaled evenly.
- **At rest it draws nothing** and sets no timer. A frame comes only when a shown app draws.
- **One step of the fingers writes one view for each workspace,** not one for each window, and runs
  no layout. A carried window stays one node group that moves, or the drag shortcut
  (`crates/poise-render/src/kept.rs`) falls back to a full compile.
- **Hidden windows draw only while shown.** They get no frame callbacks today, but for a client that
  captures them (`state/frame_callbacks.rs`). The overview uses the same rule.
- **What is on the screen plays at full speed,** however small it is and however many there are:
  [the rule of the whole of Poise](ENGINE_AND_SHELL.md#what-is-on-the-screen-plays-at-full-speed).
  Step 6 first gave windows below half size 10 pictures a second, and a video in the overview
  stuttered.
- **The first frame is the risk.** Every window needs a small copy to look clear: about 7 MB for a
  full 2880x1800 window and 11 MB for 3840x2160, by arithmetic. Poise keeps 64 MB of them, and more
  while they are in use. A window has one, drawn below half its size.
  A frame makes first copies of at most 12 million pixels, two such windows, nearest first
  (`copies.rs`); until its turn a window is drawn from its full picture. A window that has a copy
  gets a new one with each new picture, in the same frame.
- **Animation time** is the look's, for windows that find their place. The overview has no setting
  of its own. Without animations it opens in one frame with a key, and still follows fingers.

## Commands for any program

| Command or event | What |
| --- | --- |
| `poise_overview` | Opens or closes, as today |
| `poise_overview open\|close` | One of the two |
| `poise_workspace_title <workspace> <text>` | The name under the picture. Without it: the workspace's name without its number |
| IPC event `poise_overview`, `{"change": "open"}` or `"close"` | So that a panel can make room |

Posture sends the names of tasks, and `open` when the user presses the up arrow in Super+Tab. On
sway it sends neither. Before step 5 an overview came as sway's `mode` event, which it is not.

## Steps

Each step lands by itself, with all tests that exist today unchanged
through step 4.

| Step | What | Proof |
| --- | --- | --- |
| 1 | Fingers: one type, used by overview, swipe and strip | `overview.rs`, unit tests of both files |
| 2 | Stage with *rest* and *side by side*; the overview as it is today moves in | `overview.rs`, `never_stretch.rs`, baseline within 10 % |
| 3 | The stage starts from where `workspace_transform` has the workspaces, and wins over it while the overview is up | `stage.rs` |
| 4 | Carry: one state for both drags | `tiled_drag.rs`, `drag_follows_pointer.rs`, `drag_patch.rs` |
| 5 | The arrangement *all*, names, arrows, `open\|close`, tap on Super. **Usable from here** | New: all workspaces in it, zero wake-ups at rest, no configures, each thing that cancels a tap |
| 6 | Small pictures: the limit on callbacks, copies over several frames | New benchmark scene `overview` with 1, 10 and 40 windows |
| 7 | Drag in it, also between screens; the empty place | New: a drop lands where the preview was |
| 8 | Typing | New: filter, Escape twice, Super+letter while open |

In Posture, on its own and in any order: `live`, `feed`, `card`, `scene`, `view` and `gpu` move from
the crate `jump` to one of their own, which pins, the peek and window search use. After step 5: names
of tasks, and the up arrow in Super+Tab.

In the user's settings, with step 5: the key above.

Size, as a guess: steps 1 to 4 about 1000 to 1500 lines, much of it moved; steps 5 to 8 about 1200
to 1600. Nothing here is measured.

## What others taught

- [niri](https://github.com/niri-wm/niri/wiki/Overview): one camera, live windows, the user's keys
  keep working. People ask for [names](https://github.com/niri-wm/niri/discussions/1530), a
  [filter](https://github.com/niri-wm/niri/discussions/1827) and
  [clear small pictures](https://github.com/niri-wm/niri/issues/1470).
- KDE: two steps in one gesture cost it
  [the big desktops to drag between](https://discuss.kde.org/t/plasma-6-0-4-new-overview-effect-causing-dizziness/15595),
  and a new animation [no longer kept up with the fingers](https://bugs.kde.org/show_bug.cgi?id=476536).
- GNOME [tested with users](https://blogs.gnome.org/shell-dev/2020/12/18/gnome-shell-ux-plans-for-gnome-40/):
  sideways for workspaces, up and down for in and out.
- Hyprland [dropped its overview plugin](https://github.com/hyprwm/hyprland-plugins/commits/main/hyprexpo)
  as unmaintained in May 2026.
