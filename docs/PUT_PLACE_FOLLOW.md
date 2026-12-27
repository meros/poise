# Put, place, follow: how Poise stays small while it gets more modes

A proposal, 27 December 2026. Researched at f4f751ad; #140, #141 and #142 have landed
since. Nothing of it is built. Reviewed in three rounds; numbers are from
throwaway tests, unless it says "read".

```text
key, drag, script ─▶ PUT ─▶ state ─▶ PLACE ─▶ goals ─▶ FOLLOW(time) ─▶ scene ─▶ pixels
                  one edit        pure function      one motion
```

Rules from the owner: one theme for the whole desktop. Layouts are modules, not plugins. Layouts never animate. What a
window wears changes with its role. The same data and time give the same picture.

## 1. PLACE: where everything is

A pure function of the state, in three steps:

1. **Layout:** a rectangle for each window, in the workspace's own coordinates.
2. **Camera:** one value per workspace plane, `{ scale, offset, scroll }`. A swipe, `workspace_transform` and the overview are
   other cameras over the same workspace. `to_screen` and `to_canvas` are the only conversions.
3. **Hand:** a window that is carried has the hand's place instead.

A click finds its window in the scene as last drawn, as today. A drop goes back through the camera.
`Container.rect` is strip coordinates for a strip tile and screen coordinates for what floats, so others read it through
`placed(id) -> Canvas(rect) | Screen(rect)`.

### A layout

```rust
trait Layout {
    fn place(&self, v: &View) -> Placed;    // rects, scroll, zoom, edges that move, drop sides, where the next opens
    fn order(&self) -> Vec<WindowId>;
    fn put(&mut self, v: &View, what: &[WindowId], to: Spot) -> Put;      // Done | Same | Edge | Refused(why)
    fn remove(&mut self, v: &View, gone: &[WindowId]);
    fn resize(&mut self, v: &View, id: WindowId, edge: ResizeEdge, px: f32) -> Put;
    fn even(&mut self, v: &View, id: WindowId, edge: ResizeEdge) -> Put;      // double click on an edge
    fn settle(&mut self, v: &View);         // focus, area, gaps or pin changed: a strip scrolls, dwindle turns
    fn say(&mut self, v: &View, m: &EngineCommand) -> Result<Outcome, String>;       // its own words
}
enum Spot { New, Beside(WindowId, Side), Instead(WindowId), Entering(Direction), Toward(Direction) }
```

Eight methods, none with a default. `View` has the tiles with how recently each had the focus, the area, the gap, and whether the
pointer pins the viewport. It has no screen, no overview, no animation.

Worked out once, for every flat layout (master-stack, dwindle, strip):

- **`focus <dir>`:** the nearest window across that edge; of several, the one used last. Same answer as today in 98.7 % (dwindle)
  and 99.3 % (strip) of 32,000 questions each; the rest are ties. In master-stack it changes: the window that is there wins,
  not the next in the list. The owner is fine with small changes that are more logical.
- **`focus next|prev`:** through `order()`.
- **`move <dir>`:** `Toward`. After two windows trade places, the other one comes second in the focus order. Without that rule a move
  and its way back failed in 27 % of dwindle cases; with it in none of 24,877.
- **Entering from another screen:** a move by `Entering`; the focus goes to the window nearest that edge on the screen.
- **Drop:** the tile under the point and the sides that `place` allows.
- **Preview:** `put` on a copy, then `place`. 8 µs with 5 windows, 39 µs with 30, and only when the target changes.
- **Edges to drag:** those that `place` returns.

Above all layouts, once: fullscreen (guards `focus`, `put` and words that reorder), gaps, floating, sticky, and groups: windows of a
group that lie together go as one `what`; else the command fails with a message.

**Order.** The tree owns which windows are there and their groups. The active flat layout owns the order that is seen. Every question
goes through one facade, `Arrangement::{Tree, Flat}`: the only place that asks "tree or flat". It checks, in tests and debug
builds, that both have the same windows. Windows that arrive together are one `put`. Back to manual finds the tree as it was. Between
two flat layouts, a new one starts with the order of the last. Sway's tree keeps sway's own rules.

**Where it is.** `poise-wm/src/layout/`, a folder for each, with an import check. No crate of its own yet: dwindle added only about 73
lines outside of its file. A new layout is a folder, a kind, a state field, its words and its docs; the compiler or a test asks
for each, and `ALL_LAYOUTS` puts it in every random test.

## 2. PUT: one way to change

```rust
enum Drop { Tile { ws, at: Spot }, Tree { container, side }, NewWorkspace(output), Float { ws, x, y } }
```

A key gives a direction and a drag gives a point. Both become a `Drop`, and one executor carries it out, as one step to undo.
`MoveShown` goes; `move` says what lies beyond the edge: `Output` or `Workspace(id)`.

One owner for each input device, by type:

| | Values |
|---|---|
| Pointer | `Free`, `Press`, `Carry`, `Seam`, `ClientGrab` |
| Touchpad | today's `gesture::Claim` |
| Menu | open or not |

The goal, for step 6. Today the overview cancels a carried tile and lock keeps a floating drag.

| Pointer has | A swipe starts | The overview opens | It closes | Lock |
|---|---|---|---|---|
| Carry | kept; lands on the workspace drawn below it, and the swipe ends there | goes on in the picture | goes on on the desktop | given back |
| Seam | the resize is kept, one undo step | the same | – | put back |
| Press, client's grab | kept | press ends, grab kept | kept | ends |

One function ends them all, with a `match` without wildcard. A button still down after an early end is `Press` until it is up.
The rest of the shell asks the stage one thing, `on_desktop()`, and hands it keys, presses, drops and swipes. Only the stage, the
looks and IPC say "overview". No `Mode` trait before there is a second mode.
Every command a user gives (key, repeat, tap, gesture, switch) is aimed by the stage. IPC is not, as documented.

## 3. FOLLOW: a motion is a formula of time

```rust
struct Motion { from: f64, speed: f64, since: MotionTime, to: f64, spring: SpringConfig }
```

- **The value at any time comes from the formula** that the springs use already. 60, 120, 240 Hz and uneven frames gave the same places in
  2,000 random runs. 480 values cost 5 µs.
- **A new goal takes the time of its cause:** the input, or the client's commit that let it start. Else 60 and 240 Hz differ.
- **One motion clock** for springs and fades, made from `SpringClock`: input times are mapped onto it, it starts from rest at the time
  of the cause, and it moves at most 50 ms a frame. Timeouts and finger speed use
  real time.
- **The scene advances only what moves,** writes the nodes and marks damage as `tick` does. Near and slow: the goal is written and
  the motion is gone. No motion, no frame.
- **A softer spring caps the speed it inherits** at ω·distance. Without it, a 40 px resize key followed at once by another change went
  up to 75 px past its goal (32 px after 8 ms). A finger's speed is not capped.

| Part of a window | What | Starts |
|---|---|---|
| Geometry | outer rect as drawn, scale, title height, border, corners, and the workspace's scroll | together, when the settle rule lets go |
| Emphasis | colour, dim, shadow | at once |
| Content | old picture to new | when the new one is there |

- **Never stretched, never bowed:** local size = drawn / scale. This is what #142 does by hand.
- **On the way between workspaces** a window is in a layer above. It is drawn at its place through the camera as it is now, plus a
  remainder that runs to zero. So it arrives also while the camera moves.
- **A change of role** (tile to float, one layout to another) is only another set of goals. There is no code for each transition.

## 4. Title bars

Three facts, kept apart: what the app **asked**, what the user's **rule** says (`border normal|pixel|none`), and the window's **role**.

| The app | Poise answers | Tile | Floating | Fullscreen |
|---|---|---|---|---|
| asks for server, or leaves it open; X11 | server | no bar | **Poise's bar** | none |
| asks for client | client | its own bar | its own bar | none |
| never asks (GNOME apps) | – | its own | its own | none |

- The answer depends only on what was asked, never on the place, so nothing changes under a running app.
- Costs: today Poise answers server to all. An app that asks for client then keeps its own bar on a tile too.
- `World` must learn whether an app has a decoration object: "leaves it open" and "never asks" look the same today. X11 windows follow
  what xwayland-satellite asks for them.
- `border normal`, or no rule: the table. `border pixel`, when the user wrote it: a border and no bar. `border none`: neither. Today all
  three words but `none` mean the same, so this needs a new optional field. `default_floating_border` follows it.
- In a group of tabs the tabs replace the bars. Retro keeps its titles on tiles, but not over an app's own bar.
- An app can also draw no bar at all. So each floating window moves, resizes and closes without one: modifier and drag, edges, keys.
- Maximise fills the work area and keeps the bar; again restores the old place. It is a new state: today there is only fullscreen.
- The bar has the title (drag; double click maximises), maximise and close. No minimise: nothing shows minimised windows.
- When a bar appears the content stays where it is and the frame grows upward, inside the work area.

## 5. Floating desktop

- `poise_engine floating` sets `floats` on the workspace. It is not a new layout kind, so an older Poise still reads the session.
- New windows open floating, in the app's size, cascaded. Tiles that are there stay until told.
- A float knows why it floats: `Desktop` or `Asked`. On a tiled workspace a `Desktop` float tiles again; a dialog goes on floating.
- On such a workspace only, `focus <dir>` goes by geometry over floats and tiles, then to the next screen.
- Drag, edges, snapping, raising and drops in the overview exist.

## Zoom of any window

A window can be zoomed in its place, in every layout, tiled, floating or fullscreen. It uses what
the zoomed stack uses today: the frame stays, the app is told a size of place / zoom, and draws at
the scale it is shown at. Zoomed out it shows more, zoomed in it shows less, larger.

- `poise_window_zoom +10|-10|<percent>|reset`, from 25 to 300 percent, also with criteria. The
  suggested keys are `Mod4+Ctrl+plus`, `Mod4+Ctrl+minus` and `Mod4+Ctrl+0` for the reset.
- With the mouse: `floating_modifier` and Ctrl held, the wheel zooms the window under the pointer,
  10 percent for each notch, and stops at 100 on its way past it. A middle click with the same keys
  held resets it. The app gets neither. `poise_zoom_modifier <keys>|none` changes the keys.
- The zoom belongs to the window. It goes with the window between workspaces and layouts, and undo,
  sessions and a live switch keep it. Like a key, the wheel is no undo step of its own.
- It takes the place of the stack's zoom for that window. `reset` gives the window back to its
  layout: 100 percent, or the stack's zoom.
- Border, corners and title bar keep their size on the screen. A floating window keeps its frame.
- In the overview the wheel does not zoom.
- `poise_window_scale` stays as it is: it makes the window itself smaller or larger, and the app
  does not hear of it.

## 6. Laws, for every layout, on random desktops

1. The layout has exactly the workspace's tiles.
2. The preview is the place it gets.
3. A drop does the same from the desktop and the overview, for a point both accept.
4. After a move over an edge the window is at the near edge, and focus back and forth finds it.
5. Flat layouts, focused window: left, then right gives the same order when no edge was met.
6. The middle of a drawn, uncovered, unclipped window hits that window.
7. Cancel brings everything back. Undo brings the layout back, if no window opened and no screen changed since.
8. Places never jump. From rest, in its own layer, every edge goes straight to its goal.
9. No hand holds what is gone. A resize is one step to undo.
10. The same script gives the same scene. The same goals at the same times give the same places at any frame rate, while no
    frame takes over 50 ms.

## 7. Order of work

| # | Step | The owner sees |
|---|---|---|
| 1 | Fix what was found: the bugs below, the speed cap, a resize lost to undo, Retro's menu keys, fullscreen groups, aim of repeat, tap and gestures | fixes |
| 2 | Laws 1, 4, 7, 8 as random tests, known failures listed | |
| 3 | Title bars for floating windows in Edge, the answer to apps, `floats`, maximise, focus among floats. The bar appears at once, no fade yet | **floating desktop** |
| – | **Stop. The owner uses it.** | |
| 4 | The layout contract: facade, then one layout per PR | master-stack's focus |
| 5 | FOLLOW: formula and one clock, then the geometry as one, then the layer above | bars and frames glide |
| 6 | Camera, owner of the pointer, `on_desktop()` | |

Laws 2 and 5 come with step 4, law 10 with 5, laws 3, 6 and 9 with 6. Each step lands alone, with its docs. `just baseline` for 3, 5 and 6. After 4, stop again: 5 and 6 go on only if the laws or daily use
show a need.

Not now: a crate for layouts, a theme per workspace, KDE's title bar protocol, turning all tiles into floats at once, a recorder of
input. For now a script and a clock in the harness reproduce a bug.

## The bugs for step 1

Run in a throwaway copy:

- **A.** `poise_engine scrolling`; open a; `poise_engine manual`; open b, c, d; `poise_engine scrolling`: the strip is a d c b.
- **B.** `poise_engine master-stack`; open a, b; `focus left`; `fullscreen enable`; `move right`: b is fullscreen and has the focus.
- **B2.** Master-stack, a fullscreen group of tabs a and b, focus b, `move right`: another window is fullscreen and none has the focus.
- **C.** Strip with a, b, c on a 1000 px screen; `floating enable` on c: it is at x = 1024.
- **D.** Screen 2 has a strip a, b; `move left` there, go to screen 1, `focus right`: the second column has the focus, not the first.
- **E.** A 40 px resize step, and a normal layout change within some ms: the spring goes up to 75 px too far (computed, not seen).

Read in the code, not run:

- A resize by the edge between tiles, held while the overview opens, is kept but can't be undone.
- Retro's menu compares keys with "Escape" and "Up", but they arrive in lower case.
- A held key, a tap and `bindgesture` do not follow the overview's mark, as keys do.
- A floating window that is dragged while the overview opens goes on in screen coordinates.
- `move container to output` measures from strip coordinates and can choose the wrong screen of several.

## Must stay

Sessions of older builds; undo; sway's rules in the tree; nothing is sent to apps by the overview or during a drag; at rest nothing runs; a drag
step writes one window; a finger step writes one view for each workspace.
