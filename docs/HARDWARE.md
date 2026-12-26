# Hardware

Poise has run as a daily session on one kind of computer: a laptop with an Intel Lunar Lake
processor (`xe` driver), a 2880x1800 120 Hz screen and an external 4K screen. Everything else is
untested. This page says what Poise needs from the hardware and what its limits are.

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
  `direct_scanout_frames` in `poisectl debug dump` counts it.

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
default and parked**: on one laptop's built-in screen (eDP 1.5, Intel) the picture is black while it
is on. There is no record of a correct HDR picture on any other screen.

**To get the picture back,** from another screen: `poisectl output eDP-1 hdr off`. Without one,
press Ctrl+Alt+F3: Poise turns HDR off before the console shows. There, before you go back:

```sh
poisectl -s "$(ls $XDG_RUNTIME_DIR/sway-ipc.*.sock | head -1)" output eDP-1 hdr off
```

Take `hdr on` out of the config too. After a crash HDR always starts off.

What is known, from kernel 7.3.9 and its `xe` driver in December 2026:

- The kernel accepts everything and logs no error, and pages flip. The 10-bit picture Poise draws is
  right: `crates/poise-render/tests/hdr_gpu_readback.rs` reads it back from the real card, with GLES
  and with Vulkan. It does not cover how the display engine reads the buffer.
- It is not the link: SDR already runs with 10 bits there.
- The screen also has an HDR interface of Intel's own, which the kernel uses only up to eDP 1.4b
  (`intel_dp_aux_init_backlight_funcs`). So nothing turns on PQ decoding (register `0x344`) or sets
  the level (`0x354`, in nits). Written by hand while HDR was on (200 nits, then `0x344` = `93`), the
  panel read them back and stayed black in every step. They may have to be set during the mode set, or the cause is another.
- Others see it too: a laptop with an Intel GPU and a Samsung OLED [goes black in
  GNOME](https://discussion.fedoraproject.org/t/black-screen-when-turning-on-hdr-in-gnome/160877) and
  works in Windows.

The next step is `dev/hdr-control-run.sh`: it shows HDR on the same screen with plain sway, and reads
the registers under both. A picture with sway means that Poise sets something wrong on the connector
or the planes. Black there too means the kernel or the panel.

## Input

Keyboards, mice, touchpads and lid switches work, through libinput. There is one set of settings for
each kind of device, not for each device.

Touchscreens and pens work: several fingers, and a pen's pressure, tilt, side buttons and eraser.
This is tested with simulated devices only, not on real screens. The buttons and rings of drawing
tablets do nothing. See [SWAY_PARITY.md](SWAY_PARITY.md#touchscreens-and-pens).

## What does my computer have?

```sh
poisectl debug dump                            # what Poise found and uses
nix run nixpkgs#drm_info                       # everything the driver offers
for c in /sys/class/drm/card*-*; do echo "$c $(cat $c/status)"; done
```
