# Hardware

Poise is tested with an Intel Lunar Lake processor (`xe` driver), a 2880x1800 120 Hz screen and an
external 4K screen. Everything else is untested. This page says what Poise needs from the hardware
and what its limits are.

## Graphics

- **One card.** Poise drives the screens of the first graphics card. Connectors on another one are
  left out, with a line in the log.
- **Vulkan** draws by default, and has run on Intel Lunar Lake with Mesa 26.3.2 only. AMD and NVIDIA
  have never been tried. How to choose OpenGL ES: [VULKAN.md](VULKAN.md#choose-gles).
- **A graphics reset.** Poise starts Vulkan again, and goes to GLES when that fails twice within a
  minute. With `--renderer gles` the renderer is not repaired: Poise has to start again.
- **A lost page flip** is noticed after 500 ms, and the screen starts again.
- **Direct scanout.** A fullscreen window that covers the screen and is opaque goes straight to the
  screen, with nothing drawn above it. It has been seen on the external 4K screen only.
  `direct_scanout_frames` in `poisectl debug dump` counts it, and `scanout_refused` counts the
  frames that were drawn instead, by reason. The health line in the log has both, as `direct` and
  `fullscreen_drawn`.

## Screens

- **Mode.** Poise takes the mode that the screen prefers, which can be the slower one. For 120 Hz:
  `output eDP-1 mode 2880x1800@120Hz`. `swaymsg -t get_outputs` lists the modes.
- **Scale.** Without a setting it follows from the size and the resolution. `output eDP-1 scale 1.5`
  sets it.
  A mode that the graphics card refuses does not leave the screen dark: Poise takes the same size
  with a lower refresh rate, then smaller sizes. The log says what was refused and what was chosen,
  and the next plug event tries the better mode again. The other screens are not touched.
- **Docks and hubs.** A screen behind one can come back under another connector name. Its workspaces
  and settings by `"<make> <model> <serial>"` follow the screen. Two equal screens that give no
  serial number are told apart by their connectors. Another screen on a connector that stayed
  connected, also one swapped during sleep, is read again when the kernel reports the change.

## Variable refresh rate

`output <name> adaptive_sync off|fullscreen|on`:

| Value | When the refresh rate varies |
| --- | --- |
| `fullscreen` | Only while something fullscreen covers the screen. The default, where the screen supports it |
| `on` | Always, as in sway |
| `off` | Never |

It has not been looked at on a real screen yet. Why not always: on a quiet desktop the screen falls
to its lowest rate between frames, which makes some OLED screens flicker, and Intel's driver turns
off panel self refresh meanwhile.

- A fullscreen window that stands still, such as a terminal, has it on too. If that flickers, use
  `off`.
- `get_outputs` says `adaptive_sync_status: enabled` only while the rate really varies.
- When the kernel refuses it, the screen goes on at its fixed rate.
- Intel's `xe` driver does not offer it behind a DisplayPort MST dock.

## HDR

`output <name> hdr on` turns HDR10 on, where the screen and the driver say they can. It is **off by
default**. On the one screen it was tried on, a laptop's built-in OLED (eDP 1.5, Intel), it shows a
right picture, but it was black there in earlier trials and nobody knows why.

**Try it first:** `poisectl output eDP-1 hdr try` turns HDR on for 15 seconds, and then the screen goes
back by itself to what it had. `poisectl output eDP-1 hdr on` within that time keeps it, until you log
out or reload the config.

**To get the picture back** when HDR is on to stay, from another screen: `poisectl output eDP-1 hdr
off`. Without one, press Ctrl+Alt+F3: Poise turns HDR off before the console shows. There, before you
go back:

```sh
poisectl -s "$(ls $XDG_RUNTIME_DIR/sway-ipc.*.sock | head -1)" output eDP-1 hdr off
```

Take `hdr on` out of the config too. After a crash HDR always starts off.

What is known, from kernel 7.3.9 and its `xe` driver, on 26 December 2026:

- Windows looked right in Poise with HDR on, three times out of three. The same screen showed HDR10
  under plain sway and in all six steps of `dev/hdr-panel-probe.c`, which goes from what sway sends to
  what Poise sends: 120 Hz, the metadata values, three commits instead of one, the gamma ramp.
- Poise was black there on 23 December, and plain sway once on the 26th, minutes before it worked. In
  that black run the screen's sink status (DPCD register `0x205`) read `05` while HDR was on. It read `01` in every run
  with a picture. That is one case, not a proof.
- It is not panel self refresh or frame buffer compression: both were off in the black run. Nor is it
  the 10-bit picture: `crates/poise-render/tests/hdr_gpu_readback.rs` reads it back from the real
  card, with GLES and with Vulkan.
- The screen ignores its backlight setting in HDR, so Poise dims the picture itself.
- The screen's own Intel HDR registers (`0x344`, `0x354`) do not matter: it shows HDR without them.
- Others see black too: a laptop with an Intel GPU and a Samsung OLED [goes black in
  GNOME](https://discussion.fedoraproject.org/t/black-screen-when-turning-on-hdr-in-gnome/160877) and
  works in Windows.

If it is black again, turn HDR off and on once and note whether that helps. Poise's log has a line
`connector switched` for each time, and `link_was` there is the kernel's state of the screen's link
until then: `good` or `bad`. `dev/hdr-control-run.sh` shows HDR on the same screen with plain sway,
or with the probe, and saves the registers and the kernel's log for each.

## Input

Keyboards, mice, touchpads and lid switches work, through libinput. Settings count for one
device, for a kind of device or for all: see [SETTINGS.md](SETTINGS.md#input-output-and-seat).

Touchscreens and pens work: several fingers, and a pen's pressure, tilt, side buttons and eraser.
This is tested with simulated devices only, not on real screens. The buttons and rings of drawing
tablets do nothing. See [SWAY_PARITY.md](SWAY_PARITY.md#touchscreens-and-pens).

## What does my computer have?

```sh
poisectl debug dump                            # what Poise found and uses
nix run nixpkgs#drm_info                       # everything the driver offers
for c in /sys/class/drm/card*-*; do echo "$c $(cat $c/status)"; done
```
