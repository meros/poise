# Engine and shell

Poise is an engine for window systems, and the i3-like window manager is a shell on top of it. This page
covers the two contracts between the parts and the rules that hold across them: when the loop wakes, when
a new layout shows, how things move, and who decides what. Read [ARCHITECTURE.md](ARCHITECTURE.md) first
for the map.

- [The idea](#the-idea)
- [Contract 1: engine and shell](#contract-1-engine-and-shell)
- [Contract 2: window manager and look](#contract-2-window-manager-and-look)
- [Crates](#crates)
- [The loop](#the-loop)
- [The settle rule](#the-settle-rule)
- [Never stretch](#never-stretch)
- [Motion and velocity](#motion-and-velocity)
- [What is on the screen plays at full speed](#what-is-on-the-screen-plays-at-full-speed)
- [Windows in a panel](#windows-in-a-panel)
- [Shortcuts of apps](#shortcuts-of-apps)
- [Who decides what](#who-decides-what)
- [Who has the pointer](#who-has-the-pointer)
- [The overview and swipes](#the-overview-and-swipes)

## The idea

Three questions are kept apart. What exists? Where should it be? What does that look like?

```mermaid
flowchart LR
    engine[Engine] -- "events, World" --> wm[Window manager]
    wm -- "Plan, effects" --> engine
    wm -- Desktop --> look[Look]
    look -- Scene --> engine
```

| Name | Meaning |
| --- | --- |
| World | The engine's read-only description of windows, outputs, devices and the seat |
| Plan | What clients and the keyboard should be told: sizes, states, focus |
| Desktop | What the window manager tells the look: windows, groups, rectangles, focus |
| Scene | What should be drawn |

Each of these is state, not a message. A look never hears "this window just moved". It gets the whole
desktop and compares it with what it drew last, so it cannot miss a step or see two in the wrong order.

## Contract 1: engine and shell

The crate `poise-shell`. Nothing in it mentions a workspace, a group, a tab or a title bar. The core of
`trait Shell` (`poise-shell/src/shell.rs`):

```rust
fn start(&mut self, eng: &mut dyn Engine, fx: &mut Effects);
fn event(&mut self, eng: &mut dyn Engine, ev: &Event, fx: &mut Effects) -> Handled;
fn plan(&mut self, world: &World, now_ms: u64) -> &Plan;               // kept while nothing changed
fn draw(&mut self, frame: &Frame<'_>, scene: &mut SceneGraph) -> bool; // false: nothing to draw
fn snapshot(&self) -> Vec<u8>;                                         // for a live switch
fn restore(&mut self, eng: &mut dyn Engine, bytes: &[u8], fx: &mut Effects);
```

- **`World`** (`poise-shell/src/world.rs`) has each window's title, app id, X11 class, process, parent and size limits,
  where its app was started, and whether it is urgent and has content. It also has the outputs, the
  devices, the seat, and whether the session is locked. Only the engine changes it.
- **`Event`** (`poise-shell/src/event.rs`): a window opened, changed, closed or returned after a switch;
  a client's request; outputs and devices; keys, pointer, gestures and switches; timers and frames; the
  lock.
- **`Plan`** (`poise-shell/src/lib.rs`): for every open window its size, output, states and who draws its
  frame; the keyboard focus; which panels a fullscreen window hides; whether the pointer drags a window.
- **`Effect`**: redraw, close, spawn, quit, set a timer, capture or move the pointer, change an output,
  new engine settings.
- **`Engine`** is what the shell may ask in return: the world, the scene as last drawn, the time. Its
  other methods are optional services for shells with IPC or automation, such as capture, injected input
  and sockets of their own.

The engine hands out `WindowId` and `OutputId`. Several windows may be `activated`, but the keyboard goes
to one place.

The shell draws into `poise-scene`. A node for a window draws its whole surface tree, and the engine adds
subsurfaces and popups. A window may be drawn several times; one of its nodes is the anchor, where popups
attach. The engine implements blur, shadow and glass, and the look chooses where to use them. Panels are
the engine's own nodes, and the shell can give them a material by namespace.

`poise-shell-float` is a small floating shell written on this contract alone. It keeps the engine honest:
nothing i3-specific can leak in without breaking it. Run it with `poise --shell float`.

## Contract 2: window manager and look

The crate `poise-desktop`. The engine never sees it, and a shell that does not fit it can skip it. It
describes framed windows in spaces that can move.

- **`Desktop`** (`poise-desktop/src/lib.rs`) has the spaces, the items from bottom to top (a window, or a
  tabbed or stacked group), the focus, and previews of where something will land. It holds every open
  window, hidden ones too. There is one space per workspace, and a second one for what stands still on a
  workspace that scrolls.
- **`Placement`** has a window's outer and content rectangle, whether it shows, how a change should feel
  (`Motion`), its part of the plan, and its frame. Its `view` moves or scales the drawn window without
  telling the client.
- **`Frame`** and **`StyleOverrides`** (`poise-desktop/src/frame.rs`) have the kind of frame, the title,
  which buttons work, and what rules, users and the shell set for this window: width, blur, shadow, badge.
- **`LookMetrics`** (`poise-desktop/src/look.rs`) is what layout must know about a look: border widths and
  title heights, per output.
- **`Part`** (`poise-desktop/src/hit.rs`) is a button, an edge or a title that can be pressed.
  `Look::part_at` names the one at a point, and the shell asks nobody else.
- **`trait Look`** has `output_metrics`, `draw`, and `clear` for when another look takes over.

Rules:

- The content rectangle is computed in one place, `LookMetrics::content_rect`. Plan, look and IPC read it.
- `Desktop::items` is the only stacking order. The order of the spaces means nothing.
- `Desktop::plan` is the only function that makes the engine's plan.
- The look shows a window as active from `states.activated`, not from the focus. Otherwise opening a menu
  would change the title.
- Neither the window manager nor the look contains the word "agent". `poise-presence` turns an agent's
  state into `StyleOverrides`.

The looks are `edge`, the default, and `retro`. `poise_look` changes between them while Poise runs.

## Crates

Two dependency rules keep the contracts real. `dev/check-crate-deps.py` checks them in `just check` and
`nix flake check`:

1. Each crate of the engine has a list of the crates that it may depend on, `MAY` in that script, and none of
   them is a window manager, a look or a shell. The crates with one are the engine.
2. A window manager and a look never reach each other, not even through a third crate.

So [`poise-wayland`](ARCHITECTURE.md#protocols-and-sockets), which speaks with the apps, reaches none of the
crates for the scene, the shell, the input, the picture and the screens. [`fussy`](FUSSY.md), which tests Poise from
outside, has a list as well: `poise-wire` alone.

The tests of an engine crate keep to its list too. Those that do not yet are in `dev/crate-deps-allowlist.txt`, which
only gets shorter.

The same script holds [layouts](LAYOUT_ENGINE.md) to the few types they may use.

`dev/check-smithay-uses.py` runs beside it. It compares the modules of `vendor/smithay` that each crate names
with `dev/smithay-uses.txt`, and that list only gets shorter.

`dev/check-pure-files.py` looks into files. One that begins with `//! Pure: names no Wayland type.` is a table or a
state machine that can be tested without an app, and it stays that.

### What belongs in PoiseState

`PoiseState` (`poise-backend/src/state.rs`) is what the loop hands to every callback. It joins the parts of the engine
and passes on what one has to tell another. A method on it reaches all of them, so it should hold no rule and no state
of its own.

A new feature is a type of its own in a file of its own: private fields, and methods that take the values they need and
return what is to be done. `PoiseState` has it as one field, and the code that calls it there is a few lines.

Many files are older than this. `dev/poise-state-files.txt` lists those with an `impl PoiseState`, and
`dev/check-poise-state.py` keeps the list from growing.

## The loop

- **Events are handled where they happen.** A protocol handler changes `World` and calls `Shell::event`
  right there. The effects wait in a queue.
- **Settling** carries out the effects, takes the plan, and sends focus and configures. It happens before
  each key or button, after each message on a socket, and at the end of a turn. It draws nothing.
- **The shell draws only when it asked to.** Buffers, running motion and the pointer are drawn without
  it. A question over IPC, or a pointer that only moves, does not run the look.
- **The shell sees input first.** `Handled::Yes` keeps an event from the client, and the engine makes sure
  that the release follows its press. While a menu holds the pointer, a press belongs to the menu.
- **Hits use the scene as last drawn,** because that is what the user saw. Keyboard focus uses the plan.
- **When nothing moves, the loop sleeps.** An idle Poise does not wake up at all, and the benchmark fails
  if it does.

While the shell holds the pointer, it gets the newest position once a frame, right before the frame is
drawn. Window and pointer come from one reading and leave together. On a real screen such a frame starts
as late as the previous frames allow (`poise-backend/src/drm/late_draw.rs`), except with a variable
refresh rate. A step of a drag writes the nodes of one window.

## The settle rule

A layout change that touches several windows appears all at once, as in sway. Poise asks each window for
its new size, and shows the change when all of them have drawn it. The code is
`poise-backend/src/transaction.rs`.

| Situation | What happens |
| --- | --- |
| A single change: a key, a command, a window that opens or closes | Waits at most 50 ms (`settle_hold_ms`; `0` never waits) |
| A drag, a resize key, a held key | Never waits, and shows with the next frame |
| A window that is too slow | Shows its old picture, cut and never stretched, until it has drawn |
| No answer for 200 ms | The window is *behind*, and nobody waits for it until it has caught up |

So a hung app costs one short wait, not one for every action. Changes that share no window run side by
side, and a slow window does not hold another workspace or screen. Popups, panels and the lock screen
never take part, and a held layout never delays the lock.

An answer is an `ack_configure` of the requested size or a later one, and the commit after it. A configure
that repeats what the client already has is not waited for. While a change is held, the look keeps the old
layout of that space whole.

**Apps are told first.** The new size and scale leave Poise before the frame of the change is drawn. An
app may be waiting for a frame callback, so it gets one along with its new size, or as soon as it asks for one
before it has drawn that size. An app in a hidden tab or on another workspace also gets one when it comes into
view. That is at most one per change, and never sooner than one refresh after the last. In a run of
new sizes less than 100 ms apart, as from a held key, only the first gives a window in sight a callback early,
and while the pointer drags a window none does: there the screen's refreshes set the pace. The first configure of a window already has the scale of the output it opens on.

**A new window takes space once it has content.** An app that opens a window and never draws leaves no
gap. Its first configure has the size it will get. The windows beside it keep their place until they can
make room, and the new one is drawn below them meanwhile.

## Never stretch

A client's picture is drawn at the size it was made for. This holds for every change of size: moves,
swaps, resizes, windows that open or close, fullscreen, and a new scale. Stretching a picture until the
app catches up would distort its content on every resize.

Instead the frame moves from the old rectangle to the new one and cuts its content, while the content
fades from the old picture to the new, each at its own size from the top left corner. Where a picture
does not reach, its last row and column of pixels repeat. The fade starts when the new picture arrives, or
after 200 ms.

- A window that grows without a fade, as in a drag, repeats its last pixels too, until its client has
  drawn the size it was asked for (`Transactions::lags`, `SurfaceSource::lags`). A client that answers
  with a smaller size of its own is left at that.
- A cut picture moves to whole pixels together with its frame, so a moving edge does not stretch it by a
  fraction.
- A see-through window keeps the same colour in every frame of the fade, with the blurred wallpaper behind
  it, or the blurred windows while others move beneath.
- The look `retro` jumps and never animates.

Even scaling is allowed where it is the point: `poise_window_scale`, `poise_window_zoom`, a zoomed-out
stack, the overview and the switcher, a tile in the hand, windows that open and close,
a window in a panel, and a workspace that another one replaces.

**The app does not wait for the fade.** The first frame of a fade copies the old picture, and the app gets that
buffer back when the GPU is done with the frame. Chrome has few buffers: with one of them kept for the whole
fade, it answered a second change of size up to 200 ms late. GLES cannot copy a video or a picture with more than
8 bits a channel, so those buffers still go back when the fade ends.

The code is in the look's cross-fade (`poise-look-edge/src/reconciler/resize.rs`) and the renderers'
cross-fade shaders. The harness tests `never_stretch` and `resize_no_stretch` check every frame, and
`resize_lag` checks what shows until the client has drawn.

## Motion and velocity

The window manager says why something moved, and the look picks the movement:

| `Motion` | Means | Drawn as |
| --- | --- | --- |
| `Follow` | A finger or the pointer holds it | It jumps, and the scene measures its speed |
| `Settle` | It finds its place | A spring that starts with the speed of the last 100 ms |
| `SettleFast` | The same, after a resize key | A spring that arrives in about a frame |
| `Jump` | It has nowhere to come from | No motion |

A finger that takes something still on its way does not make it jump: it goes along with the finger, and
the rest of that way runs out meanwhile.

The speed counts by when the samples came, not by when frames were drawn. If the finger rested for 50 ms
before the release, the spring starts from rest. Neither the window manager nor the look handles a speed
itself; the scene does.

**A motion is a function of time.** It has a start, a speed, a start time, a goal and a spring, and its
place at any moment comes from a formula (`Motion` in `poise-math/src/motion.rs`). Nothing is stepped, so
the same goals at the same times land on the same places at 60, 120 and 240 Hz and with uneven frames.

- **One clock** (`SceneGraph::begin`) is made from the refreshes and drives springs, fades and cross-fades
  alike. It advances at most 50 ms a frame and stands still while nothing moves. Double clicks, the wait
  for a client and the speed of a finger use real time.
- **A goal set between two refreshes** starts its motion at that moment.
- **A window's geometry is one motion** (`SceneGraph::move_frame`): its place as drawn, the scale of its
  content, the border and the corners. The size it is laid out at is the drawn size divided by the scale,
  so a zoom in place never moves the frame or stretches anything.
- **A new goal keeps the speed** of the motion it replaces. A softer spring takes over no more speed than
  it can stop within the distance left. Without that limit, a change right after a quick resize key would
  carry a window far past its goal. Only a finger throws.
- **Between workspaces** a window lies above all of them and heads for its place as seen through the
  workspace at that moment. It arrives even while the workspace itself moves.

[Laws 8 and 10](LAYOUT_ENGINE.md#laws) are the tested form of this.

## What is on the screen plays at full speed

A window that can be seen gets its frame callbacks and presentation feedback from the screen it is on, for
every frame. It is never slowed down because it is small, because there are many, or because a frame might
be late. Throttling small windows saves work, and makes videos in the overview stutter.

Work is saved elsewhere:

- What is off the screen draws nothing: another workspace, another tab, a place outside the screen. A
  window that a client captures is the exception.
- A [small copy](#small-copies) of a window is made again only when the window has a new picture.
- At rest nothing is drawn and no timer runs.

## Windows in a panel

A panel can show a window live without ever getting a picture of it. It names the window, and Poise draws
the window itself at that place in the panel. Nothing is copied for the panel, and the panel does not
redraw when the window does. The protocol is `poise_window_view_v1`
([`poise-window-view-v1.xml`](../../crates/poise-wayland/protocols/poise-window-view-v1.xml)), and
[PANELS.md](../PANELS.md) covers the panel's side.

- **The panel gives** the window's `ext-foreign-toplevel-list` identifier, a rectangle in its own surface,
  which part of the window to show, and how round the corners are. All of it applies with the panel's next
  commit, together with what the panel draws around the window.
- **Poise draws** the window over the panel's own picture and under its subsurfaces. The window keeps its
  shape and fills the rectangle, and what does not fit is cut. It moves, fades and closes with the panel,
  and plays at full speed even from a hidden workspace.
- **A new size** fades from the old picture to the new one and never stretches, in the time the look gives
  a resize (`EngineConfig::crossfade_ms`).
- **Access** is limited to programs that may capture windows, so no program from a sandbox has it. The
  panel never gets the picture and is not told whether the window exists.
- **In a screen share** a private window is covered here too. While the screen is locked, nothing of the
  window is drawn.

Inside, this is the clone node that the overview uses (`CloneNode`), placed by a client. The harness test
`window_views` checks it.

The shell uses the same for cards of its own. `Shell::window_views` lists views, each with the node of the
shell that it goes into, and the engine draws, paces and covers them like those of a panel.
[Pins](../PINS.md) are made this way.

## Shortcuts of apps

An app can have keys that work while another window has the focus, such as push-to-talk. `poise-portal`
asks for them with `poise_global_shortcuts_v1`
([`poise-global-shortcuts-v1.xml`](../../crates/poise-wayland/protocols/poise-global-shortcuts-v1.xml)).
The engine only translates; the shell decides (`Event::ShortcutsAsked`, `Effect::TellShortcuts`).

- **The config comes first.** A key that it binds is never an app's, in any mode. The app is told that the
  key is taken, and gets it when a reload frees it. Of two apps, the one that asked first has the key.
- **Only a real keyboard counts,** not a virtual one and not a command. While the session is locked or away,
  or a window has the shortcuts for itself (a remote desktop), no app hears a key.
- **A press is always followed by a release,** also when the session locks, the config takes the key, or Poise
  dies. In the last case `poise-host` sends it.
- **Some keys need Ctrl, Alt or Super:** all but the function keys, the media keys and a few like Pause. Otherwise
  an app could take a key that one writes with.
- **What was allowed** is in `global-shortcuts.json` in Poise's state folder, by app id and with the words and
  keys that the app gave. For anything else the user is asked, in a box that Poise draws. As for
  `poise_approve`, only a real keyboard or mouse answers, and only after the box was on the screen for a
  moment. The user can choose other keys there. `poise_forget_shortcuts` takes it back.

The protocol describes what an app wants, and any of its events may come again. So the ledger of
[`poise-host`](LIVE_SWITCH.md) needs no knowledge of it: the next Poise gets the same requests, finds
them allowed, and answers.

## Who decides what

- **Focus.** The shell says what should have it. The lock, a panel that asks for the keyboard, and an open
  menu come first.
- **Panels.** The engine places them, because the protocol defines how. The shell sees the area that is
  left.
- **Stacking.** Windows are above the layer `bottom` and below `top`, and a fullscreen window hides both.
  The pointer and the lock screen are above everything, and only the engine draws them.
- **Lock.** No key reaches the shell. The shell has declared in advance which bindings work while locked,
  and gets "binding 12 was used". Screenshots by command, pictures of windows and injected input are
  refused in one place (`Engine::refuse_while_locked`), whoever asks. The Wayland protocols for capture
  get a black picture. The lock is confirmed when every lit screen has shown a frame drawn after it.
- **Config.** The shell reads it. The engine gets its settings in one effect, `Configure`.
- **Undo** belongs to the window manager. The result depends on the saved layout and on the screens,
  windows and settings that exist when undoing. A screen that came or went in between is handled as if
  that happened after the undo. A live switch puts its layout on the screens with the same function,
  `settle_on_outputs`.
- **Direct scanout** is the engine's choice. A look helps by drawing nothing over a fullscreen window.
- **Live switch.** The engine keeps the window ids and the shell's snapshot. `restore` comes before the
  first event ([LIVE_SWITCH.md](../LIVE_SWITCH.md)).

## Who has the pointer

The pointer's buttons have one owner (`poise-shell-i3/src/hold.rs`): nobody, a press, a window that is
carried, an edge between tiles, or a client. The pointer can therefore never hold two things. One function
ends what it holds, whatever the reason:

| The pointer has | A swipe begins | The overview opens | The overview closes | Lock |
| --- | --- | --- | --- | --- |
| A window it carries | Goes on; let go, it lands on the workspace drawn below it, and the swipe ends there | Goes on in the pictures | Goes on on the desktop | Given back |
| An edge between tiles | The resize stays, as one step to undo | The same | The same | Put back |
| A press | Goes on | Ends | Goes on | Ends |
| Nothing, or a client has it | – | – | – | – |

- Escape gives back what is held. So does the switcher when it opens, and a window that closes or stops
  floating while in the hand.
- The resize of a floating window, and a floating group, stay where they are when a swipe begins or the
  overview opens. Neither can be carried in a picture.
- After an early end the button is still down. It counts as a press on nothing until it comes up, so no
  client gets half a click.
- A press goes to the first taker (`press` in `poise-shell-i3/src/pointer_events.rs`): an agent's
  request, where it does nothing, an app's question about shortcuts, the notice about the config, the stage,
  the system menu, `floating_modifier`, an edge, a part that the look drew, the client. Motion and the wheel
  ask the first three (`on_card`) before the rest too.

### A drag of an app that has a window

With `xdg_toplevel_drag_v1` an app hangs one of its windows on its own drag and drop: a browser does it with a
tab. Two things then go on at once.

- **The drag is the app's.** The engine offers it to what the pointer is over, as any drag
  (`poise-wayland/src/selection/`, `poise-backend/src/app_drag.rs`). The window in the hand takes no hits, so
  the target is what lies below it.
- **The window is the shell's.** The engine sends `Request::Carry` with the point it is held by, and
  `Request::CarryEnd` when the drag is over. In between it is a window that the pointer carries, with the
  table above. The shell decides alone where it lands.

What ends the drag early:

| | The app hears | The window |
| --- | --- | --- |
| Escape, also while the app has the keyboard | `cancelled` | Lands as if let go over nothing, unless the app closes it |
| Lock, live switch | The same | The same |
| The window closes | Nothing: the drag goes on, and may take another window | Is gone |
| The app or its source goes away | – | Its other windows stay, and nothing holds the pointer |

A drop that nobody takes is `dnd_drop_performed` and then `cancelled`, so the app can tell it from one that
was given up. For a drag without a window it is `cancelled` alone, as with other compositors. Before the
pointer leaves a surface, the surface hears once where it went, outside its edge: Chrome takes a tab that
waits at the edge of its page for one that is to be shown beside the page, and `leave` alone does not stop
that.

The touchpad has an owner of its own (`gesture::Claim`): the client, a `bindgesture`, the stage or the
scrolling strip.

## The overview and swipes

[OVERVIEW.md](../OVERVIEW.md) describes the overview for its users. Underneath, the overview, the
workspace switcher and a swipe between workspaces are one mechanism.

```mermaid
flowchart LR
    wm[Window manager's desktop] --> stage[Stage]
    input[Fingers, keys, pointer] --> stage
    stage -- "a copy with other views" --> look[Look]
```

### The stage

The stage (`poise-shell-i3/src/stage.rs`) starts from the window manager's desktop and changes the `view`
of spaces and windows before the look draws. No client is told anything, and IPC reports the layout as it
is.

- **The rest of the shell does not know what is shown.** It asks the stage `on_desktop()`. When the answer
  is no, it hands over keys, presses, swipes and whatever the pointer carries. Only the stage, the
  overview, the looks and the answers over IPC mention the overview, and a test checks that.
- **`aim` gives a user's command its meaning.** Focus and move act on the marked window while the overview
  is open. This is decided in one place for a key, a held key, a tap, a gesture and a switch. A command
  over IPC is not aimed, so scripts behave the same at any time.
- **A view is a camera** (`Camera` in `poise-desktop/src/camera.rs`). `to_screen` and `to_canvas` convert
  between a workspace and the screen, and nothing else does.
- **Programs hear that the overview opened or closed from one place,** whatever caused it.

- **One arrangement at a time.** An overview, a switcher or a swipe that begins ends the others, also
  one that still settles (`Stage::begin`). A swipe or a switcher that settles ends too when something
  else switches the workspace meanwhile.

### A workspace out of sight has no place

A workspace has a place on the screen only while something of it is seen: more than 2 % opaque, with a
window on its screen. When another arrangement shows the workspaces, or a hidden workspace shows:

- **What is seen goes on** from where it is drawn, and as fast.
- **What is not seen starts anew,** where the arrangement has it come in (`Space::enter_from`). In the
  overview that is its place in the grid seen from near, in the switcher one place along the row, and in
  a swipe beside the screen. In a plain switch it is a little below its place. Its windows are in their
  places at once.

`Desktop::arrangement` numbers the arrangements. The look applies the rule in one place, `enter` in
`poise-look-edge/src/reconciler/sight.rs`. The look `retro` remembers nothing, so there it always holds.

| A workspace | Its place on the screen |
| --- | --- |
| Beside the screen, or not faded in yet, in an arrangement that is still up | Kept. The row, the grid and a swipe are each larger than the screen and move as a whole |
| Of an overview that closes and is opened again | Kept: it is the same grid |
| Half faded or half on the screen when something interrupts | Kept: it is seen |
| Seen when its arrangement is given up, and hidden by the window manager | It fades out where it is |
| Seen when fingers take it | It goes along with them, and the rest of its way runs out meanwhile (`Transition::Take`) |
| Moved by its layout while fingers hold it: a strip that scrolls, a grid with another place | It glides, and goes along with the fingers all the time |
| On another screen, or a screen of another size, than when it was seen last | None: the start is computed from the screen it is on now |
| Hidden, with a [pin](../PINS.md) or a capture of it | None. These draw the windows themselves and do not ask where the workspace is |

What is inside a workspace is its content and is kept while it is hidden: how far a strip is scrolled,
the places of floating windows, the zoom of a stack and what is fullscreen. The window manager has all
of that, also through a live switch, which starts without any place on the screen.

`poise-shell-i3/src/laws/sight.rs` checks this frame by frame, also on random input.

### The overview

The overview is one camera on a grid of all workspaces of an output
(`poise-shell-i3/src/overview/grid.rs`): one view for each workspace, and one for the names below them.
Opening it looks like stepping back, because the grid starts so near that one workspace fills the screen.
`arrange` computes the views, the names and the places for the pointer from how far the overview is open,
the window manager's state and the outputs, and changes nothing. The pointer and the keys use its last
result, which is what is on the screen.

A strip that scrolls is whole there, in a wider picture. Left out are windows behind another tab, windows
under a fullscreen one, and an output that shows something fullscreen without having the focus. A press, a scroll and a hover go to the shell unless they are on a panel. Open menus close when the
overview opens and when a swipe between workspaces begins.

Windows in the scratchpad are in no workspace, and the window manager's desktop has them in no space, so
nothing draws them. `arrange` gives each container of them a space of its own, with its place in the row
(`poise-shell-i3/src/overview/shelf.rs`) as the view. To the look it is a small workspace, so the window is live,
flies to and from the pictures, and is covered in a share, without a rule for any of it. The state of the
window manager does not change until the user brings the window back.

While something is typed, `poise-shell-i3/src/overview/names.rs` places a name on each match, from the
windows alone, so that typing moves none. A scene node can say what it tells about (`About` in
`poise-scene`): a window, or what is typed. A share leaves such nodes out. What no node can hide is how
bright a window is and where a name had to make room, so `arrange` never fades a private window, and its
name makes no other wait.

The names and the search field are drawn by Poise's look. They have to move with the fingers, and a panel
is another program that runs a frame or more behind. The cost is that typing there takes plain characters,
without an input method.

### Carrying a window

A floating window on the desktop really moves. A tile, and any window in the overview, is carried as a
small live copy (`poise-shell-i3/src/carry.rs`). The stage says which workspace and which point is under the
pointer, and the window manager says what [a drop there](LAYOUT_ENGINE.md#dragging-a-tile) does. The
overview therefore has no drop rules of its own, only three more places to drop: a new workspace, the row
of what is put away, and any point for a floating window.

### Fingers

A touchpad gesture reaches the shell when it begins. The shell takes it, leaves it to the client, or
waits: the engine then keeps the steps and replays them if the shell lets the gesture go. The direction is
known after 12 pixels, and none of the distance is lost. A binding that follows the fingers
(`poise_follow`) comes first, then a `bindgesture` command that runs at the end, then the client.

The overview, the swipe and the strip share one type for a value that fingers hold
(`poise-shell-i3/src/fingers.rs`), with a rubber band at the ends. On release the speed decides where the
overview and a workspace swipe land: the position plus 0.2 s of the speed.

### The switcher

The switcher (`poise-shell-i3/src/switcher.rs`) stays up while its modifiers are held, but it waits for no
release event. It remembers which modifiers were down on which keyboard when it opened. After every event
the shell compares that with `World::modifiers`, and goes to the picked workspace once one of them
is up. The engine also reports when a virtual keyboard changes its modifiers without a key
(`Event::ModifiersChanged`). A lost release can therefore not leave the switcher up. A lock, a live switch,
held-back input, or another workspace shown by something else ends it without a switch. The switcher and the
overview exclude each other: while one is up, the other does not open.

### The window switcher

The window switcher (`poise-shell-i3/src/window_switcher.rs`) shares the held modifiers, the check for a release
and the capture of keys with the switcher, and the stage keeps the two and the overview apart. A tap draws nothing.

- **The order is its own** (`poise-wm/src/recent.rs`), not `focus_seq`. That one decides which tab shows and what
  gets the focus next, so it changes at once, also for a window that opens without the focus or the neighbour of
  one that closed. In this one a window counts once somebody worked in it.
- **No timer runs for the order.** After every event the shell says what has the focus (`WmState::see_focus`), and how long a
  window had it is worked out when it loses it.
- **The plan gives the keyboard to nobody** while the modifier is held. The app would hear Alt go down and up
  with nothing in between, and many open their menu bar then.

Its row of pictures (`poise-shell-i3/src/window_row.rs`) shows when a timer of 170 ms runs out, or with the second
step. From then on the stage says that the desktop is not shown: the pins go, and the pointer is the row's.

- **It is made as pins are:** the shell draws the plates and names the windows (`ShellView`), and the engine draws
  them, sends their frame callbacks and covers them in a share. A plate is about its window (`About::Window`), so a
  share leaves out that of a private one.
- **Only what is in sight has nodes.** A window out of sight, on its way there or not, is no view, so its app sleeps.
- **A step moves two groups for each picture** and draws two plates anew. With reduced motion the groups jump, and
  only the fade is left.
- **It is made ready before it shows,** 110 ms after the key: it is there with an opacity so low that the renderer
  draws nothing of it and makes only the [small copies](#small-copies). New memory for them can take the kernel longer
  than a frame has, and the apps of the row wake up and draw. All that happens while nothing on the screen moves, and
  most taps end sooner. With `stay`, or a second step before that, the row shows at once and the copies come one after
  the other.

### Budgets

- **Apps are told nothing.** A drop tells the windows whose size it changes, as any move does.
- **A step of the fingers writes one view per workspace,** not one per window, and runs no layout.
- **A carried window is one group of nodes that moves,** so the render graph can be patched and not made
  anew (`poise-render/src/kept.rs`).
- **At rest nothing is drawn** and no timer is set. A frame comes only when an app that shows draws.

### Small copies

Drawn far below its size straight from the full picture, a window flickers and its text falls apart,
because most of its pixels are never read. A window drawn below half its size therefore gets a small copy
(`poise-render/src/copies.rs`), renewed in the same frame as the window's own picture.

Opening the overview or the row of windows needs a new copy of every window at once: a first one, or one that
replaces the old picture's. So that no frame is late, they come one after the other:

- **A frame copies at most 6 million pixels** for windows that come into sight, nearest first. That is one window
  that fills a screen of 2880x1800. Until its turn a window is drawn from its full picture, which is as new.
- **The frame before makes the textures** for a large window's copy, after it has given its own work to the GPU.
- **A frame with many uploads makes no large copy.** Apps that draw in shared memory often all draw as they come into
  sight. The next frame makes one whatever is uploaded, so an app that always draws holds nothing up.
- **A window that was in sight never waits.** Its copy is made with its picture, at the app's own pace.

The renderer keeps 64 MB of copies, and more while they are in use.

The next copy of a window goes into the textures of the last one. To make a texture the kernel looks for memory in
one piece, and on a computer whose memory is in pieces that took 80 to 160 ms, ten frames of an animation.
