# Comparing Poise with sway, niri and Hyprland

`dev/compare/` measures four compositors from the outside, in the same way for each. The
method is in [SOTA_GAPS.md](SOTA_GAPS.md), section "How to compare fairly". The internal
baselines in [PERFORMANCE.md](PERFORMANCE.md) catch Poise regressions in counts. This tool cannot
replace them, and they cannot compare compositors.

## What it measures

One small Wayland client (`dev/compare/client`, binary `poise-compare`) serves each scene. It
uses only core Wayland, `xdg_shell` and `wp_presentation`, and draws with `wl_shm`, so it runs
the same on all four compositors. While a scene runs, it reads the compositor's counters at the
start and the end, and the battery once a second.

| Scene | What the client does | Runs × length |
|---|---|---|
| `latency` | One window. A uinput keyboard presses Space every 200 to 300 ms (random, so the presses do not lock to the refresh). On each press the window changes colour | 5 × 60 s |
| `latency-video` | The same, next to a 60 fps animation | 5 × 60 s |
| `scroll` | Text-like rows that scroll at the display rate, like a terminal flooded with output | 5 × 60 s |
| `video` | A 60 fps animation in a 16:9 area, like a video player (only that area is damaged) | 5 × 60 s |
| `float-move` | A fixed-size 600×400 window, floating in all four. A uinput pointer drags it with Super + left button in a circle, at 250 Hz | 5 × 60 s |
| `callbacks` | Asks for a frame callback on every frame and commits nothing new (gap 4) | 1 × 300 s |
| `blink` | A static terminal-like window with a cursor that blinks every 530 ms | 1 × 300 s |
| `static` | One window, drawn once | 1 × 300 s |
| `screen-off` | One static window, with the screen turned off through the compositor's own command | 1 × 300 s |

All scenes run in one fixed random order (seed 1, the same for every compositor), after a two
minute warm-up. Every scene first waits until its windows are drawn and then settles for 3 s
before it measures.

Measured for each run (raw JSON in `results/NN-<scene>-<run>.json`):

- **CPU time of the compositor**: the sum of `/proc/<pid>/task/*/schedstat` over all its threads
  (in ns), and `utime + stime` from `/proc/<pid>/stat` for comparison. The report shows ms per
  second, and µs per presented frame.
- **GPU time of the compositor**: from `/proc/<pid>/fdinfo`, summed over its DRM clients and
  engines. i915 and amdgpu report `drm-engine-*` in ns. xe, the driver on this laptop, reports
  `drm-cycles-*` against `drm-total-cycles-*`, which the tool turns into busy time over the scene.
- **Wakeups**: the sum of `voluntary_ctxt_switches` over the compositor's threads.
- **Memory**: the compositor's `VmRSS` at the start and the end, and its footprint
  ([EFFICIENCY.md](EFFICIENCY.md), section 1): `Pss` and `Swap` from `smaps_rollup`, the peak
  `VmHWM`, and the GPU memory of its DRM clients from `fdinfo` (`drm-total-*`, `drm-shared-*`,
  `drm-resident-*`, summed over regions). The report shows PSS, swap, peak RSS, the GPU memory the
  compositor does not share (total minus shared: client buffers it imported and scanout buffers it
  exported are shared), and the footprint, their sum. On an integrated GPU (this laptop's xe) GPU
  memory is RAM, so it counts the same as PSS.
- **Frames**: frames committed, presented and discarded, and missed frames. A frame counts as
  missed when the gap between two presentations covers more than one target interval: the
  refresh period for `scroll`, 1/60 s for `video`.
- **Relative input latency**: from the moment the client writes the key to `/dev/uinput`
  (`CLOCK_MONOTONIC`) to the `wp_presentation` time of the frame with the new colour. The tool
  also records when the key reached the client. The result counts only when the compositor's
  presentation clock is `CLOCK_MONOTONIC`.
- **Power**: `BAT0/power_now`, or `current_now × voltage_now`, once a second. The report shows
  power only for runs where the battery was discharging the whole time.

`meta.json` records what the run was made on: set-up, compositor version, nixpkgs revision,
Poise commit, kernel, CPU, governor, energy preference, power profile, brightness, battery and
charger state, load average, output, the scene order and the durations. It also stores the
compositor's own list of outputs (`outputs.json`) and the config file it ran with.

`summary.md` is the table of one login. `dev/compare/report.sh` builds one table from several
logins. Each cell shows the median, the spread (highest minus lowest, divided by the median) and
the number of runs. Each column is compared with the reference column (`--ref poise` by default
when the Poise folder is first). A change is printed only when the ranges of the runs do not
overlap. Otherwise the change is smaller than the spread, and the cell says `≈ not real`.

## What it cannot measure

- **Real latency.** `wp_presentation` times come from each compositor's own clock reading, so
  the latency here is relative. Real latency needs a photodiode on the screen, as SOTA_GAPS.md
  describes. That tool is not built.
- **Anything on vkms except that the tool works.** vkms has no GPU, no real refresh, no input
  and no battery. Its numbers say nothing about GPU cost, latency or power. sway on vkms uses the
  pixman renderer and Poise uses llvmpipe, so their CPU numbers on vkms are not comparable
  either.
- **Workspace switching** (in the SOTA_GAPS.md table). It needs the same bindings and two
  windows placed the same way on all four. The internal baseline measures it for Poise.
- **niri's screen-off state.** `niri msg outputs` does not show the power state, so the tool
  cannot check that the screen went off. For sway, Poise and Hyprland it checks, and a failed
  check appears in the report's notes.
- **The client's own cost.** The client draws on the CPU with `wl_shm`. It costs the same
  under each compositor and is not counted as compositor time. It does count in the battery
  power.

## The set-ups

`dev/compare/configs/` holds the six configs. The owner's own configs are never read or
written: each run makes its config from these files, under the run's folder.

| Set-up | Compositor | Config |
|---|---|---|
| `poise`, `poise-fx` | Poise from `POISE_BIN`, by default `poise` on PATH (the `nix profile` install) | `poise.conf`, `poise-fx.conf` (sway syntax with the SwayFX effect switches) |
| `sway` | sway 1.12 | `sway.conf` |
| `niri` | niri 26.04 | `niri.kdl` |
| `hyprland`, `hyprland-fx` | Hyprland 0.57.1, through `start-hyprland` | `hyprland.lua`, `hyprland-fx.lua` (Hyprland 0.57 reads Lua) |

sway, niri and Hyprland come from one pinned nixpkgs revision
(`NIXPKGS_REV` in `dev/compare/lib.sh`). On the review date that revision had Hyprland 0.57.1,
not the 0.57.2 that SOTA_GAPS.md names. All four use the system's Mesa (`nix/system-gl.sh`,
as the Poise package's wrapper does). Without that, niri crashes when the GBM from nixpkgs meets
the system's newer EGL driver.

Settings that are the same everywhere:

- eDP-1 at 2880×1800, 120 Hz, scale 2, VRR off;
- background solid `#303030`, no wallpaper image, no bar, no XWayland;
- gaps of 8 px between windows, no borders, no focus ring, no title bars;
- focus does not follow the mouse;
- Super + left drag moves floating windows. A window with an app id of `poise-compare-float`
  floats;
- effects off: no rounded corners, shadows, blur or animations;
- `-fx` (Poise and Hyprland only): rounded corners, shadows, blur and animations on, and the
  client's windows are 90 % opaque, so that blur has something to do.

The gaps match as closely as each config language allows. Hyprland's `gaps_in` counts per
side, so `gaps_in = 4` gives the same 8 px between windows as sway's `gaps inner 8`.

The runner sets the brightness to 50 % (`COMPARE_BRIGHTNESS`) through logind and the power
profile to `balanced` (`COMPARE_POWER_PROFILE`) through power-profiles-daemon, and records both.

## At the real screen: the owner's steps

Once, with the charger and network on (about 5 minutes; it downloads sway, niri and Hyprland):

```sh
dev/compare/prepare.sh
```

It builds `poise-compare` in release, fetches the pinned compositors, and checks every config.
`/dev/uinput` must be writable by your user. It is on this laptop today, through an ACL. The
script warns when it is not.

Then, for each of the six set-ups:

1. Charge the battery to between 40 and 80 %. Unplug the charger and the dock.
2. Go to a text console (Ctrl+Alt+F3) and log in. Do not start a desktop.
3. Start one command:
   ```sh
   cd ~/git/personal/poise && dev/compare/session.sh poise
   ```
   Then `poise-fx`, `sway`, `niri`, `hyprland` and `hyprland-fx`. Start with `poise` and `sway`.
4. Keep your hands off the keyboard, the touchpad and the lid until it beeps. The screen goes
   dark for 5 minutes during `screen-off`; that is expected. The compositor stops by itself at
   the end, and the console shows where the results are.

Each set-up takes about **50 minutes**: 2 minutes of warm-up, 25 frame and latency runs of
about 65 s each (27 minutes), and 4 idle runs of about 305 s each (20 minutes). All six take
about 5 hours, plus logging in. If the battery drops below 40 %, charge it between set-ups.

The script refuses to start when the battery is outside 40 to 80 %, when it is not discharging,
or when it is started inside a desktop session. `--force` starts it anyway and writes the
reasons into `meta.json`.

Results go to `results/compare/<set-up>-<date>/`. To build the table:

```sh
dev/compare/report.sh --ref poise results/compare/*
```

Log in again for a second or third pass only where a difference is close to the spread.

Emergency exit: Poise Ctrl+Alt+Shift+Escape. In sway, niri and Hyprland the configs bind no keys,
so switch to another console (Ctrl+Alt+F4) and run `pkill -f session.sh`. The compositor
stops with it.

## Without a screen, on vkms (agents)

```sh
dev/compare/session.sh poise --vkms --quick
```

`--vkms` uses the vkms card from `dev/vkms-setup.sh`, never card0. It creates no uinput
devices, because they would reach the owner's session. In `float-move`, a sway IPC
`move position` moves the window instead of the drag (Poise and sway only). Poise gets
`--drm-device` and `--no-libinput`. sway, niri and Hyprland run in a bubblewrap sandbox with a
private runtime folder and no D-Bus session. The sandbox shows only the vkms card in `/dev/dri`
and in `/sys/class/drm`, and has no input devices. Its udev data puts the card on the default
seat. `--quick` runs every scene for a few seconds, 2 runs each, in about 3 minutes.

What ran there on 2026-12-21:

| Compositor | Starts on vkms | Scenes |
|---|---|---|
| Poise | yes | all 14 runs pass; screen off and on works |
| sway | yes (pixman renderer) | all 14 runs pass; `float-move` through sway IPC |
| Hyprland | yes | all 14 runs pass; `float-move` has no mover (no uinput, no sway IPC); the DPMS command was checked by hand |
| niri | starts, but draws nothing | niri needs a card that can render. With the real GPU's render node it also opens card0, which the sandbox must block. The scenes run but no frame is presented |

The latency scenes press no keys on vkms, so they give no latency.

## Files

- `dev/compare/session.sh`: starts one compositor with its config, runs the runner, stops it.
- `dev/compare/runner.sh`: records the facts, warms up, runs the scenes, writes the summary,
  beeps.
- `dev/compare/report.sh`: one table from several result folders.
- `dev/compare/prepare.sh`: build, fetch and check, before the first run.
- `dev/compare/lib.sh`: the pinned nixpkgs revision and shared helpers.
- `dev/compare/configs/`: the six configs.
- `dev/compare/client/`: `poise-compare` (scene client, `/proc` and battery sampler, uinput,
  plan, report). It is a workspace member for fmt, clippy and tests. No product crate depends on
  it, and it uses only crates the workspace already locks.
