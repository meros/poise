# Engine and shell

Poise is an engine for window systems, and the i3-like window manager is one shell on top of it.
This page holds the two contracts between the parts, and the rules that every change keeps. The
crates are in [ARCHITECTURE.md](ARCHITECTURE.md).

- [Words](#words)
- [Contract 1: engine and shell](#contract-1-engine-and-shell)
- [Contract 2: window manager and look](#contract-2-window-manager-and-look)
- [Crates](#crates)
- [The loop](#the-loop)
- [The settle rule](#the-settle-rule)
- [Never stretch](#never-stretch)
- [Windows in a panel](#windows-in-a-panel)
- [Motion and velocity](#motion-and-velocity)
- [Who decides what](#who-decides-what)
- [The overview and swipes](#the-overview-and-swipes)

## Words

- **Engine:** what is mechanically true. Clients, buffers, screens, devices, hit-testing, drawing,
  the lock.
- **Window manager (WM):** which windows exist where, how they are grouped, which one should have
  the focus. It computes rectangles and draws nothing.
- **Look:** how that is drawn. Frames, titles, shadows, glass, motion. It decides nothing.
- **Shell:** joins one WM and its looks, and owns key bindings, the config, overlays, sway IPC and
  the AI tools.
- **World:** the engine's read-only description of windows, outputs, devices and the seat.
- **Plan:** what the shell wants clients and the keyboard to be told.
- **Scene:** what the shell wants drawn.
- **Desktop:** what the WM tells the look.

```text
            events, &World                      &Desktop
  engine ───────────────────▶ shell: WM ─────────────────────▶ look
     ▲                              │                            │
     ├───────── plan, effects ──────┘                            │
     └───────── scene ───────────────────────────────────────────┘
```

All of it is one program. There are no plugins, and the interfaces between the crates may change at
any time.

## Contract 1: engine and shell

`crates/poise-shell`. It knows no workspace, group, tab or title bar. The main part of `trait Shell`
(`src/shell.rs`):

```rust
fn start(&mut self, eng: &mut dyn Engine, fx: &mut Effects);
fn event(&mut self, eng: &mut dyn Engine, ev: &Event, fx: &mut Effects) -> Handled;
fn plan(&mut self, world: &World, now_ms: u64) -> &Plan;              // kept while nothing changed
fn draw(&mut self, frame: &Frame<'_>, scene: &mut SceneGraph) -> bool; // false: nothing to draw
fn snapshot(&self) -> Vec<u8>;                                        // for a live switch
fn restore(&mut self, eng: &mut dyn Engine, bytes: &[u8], fx: &mut Effects);
```

- **`World`** (`src/world.rs`): for each window its title, app id, X11 class, process, parent, size
  limits, where its app was started, whether it is urgent and has content. Outputs, devices, the seat, and whether the session
  is locked. Only the engine changes it.
- **`Event`** (`src/event.rs`): a window opened, changed, closed or came back after a switch; a
  client's request; outputs and devices; keys, pointer, gestures, switches; timers and frames; the
  lock.
- **`Plan`** (`src/lib.rs`): for every open window its size, output, states and who draws its frame;
  the keyboard focus; which panels a fullscreen window hides; whether the pointer drags a window.
- **`Effect`** (`src/shell.rs`): redraw, close, spawn, quit, set a timer, capture or move the
  pointer, change an output, new engine settings.
- **`Engine`** (`src/shell.rs`): what the shell may ask: the world, the scene as last drawn, the
  time. The rest is optional, for a shell with IPC or automation: capture, injected input, its own
  sockets.

The engine gives out `WindowId` and `OutputId`. Several windows may be `activated`, but the keyboard
goes to one place.

**Scene.** The shell draws into `poise-scene`. A node for a window draws its whole surface tree, and
the engine adds subsurfaces and popups. A window may be drawn several times; one of the nodes is its
anchor, where popups attach. Blur, shadow and glass belong to the engine, and the look chooses them.
Panels are the engine's own nodes; the shell can give them a material by namespace.

**A second shell.** `crates/poise-shell-float` is a small floating shell on this contract alone, in
one crate. It proves that the engine needs no i3. `poise --shell float` runs it.

## Contract 2: window manager and look

`crates/poise-desktop`. The engine never sees it. It describes desktops with framed windows in
spaces that can move. A shell that does not fit skips it.

- **`Desktop`** (`src/lib.rs`): the spaces (one for a workspace, and one more for what stands still
  on a workspace that scrolls as a strip), the items from bottom to top (a window, or a tabbed or
  stacked group), the focus, and previews of where something will land. It holds every open window,
  hidden ones too. It is state, never "what just happened": the look compares it with what it drew
  last.
- **`Placement`**: a window's outer and content rect, whether it shows, how a change should feel
  (`Motion`), its part of the plan, and its frame. `view` moves or scales the drawn window without
  telling the client.
- **`Frame`** and **`StyleOverrides`** (`src/frame.rs`): the kind of frame, the title, which buttons
  work, and what rules, users and the shell set for one window: width, blur, shadow, badge.
- **`LookMetrics`** (`src/look.rs`): what layout must know about a look: how wide borders are and
  how high titles, for each output.
- **`Part`** (`src/hit.rs`): a button, an edge or a title that can be pressed. `Look::part_at` says which
  one is at a point, also for tabs. The shell asks nobody else.
- **`trait Look`** (`src/look.rs`): `output_metrics`, `draw`, and `clear` for when another look
  takes over.

Rules:

- The content rect is computed in one place, `LookMetrics::content_rect`. Plan, look and IPC read
  it.
- `Desktop::items` is the only stacking order. The order of the spaces means nothing.
- `Desktop::plan` makes the engine's plan. It is the only function that does.
- The look shows a window as active from `states.activated`, not from the focus: opening a menu must
  not change the title.
- Neither the WM nor the look knows the word "agent". `poise-presence` turns an agent's state into
  `StyleOverrides`.

The looks are `edge`, the default, and `retro`. `poise_look` changes between them while Poise runs.

## Crates

Two rules about dependencies. `dev/check-crate-deps.py` checks them in `just check` and
`nix flake check`:

1. The engine's crates (`poise-math`, `poise-types`, `poise-scene`, `poise-shell`, `poise-input`,
   `poise-render`, `poise-backend`, `poise-host`) depend on no other crate of the workspace than
   each other.
2. A window manager and a look never reach each other, also not through a third crate.

## The loop

- **Events are handled where they happen.** A protocol handler changes `World` and calls
  `Shell::event` right there. Effects wait in a queue.
- **Settle:** carry out the effects, take the plan, send focus and configures. It happens before
  each key or button, after each message on a socket, and at the end of a turn. Nothing is drawn.
- **Draw** only when the shell asked for it. Buffers, running motion and the pointer are drawn
  without the shell. A question over IPC, or a pointer that only moves, draws nothing.
- **The shell sees input first.** `Handled::Yes` keeps it from the client, and the engine sees to it
  that the release follows the press. While a menu holds the pointer, a press belongs to the menu.
- **Hits** use the scene as last drawn, because that is what the user saw. Keyboard focus uses the
  plan.
- **When nothing moves, the loop sleeps.** An idle Poise does not wake up at all. The benchmark
  checks it.

**Drags.** While the shell holds the pointer, it gets the newest position once a frame, right before
the frame is drawn. So the window and the pointer come from one reading and go out together. A step
of a drag writes the nodes of one window. On a real screen that frame starts as late as the frames
before it allow (`drm/late_draw.rs`), but not with a variable refresh rate.

## The settle rule

A layout change that touches several windows appears all at once, as in sway: Poise asks each window
for its new size, and shows the change when all have drawn it.
`crates/poise-backend/src/transaction.rs`.

- **A single change** (a key, a command, a window that opens or closes) waits at most 50 ms:
  `settle_hold_ms`. `0` never waits.
- **A drag, a resize key and a held key** never wait. They show with the next frame.
- **A slow window** shows its old picture, cut and never stretched, until it has drawn. After 200 ms
  without an answer it is *behind*, and nobody waits for it until it has caught up. So a hung app
  costs one short wait and not one for each action.
- **Changes that share no window** run side by side. A slow window does not hold another workspace
  or screen.
- Popups, panels and the lock screen are never part of it. A held layout never delays the lock.

**An app hears first.** The new size and scale leave Poise before the frame of the change is drawn.
An app that waits for its frame callback in a tab or on a workspace out of sight gets one with its
new size, and one when it comes into sight, so it can draw at once. That is at most one for each
change, and never sooner than one refresh after the last. In sight, the next frame answers it. The
first configure of a window has the scale of the output it opens on.

An answer is an `ack_configure` of the asked size or a later one, and the commit after it. A
configure that says nothing new is not waited for.

**A new window** takes space once it has content, not before: an app that opens a window and never
draws makes no gap. Its first configure already says the size it will get. The windows beside it
keep their place until they can make room, and the new one is drawn below them meanwhile.

While something is held, the look keeps the old layout of that space whole.

## What is on the screen plays at full speed

The owner's rule: everything that is shown plays at its own pace, whatever its size. A window that
is seen gets its frame callbacks and presentation feedback from the screen it is on, for every frame
of it. No window is held back because it is small, because there are many, or because a frame might
be late.

Work is saved elsewhere:

- **What is not on the screen draws nothing:** another workspace, another tab, a place outside the
  screen. A client that captures such a window is the exception.
- **A small copy is made again only when its window has a new picture** (`copies.rs`).
- **At rest nothing is drawn** and no timer runs.

The scenes `overview`, `overview_live`, `overview_video` and `overview_drag` of `just baseline`
count the work of each frame ([PERFORMANCE.md](PERFORMANCE.md)).

## Never stretch

A client's picture is only drawn at the size it was drawn for. This holds for every change of size:
moves, swaps, resizes, windows that open or close, fullscreen, and a new scale.

- The frame moves from the old rect to the new one, and cuts the content.
- The content fades from the old picture to the new one, each at its own size from the top left
  corner. Where a picture does not reach, its last column and row of pixels repeat, see-through
  where they are.
- The fade starts when the new picture arrives, or after 200 ms.
- A window that grows without a fade (a drag, a look that never animates) repeats its last pixels
  too, until its client has drawn the size it was asked for (`Transactions::lags`,
  `SurfaceSource::lags`). One that answers with a smaller size of its own is left at that.
- A cut picture is moved to whole pixels together with its frame, so a moving edge does not stretch
  it by a fraction.
- A see-through window shows the same colour in every frame of the fade, and the blurred wallpaper
  behind it, or the blurred windows while others move beneath it.

Scaling is wanted, and allowed, in eight places: `poise_window_scale`, `poise_window_zoom`,
a master-stack's stack that is zoomed out, the overview, windows that
open and close, `workspace_transform`, a window in a panel, and a workspace that another one takes the
place of or makes room for, by a switch or a move to another screen. The look `retro` jumps and never animates.

The code is in the look's cross-fade and the renderer's cross-fade shaders. `never_stretch` and
`resize_no_stretch` check every frame, `resize_lag` what shows until the client has drawn.

## Windows in a panel

A panel can show a window live without a picture of it. It names the window, and Poise draws the
window itself at that place in the panel (`poise_window_view_v1`, in
[`poise-window-view-v1.xml`](../crates/poise-backend/protocols/poise-window-view-v1.xml)). Nothing is
copied for the panel, and the panel does not draw again when the window does.

- **What the panel says:** the window's `ext-foreign-toplevel-list` identifier, a rectangle in its
  own surface, which part of the window, and how round. All of it counts from the panel's next
  commit, with what the panel draws around the window.
- **What Poise does:** the window lies over the panel's own picture and under its subsurfaces. It
  keeps its shape and fills the rectangle, so what does not fit is cut. It moves, fades and closes
  with the panel, and plays at full speed, also from a workspace that does not show.
- **A new size** fades from the old picture to the new one and never stretches, in the time the look
  gives a resize (`EngineConfig::crossfade_ms`).
- **Who may use it:** programs that may capture windows, so none from a sandbox. The panel never gets
  the picture and is not told whether the window exists.
- **In a share** a private window is covered there too. While the screen is locked, nothing of it is
  drawn.

It is the clone of the overview (`CloneNode`), placed by a client. `window_views` in
`poise-harness` checks it, and `pin_video` counts its cost.

**The shell uses the same for its own cards.** `Shell::window_views` lists views, each with a node of
the shell that they go into, and the engine draws, paces and covers them as those of a panel.
[Pins](PINS.md) are made of them.

## Motion and velocity

The WM says why something moved, and the look picks the movement:

| `Motion` | Means | Drawn as |
| --- | --- | --- |
| `Follow` | A finger or the pointer holds it | It jumps, and the scene measures its speed |
| `Settle` | It finds its place | A spring, which starts with the speed of the last 100 ms |
| `SettleFast` | The same, after a resize key | A spring that is there in about a frame |
| `Jump` | It has nowhere to come from | No motion |

Held still for 50 ms before the release, a spring starts from rest. The speed counts by when the
samples came, not by when frames were drawn. A spring that gets a new goal keeps its speed, but a
softer one never so much that it goes past the goal: only a finger throws. The WM and the look never
handle a speed themselves: the scene does.

What moves is a goal and the rest of the way to it, and that rest is a formula of time (`Motion` in
`poise-math`). So the same goals at the same times are drawn at the same places at 60, 120 and 240 Hz
and with uneven frames. No value depends on how many frames there were.

- **One clock** (`SceneGraph::begin`), made from the refreshes, for the springs, fades, windows that
  open and cross-fades alike. It moves at most 50 ms a frame, and stands while nothing moves. Double
  clicks, the wait for a client and the speed of a finger use real time.
- **When a goal is set** between two refreshes on a real screen, its motion starts at that moment.
- **A window's geometry is one motion** (`SceneGraph::move_frame`): the place as drawn, the scale of
  its content, the border and the corners. The size it is laid out at is the size as drawn divided by
  the scale, so a zoom in its place never moves its frame or stretches anything.
- **On the way out of a workspace** a window lies above all of them and heads for its place as seen
  through the workspace now, so it arrives also while that moves.

`poise-look-edge/tests/follow.rs` checks this on random desktops: nothing jumps, every edge goes
straight to its goal from rest, and frames do not matter.

## Who decides what

- **Focus:** the shell says what should have it. The lock, a panel that asks for the keyboard, and
  an open menu come first.
- **Panels:** the engine places them, because the protocol says how. The shell sees the area that is
  left.
- **Order on the screen:** windows are above the layer `bottom` and below `top`; a fullscreen window
  hides both. The pointer and the lock screen are above everything, and only the engine draws them.
- **Lock:** no key reaches the shell. The shell has said before which bindings work while locked,
  and gets "binding 12 was used". Screenshots by command, pictures of windows and injected input are
  refused in one place (`Engine::refuse_while_locked`), whoever asks. The Wayland protocols for
  capture get a black picture. The lock is confirmed when every lit screen has shown a frame drawn
  after it.
- **Config:** the shell reads it. The engine gets its settings in one effect, `Configure`.
- **Undo** is the WM's. The result depends on the saved layout, and on the screens, windows and settings
  there are now. A screen that came or went since is handled as if that happened after the undo. A live
  switch puts its layout on the screens with the same function (`settle_on_outputs`).
- **Direct scanout** is the engine's choice. A look helps by drawing nothing over a fullscreen
  window.
- **Live switch:** the engine keeps the window ids and the shell's snapshot. `restore` comes before
  the first event. See [LIVE_SWITCH.md](LIVE_SWITCH.md).

## The overview and swipes

How the workspaces are shown is one part of the shell, the stage
(`crates/poise-shell-i3/src/stage.rs`). It starts from the window manager's desktop and changes
`view` on spaces and windows before the look draws, for a swipe, for the workspace switcher
(`switcher.rs`) or for the overview (`overview.rs`). No client is told anything, and IPC reports the
layout as it is.

- **The rest of the shell does not know what is shown.** It asks the stage `on_desktop()`. When the
  answer is no it hands over the keys, the presses, the swipes and what the pointer carries. Only the
  stage, the overview, the looks and the answers over IPC name the overview; a test checks that.
- **What a command of the user means** the stage says too (`aim`), in one place for a key, a key held
  down, a tap, a gesture and a switch. A command over IPC says itself what it means.
- **A view is a camera** (`Camera` in `poise-desktop`): `to_screen` and `to_canvas` turn the places of
  a workspace into those of the screen and back.
- **The overview is computed:** `arrange` makes the views, the names and the places for the pointer of
  how far it is open, the window manager and the outputs, and changes nothing. The pointer and the
  keys use what it made last, which is what is on the screen.
- **When it opens or closes, programs are told in one place,** so they hear the same whatever did it.

- A touchpad gesture reaches the shell at its begin. The shell takes it, gives it to the client, or
  waits: then the engine keeps the steps, and replays them to the client if the shell lets the
  gesture go.
- What the config has for the fingers and the direction decides: something that follows
  (`poise_follow`), or a `bindgesture` command, which runs at the end. Then the client. The shell
  knows the direction after 12 pixels, and nothing of the way is lost.
- What follows without a line in the config is in [SETTINGS.md](SETTINGS.md#touchpad-gestures).
- On release the speed decides where it lands: position plus 0.2 s of the speed.
- The overview is one camera on a grid of all workspaces of an output (`overview/grid.rs`): one view for each
  workspace, and one for the names below them. A strip that scrolls is whole there, in a wider
  picture. The first view of a workspace out of sight is where
  the camera would see it from the workspace in front.
- While the overview is up, a press, a scroll and a hover go to the shell, but for those on a panel.
  Open menus close when it opens, and when a swipe between workspaces begins.
- A `workspace_transform` that comes while the overview is up shows when it has closed.
- **The switcher waits for no release.** It remembers which modifiers were down on which keyboard
  when it opened. After every event the shell compares that with what is down now
  (`World::modifiers`), and goes to the picked workspace when they are no longer all held. The
  engine tells the shell also when a virtual keyboard changes its modifiers without a key
  (`Event::ModifiersChanged`). So no lost release can leave it up. A lock, a live switch, held-back
  input, or another workspace or screen shown by something else ends it without a switch.

Not shown in the overview: windows behind another tab, windows under a fullscreen one, the
scratchpad, and the workspaces of an output with something fullscreen and without the focus. More in
[STEP_BACK.md](STEP_BACK.md).

### Who has the pointer

The buttons of the pointer have one owner (`hold.rs`): nobody, a press, a window that is carried, an
edge between tiles, or a client. So the pointer never holds two things. One function ends what it
holds, whatever the reason:

| The pointer has | A swipe begins | The overview opens | It closes | Lock |
| --- | --- | --- | --- | --- |
| A window that it carries | Goes on. Let go, it lands on the workspace that is drawn below it, and the swipe ends there | Goes on in the pictures | Goes on on the desktop | Given back |
| An edge between tiles | The resize stays, as one step to undo | The same | – | Put back |
| A press | Goes on | Ends | Goes on | Ends |
| Nothing, or a client has it | – | – | – | – |

- Escape gives back what is held. So does the switcher when it opens, and a window that closes, or
  stops floating, in the hand.
- The resize of a floating window, and a floating group, stay where they are when a swipe begins or
  the overview opens: neither can be carried in a picture.
- After an early end the button is still down. It is a press on nothing until it comes up, so no
  client gets half of a click.
- A press goes to the first that wants it (`press` in `pointer_events.rs`): the notice about the
  config, the stage, the system menu, `floating_modifier`, an edge, a part that the look drew, the
  client. A press with modifiers and a turn of the wheel with them are decided at one point each.

The touchpad has an owner of its own (`gesture::Claim`): the client, a `bindgesture`, the stage or the
strip.
