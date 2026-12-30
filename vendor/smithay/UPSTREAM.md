# Where this comes from

The part of [Smithay](https://github.com/Smithay/smithay) that Poise uses. It is not the released crate:
the package is called `poise-smithay`, and the library `smithay`, so Poise's code names it as before.
It is a step on the way to code of Poise's own ([#265](https://github.com/meros/poise/issues/265)), and
gets smaller with each step.

Smithay is under the MIT licence, © 2017 Victor Berger and Victoria Brekenfeld. `LICENSE.txt` is theirs
and stays. The package of Poise brings it along (`dist/licences.py`).

## The version

Smithay 0.7.1, upstream commit `0d24b4a3989d3ffc7c558e702732f0534cd86f25`, with these fixes from
upstream's main branch:

| Upstream | Decision | What it does |
| --- | --- | --- |
| `4ecc206f` | taken | Leaving a surface whose lock or confinement is already inactive sends no second `unlocked` or `unconfined` (by hand) |
| `0d49747f` | taken | Explicit sync leaves no kernel object behind for each frame that is shown directly |
| `52a47d10` | taken | Nor for each timeline that an app destroys |
| `e68923f2` | taken | The mode is made again after sleep |
| `ca932e04` | taken | All of an app's text inputs hear about the focus, not only the first |
| `ff5fa7df` | taken | An unknown text-input value from an app does not end the session |
| `496c98b1` | taken | Nor does a size below zero in a region |
| `cd5f1da7` | taken | A window geometry with an invalid size is a protocol error |
| `d09642cc` | taken | A size of zero or below from an app is checked before it is used |
| `54cf9c10` | taken | A text cursor without a width is kept |
| `574018b7` | taken | A sandbox socket that does not listen is refused |
| `f0bc1a0b` | taken | A shared memory pool resized to nothing ends only its app |
| `66ded2f1` | taken | So does a subsurface that is placed beside itself |
| `bc21b828` | taken | A smallest or largest window size below zero is a protocol error (by hand) |

These changes are Poise's own; upstream had none of them on 30 December 2026:

- A size below zero that wlroots takes is ignored and logged once, instead of ending the app
  (`log_ignored_once!` in `src/wayland/mod.rs`, and where it is used).
- An app may ask for the `xdg_output` of a screen that was just unplugged (`src/wayland/output`).
- A picture format that has no name, and a dmabuf without a width or height, end only their app
  (`src/wayland/dmabuf/mod.rs`).
- The keymap of a virtual keyboard is read and not mapped, so one that is shorter than the app says ends
  nothing (`read_keymap` in `src/wayland/virtual_keyboard`).

The exact source of the first copy is commit `74e380f6f6b766ab5fa2f80f09339160dfb3768c` of
<https://github.com/meros/smithay>.

## What upstream does now

Every commit on upstream's main branch that touches a file which is still here gets an answer in a table of
this page: `taken`, `not needed` or `replaced`, with a few words. `dev/upstream-fixes.py` lists those without
one, and a workflow writes them into [#314](https://github.com/meros/poise/issues/314) each week.

### Devices, pens and focus

| Upstream | Decision | Why |
| --- | --- | --- |
| `76118ad7` | taken | Keyboards, touchpads and the lid are known at the start and after sleep, and not from the first key on. libinput 1.33 does this by itself, older ones do not |
| `e2358a6d`, `9428a670` | taken | Pressure 0 before the tip is up, for Wine and MyPaint. `poise-host` does the same when Poise is replaced |
| `b5b5573c` | taken | An app that asks for a pointer while it is over it hears so at once (without upstream's `unwrap`). Poise's own way is gone |
| `1e49953d` | replaced | Poise decides which app has the pen (`state/pen.rs`), and an app that asks late has it from the next movement on |
| `82a92e98` | replaced | `wl_touch` is Poise's own (`state/touch.rs`) |
| `65aa86fa` | not needed | A repair of upstream's new pens. Ours leave a surface in a frame of their own |
| `956f81ba` | not needed | Poise takes the keyboard away before the surface is gone, tested for windows and panels (`gone_objects.rs`) |
| `ffdc3749` | not needed | It only takes away an error in upstream's log. GTK 4's popovers were never thrown out (`gone_objects.rs`) |
| `9d028acd`, `5c9782de`, `4c65b222`, `52f9b358`, `aa707b14`, `7ddcd173`, `cbbd1055`, `0fb2a21d`, `30775e17` | not needed | Pens written anew upstream, and repairs of that |

### Screens, buffers and the lock screen

| Upstream | Decision | Why |
| --- | --- | --- |
| `2d50cfcf` | taken | An app with the oldest `wl_output` was ended by a `done` that it does not know (`old_versions.rs`) |
| `4e83feb9` | taken | One object less per screen and app |
| `4f34d456`, `d5e3b4e2` | taken | The planes of a picture in the order that the app gave, and none missing (`edge_values.rs`) |
| `ed563d93`, `b794921f`, `7051f407` | taken | A lock screen may let go of its surface and make another, as after a screen came back (`gone_objects.rs`) |
| `8d33fec9` | taken | Only the client that holds the lock unlocks. Poise tested that itself, which is gone (`gone_objects.rs`) |
| `03168042` | taken | A client that cannot be accepted ended the whole loop. Only read |
| `15e3fcde` | taken | A variable refresh rate is tested with the new value, not the old one. Only read: it takes such a screen |
| `30eb0c86`, `aaa75593` | taken | No warning about a card that has no master |
| `70f04625`, `fea33c8f`, `2367cc34`, `68a37735`, `74010009` | not needed | Poise keeps whether it is locked itself (`state/lock.rs`), and stays locked when the lock screen dies |
| `39ee351a` | not needed | Nothing used the hooks of shared memory, and they are gone |
| `652cc917` | not needed | The listening socket is Poise's own, and that file is gone |
| `7286dbd1` | not needed | Poise tells every surface the same formats |
| `0decc2ba` | not needed | Poise reads past a value that it does not know, and throws no app out for it |
| `61f5a0dd`, `d0c12bc2` | not needed | More errors for apps, and a version without a use here |
| `91c1d363` | not needed | Poise only notes the grab of a popup, so it may come early |
| `118e34ff` | not needed | Poise tests this itself (`drm/vrr.rs`) |
| `298ebc9a` | not needed | Poise gives no damage on a turned screen |
| `85f83ab6` | not needed | Poise goes on trying after a refusal, and upstream's way would give the card up |
| `e9f00726`, `6329f5b2` | not needed | A repair of what upstream broke after ours |
| `2923f224`, `049a272a` | not needed | The same: ours takes the rectangles in order |
| `0753341c`, `18f2d67a`, `963c0a60`, `50848a3c`, `774f2ab0` | not needed | Functions for waits on the graphics card that Poise does not call |
| `06c9930f`, `2716ba05` | not needed | Which card shows a picture directly is Poise's choice |
| `13f07dd1`, `6441deb2` | not needed | Taken back upstream |
### Keyboards, input methods and pointer locks

| Upstream | Decision | Why |
| --- | --- | --- |
| `33323a91` | taken | The keymap for old apps lacked its last zero (`keyboards_and_locks.rs`) |
| `904d3bda` | taken | A second input method is refused, and the first goes on. It was the other way round (`keyboards_and_locks.rs`) |
| `8a270232` | taken | An input method hears of another layout before the next key (`keyboards_and_locks.rs`) |
| `bc36993a` | taken | Each virtual keyboard has its own keymap (`keyboards_and_locks.rs`) |
| `1eb03be9` | taken | A lock of the pointer that ended does not take the next one with it (`keyboards_and_locks.rs`) |
| `732d06bb` | not needed | Poise scales no client |
| `df73da71`, `a12d486b`, `e3d461a0` | not needed | Poise looks at the locks itself (`input_protocols/constraints.rs`), and the deadlock came with these |
| `5a7e248c`, `553eaf9d`, `61eb2e00` | not needed | Ours does it right already |
| `51dd62ee`, `c3a96c78` | replaced | Poise has its own answer to a window that moves under a held button (`state/pointer.rs`) |
| `ae1faaeb`, `909d0bee` | not needed | Poise has one seat |
| `b43494b0`, `c82edb4b`, `f5a6d421`, `52a5b180` | not needed | `wl_touch` is Poise's own (`state/touch.rs`) |
| `2e001190`, `89e58f77`, `7454d68a`, `9786228e`, `254f8873`, `6b37edc0` | not needed | Virtual keyboards written anew |
| `6bc53e3c`, `ef8cb061`, `2bfaac35` | not needed | More errors for apps, and a version of `wl_seat` without a use here |
| `ee5f7873`, `8fd72710`, `f2e37dba`, `bca0e022`, `cdf10648`, `945f3309`, `2aa63295`, `f6daddc4`, `2928e4f3`, `6a75634b`, `85de6d6e` | not needed | Functions around keymaps that Poise does not call |
| `d2079108`, `39044641`, `5c2ba413`, `65fa3102`, `06093b66`, `4d80d1c5`, `a8834bd4`, `1d05641d`, `80ddb66d`, `92ba0e92` | not needed | Input written anew |
| `19c16d3e`, `3ce1db16`, `91aa20ad`, `be920fb5`, `492497f0`, `7878e6ed`, `2bf8be86`, `a92540d5` | not needed | Features. What Poise has of them is its own |
| `d1ae169d` | not needed | For XWayland inside the compositor |
### Copying and dragging

| Upstream | Decision | Why |
| --- | --- | --- |
| `6248ffaf`, `c0445026`, `cdba06d5`, `3b7f857c` | taken | Apps with an old version could not take a drop, and heard events that they do not know. A drop is a copy for them (`drag_and_copy.rs`) |
| `f7607345` | taken | An app that copies the same thing again tells nobody (`drag_and_copy.rs`) |
| `62454ebe`, `d34af7bf`, `c03c373e` | taken | Everyone hears at once when what was copied is gone. Poise looks for it in each turn, which is less than upstream's way (`drag_and_copy.rs`) |
| `712d565b` | taken | The clipboard of a closed app stayed in memory. Only read |
| `b42e9cba`, `593b2d5f`, `cb9acba2` | taken | An app that finishes a drop which was cancelled goes on |
| `289b5ef3`, `68279120`, `fd057ad1` | not needed | Ours still says when the pointer leaves |
| `38397204`, `c226fa6c`, `27af99ef` | replaced | Poise ends a drag itself when the session locks (`state/lock.rs`) |
| `807111e4`, `6ee04e78`, `5891d260`, `0a4586bb`, `fb4fcd18`, `172a0e02`, `719b1231`, `c376ab04`, `eae3eeb0`, `3294e4ef`, `bf4c412a` | not needed | Repairs of dragging written anew |
| `24823201`, `ac394229`, `614ac232`, `bfc58ecf`, `c1e9c7bd`, `58bb048c`, `80900478`, `9f8c7c04` | not needed | Dragging written anew, for XWayland and `libei` |

## What is not here

- The rest of the repository: examples, benchmarks, anvil, smallvil.
- The modules that Poise does not reach: `desktop`, `xwayland`; the X11 and Vulkan backends; the Vulkan
  and dumb allocators; `DrmCompositor`, `DrmOutput`, `GbmBufferedSurface`, dumb framebuffers; the
  renderers glow, pixman and multigpu; render elements and the damage tracker; and the protocols
  alpha-modifier, commit-timing, drm-lease, fifo, foreign-toplevel-list, xdg-foreign, system-bell,
  toplevel-icon, toplevel-tag, layer-shell, KDE's decorations and what serves XWayland. Poise implements
  some of these itself.
- What only those needed: their features and dependencies in `Cargo.toml`, and a few helpers.

Some comments still name what is gone.

## Working on it

- Use less of it, not more. `dev/smithay-uses.txt` lists which modules each of Poise's crates names, and
  `just check` fails when one is added, and when one is no longer named but still listed.
- Edit as little as you can. Every line that is as upstream has it makes the next fix easy to take.
  `rustfmt.toml` keeps `cargo fmt` away.
- It is no member of the workspace, so clippy leaves it alone and its tests do not run with ours. They
  run in a copy of this folder outside the repository, with the features that the root `Cargo.toml`
  asks for.
- `build.rs` compiles two small C files to learn what the GBM library can do. When that fails for any
  reason, also a warning from the C compiler, the feature is off and nothing says so.
  `dev/check-gbm-features.sh` looks at what a build found.
