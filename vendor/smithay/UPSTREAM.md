# Where this comes from

The part of [Smithay](https://github.com/Smithay/smithay) that Poise uses. It is not the released crate:
the package is called `poise-smithay`, and the library `smithay`, so Poise's code names it as before.
It is a step on the way to code of Poise's own ([#265](https://github.com/meros/poise/issues/265)), and
gets smaller with each step.

Smithay is under the MIT licence, © 2017 Victor Berger and Victoria Brekenfeld. `LICENSE.txt` is theirs
and stays. The package of Poise brings it along (`dist/licences.py`).

## The version

Smithay 0.7.1, upstream commit `0d24b4a3989d3ffc7c558e702732f0534cd86f25`, with fourteen fixes from
upstream's main branch:

| Upstream | What it does |
| --- | --- |
| `4ecc206f` | Leaving a surface whose lock or confinement is already inactive sends no second `unlocked` or `unconfined` (by hand) |
| `0d49747f` | Explicit sync leaves no kernel object behind for each frame that is shown directly |
| `52a47d10` | Nor for each timeline that an app destroys |
| `e68923f2` | The mode is made again after sleep |
| `ca932e04` | All of an app's text inputs hear about the focus, not only the first |
| `ff5fa7df` | An unknown text-input value from an app does not end the session |
| `496c98b1` | Nor does a size below zero in a region |
| `cd5f1da7` | A window geometry with an invalid size is a protocol error |
| `d09642cc` | A size of zero or below from an app is checked before it is used |
| `54cf9c10` | A text cursor without a width is kept |
| `574018b7` | A sandbox socket that does not listen is refused |
| `f0bc1a0b` | A shared memory pool resized to nothing ends only its app |
| `66ded2f1` | So does a subsurface that is placed beside itself |
| `bc21b828` | A smallest or largest window size below zero is a protocol error (by hand) |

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

- Edit as little as you can. Every line that is as upstream has it makes the next fix easy to take.
  `rustfmt.toml` keeps `cargo fmt` away.
- It is no member of the workspace, so clippy leaves it alone and its tests do not run with ours. They
  run in a copy of this folder outside the repository, with the features that the root `Cargo.toml`
  asks for.
- `build.rs` compiles two small C files to learn what the GBM library can do. When that fails for any
  reason, also a warning from the C compiler, the feature is off and nothing says so.
  `dev/check-gbm-features.sh` looks at what a build found.
