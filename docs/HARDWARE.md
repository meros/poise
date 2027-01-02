# Hardware

What Poise needs from graphics cards, screens and input devices, which hardware is covered by
testing, and how to change the mode, refresh rate, HDR or renderer.

- [Support](#support)
- [Screens, modes and docks](#screens-modes-and-docks)
- [Variable refresh rate](#variable-refresh-rate)
- [HDR](#hdr)
- [Choose the renderer](#choose-the-renderer)
- [Fullscreen without drawing](#fullscreen-without-drawing)
- [Input devices](#input-devices)
- [See what your computer has](#see-what-your-computer-has)

## Support

| Hardware | Support |
| --- | --- |
| Intel graphics, `xe` driver | The reference platform |
| Older Intel graphics, `i915` driver | Unverified |
| AMD and NVIDIA graphics | Unverified |
| x86_64 | Supported |
| aarch64 | Unverified. It builds from the same code |
| Several graphics cards | One is used. Screens on the others stay dark, with a line in the log |
| Variable refresh rate | On for fullscreen windows by default. Unverified on real screens |
| HDR | Opt-in, for screens and drivers that offer HDR10 |
| Touchscreens and pens | Supported. Unverified with real devices |

*Unverified* means that nothing rules it out, but nobody checks it as part of the project. Expect to
find problems first.

If you have such hardware, you can [try Poise from a USB stick](USB_IMAGE.md) without installing
anything. A checklist says what to try and makes a report.

Poise needs a driver that takes a whole screen's change at once ("atomic commits"). Intel's, AMD's `amdgpu`
and NVIDIA's `nvidia-drm` with `modeset=1` do; the `radeon` driver for old AMD cards does not. Such a card is
passed over. If no other card works, Poise ends, says why on the console and in the log, and the login
screen comes back. To check yours: `nix run nixpkgs#drm_info | grep ATOMIC`.

Poise draws with Vulkan 1.3 where the card can do everything Poise asks for, and [on the
processor](#choose-the-renderer) elsewhere. For now it also needs a driver with OpenGL ES 3.

| Card | Vulkan on the card |
| --- | --- |
| Intel from Skylake (2015) | Mesa 24.3 or later |
| Intel Broadwell, Haswell and Ivy Bridge | No: their driver lacks `VK_KHR_dynamic_rendering_local_read`, and the older two Vulkan 1.3 |
| AMD from Vega | Mesa 24.2 or later |
| AMD GCN up to Polaris, on `amdgpu` | Mesa 26.3 and Linux 7.3 or later: before, their buffers had no named layouts |
| AMD older than GCN | No: there is no Vulkan driver |
| NVIDIA from the second Maxwell (GTX 900) on | NVIDIA's driver 550 or later, or Mesa's NVK from 25.1 |
| NVIDIA's first Maxwell (GTX 750 and many 800M and 900M) | Only with NVK: no report of NVIDIA's driver has `VK_EXT_queue_family_foreign` |
| NVIDIA Kepler (GTX 600 and 700) and older | No: Vulkan 1.2 at most |
| Raspberry Pi 4 and 5 | No: their driver lacks `VK_KHR_push_descriptor` and `dynamic_rendering_local_read` |
| The card of a virtual machine | Never taken by `auto` |

This is from the source and the release notes of Mesa and Linux, and for NVIDIA from the
[reports of its driver](https://vulkan.gpuinfo.org/listdevicescoverage.php?extension=VK_KHR_dynamic_rendering_local_read&platform=linux),
as of January 2027. It was not tried on each card.

## Screens, modes and docks

**Mode.** Poise uses the mode that the screen prefers, which is not always the fastest one.
`swaymsg -t get_outputs` lists the modes, and the config picks one:

```
output eDP-1 mode 2880x1800@120Hz
```

If the graphics card refuses a mode, the screen does not stay dark. Poise tries the same size at a
lower refresh rate, then smaller sizes, and leaves the other screens alone. The log names the
refused mode and the chosen one. The next time something is plugged in, Poise tries the better mode
again.

**Scale.** Poise works out a scale from the size and resolution of the screen.
`output eDP-1 scale 1.5` sets it yourself.

**Docks and hubs.** A screen behind a dock can come back under another connector name. Its
workspaces, and settings given by `"<make> <model> <serial>"`, follow the screen. Two identical
screens without serial numbers are told apart by their connectors. If a screen is swapped while the
connector stays connected, for example during sleep, Poise reads the new one when the kernel reports
the change.

## Variable refresh rate

`output <name> adaptive_sync off|fullscreen|on`:

| Value | When the refresh rate varies |
| --- | --- |
| `fullscreen` | While something fullscreen covers the screen. The default where the screen supports it |
| `on` | Always, as in sway |
| `off` | Never |

It is not always on by default because a quiet desktop lets the screen fall to its lowest rate. That
makes some OLED screens flicker, and Intel's driver turns off panel self refresh meanwhile.

- Any fullscreen window counts, even a terminal that stands still. If that flickers, use `off`.
- `get_outputs` reports `adaptive_sync_status: enabled` only while the rate really varies.
- If the kernel refuses, the screen goes on at its fixed rate.
- Intel's `xe` driver does not offer it behind a DisplayPort MST dock.

## HDR

`output <name> hdr on` turns on HDR10 where the screen and driver offer it. It is **off by
default**, because some built-in OLED panels can go black with it. Try it before you keep it:

```sh
poisectl output eDP-1 hdr try    # on for 15 seconds, then back by itself
poisectl output eDP-1 hdr on     # within that time: keep it
```

`hdr on` as a command lasts until you log out or reload the config. To keep it for good, put
`output eDP-1 hdr on` in the config. After a crash, HDR always starts off, and a
box on the screen says so. See [what survives](LIVE_SWITCH.md#settings).

In HDR, Poise dims the picture itself, since the panel can ignore its backlight setting. How bright
ordinary white is follows [`sdr_brightness`](SETTINGS.md#input-output-and-seat).

After a sleep, the screen shows an SDR picture for about a second and then goes dark for a moment
while HDR comes on. On the laptop where HDR was tried (eDP 1.5, Intel, `xe`), the screen stayed black
when HDR came first. Poise's log then has `the computer slept; setting up the screen again`. To try whether your
screen can do without, send `poisectl poise_hdr_switch direct`: HDR then comes on with the first picture, and Poise
does not turn the screen off for it. The driver may still do so. Nobody has tried this on a real HDR screen
yet. `poisectl poise_hdr_switch dark` goes back.

### If the picture is black

- After `hdr try`, wait: it ends by itself.
- With another screen at hand, run `poisectl output eDP-1 hdr off`.
- Otherwise, press Ctrl+Alt+F3. Poise turns HDR off before the console shows. Log in there and turn
  it off for the session before you go back:

  ```sh
  poisectl -s "$(ls $XDG_RUNTIME_DIR/sway-ipc.*.sock | head -1)" output eDP-1 hdr off
  ```

- Take `hdr on` out of the config.

The cause is not known. If you [report](TROUBLESHOOTING.md#report-a-problem) it, say whether turning
HDR off and on once more helped, and save `poisectl debug dump` while the screen is black, over SSH or
with another screen. It has what the kernel says: the link, colours and HDR of each screen under
`outputs[].kernel`, and the colour tables under `crtcs[]`. A table with `highest` 0 makes all black. Poise's log has a `connector switched` line for each change, where
`link_was` is the kernel's view of the link to the screen until then, `good` or `bad`.

## Choose the renderer

Poise draws with Vulkan. By default that is the graphics card's own, if it can do all that Poise needs. If
not, as in most virtual machines, Mesa's Vulkan on the processor ("software") draws the same picture: slower,
and with more work for the processor.

If something is drawn wrong, or the screen stays black after login, choose software with a file:

```sh
mkdir -p ~/.config/poise && touch ~/.config/poise/no-vulkan    # software
rm ~/.config/poise/no-vulkan                                   # the card again
```

What is in the file does not matter. Poise looks for it at every start, so it counts from the next
login, or at once with `poise-host ctl switch`, which keeps your apps open. If the picture is black,
make the file on a text console (Ctrl+Alt+F2).

`renderer = "vulkan"` (the card) or `"software"` in `config.toml` and `poise --renderer` win over the file. Don't create a
`config.toml` only to set the renderer: Poise would then read it **instead of** your sway config.

### Automatic fallback

Poise goes to software by itself when the card's Vulkan fails:

| What happened | Software draws |
| --- | --- |
| The card's Vulkan cannot start | From that start |
| Vulkan fails while drawing. Poise restarts it once; a second failure within a minute counts | Until Poise ends |
| A start with Vulkan drew no picture, or Poise ended unexpectedly twice within 10 minutes | Until the computer restarts or Poise is upgraded |
| A start with Vulkan froze the whole computer | For the whole next boot |
| `poise-host` gave up at login, after 30 seconds without a picture or several crashes | For that login, without `poise-host` |

Poise keeps a note of failed starts in `~/.local/state/poise/vulkan-<seat>.json`, for example
`vulkan-seat0.json`. Delete it to have the next start try Vulkan again.

`poisectl debug dump` shows which renderer draws, under `backend.renderer`: `asked_for`, `active`,
`device`, `software`, and `why_not` when something else draws than what was asked for.

While software draws, the apps go on with the graphics card, and Poise copies each of their pictures through
the card's driver. A fullscreen window can still go straight to the screen.

Software needs Mesa's Lavapipe, which the Nix package brings where the system has none. If software fails
too, Poise ends, says why on the console and in the log, and the login screen comes back.

A graphics reset is repaired by that restart of Vulkan.

`renderer = "gles"` still draws with OpenGL ES, which is on its way out. A graphics reset is not repaired
with it.

## Fullscreen without drawing

A fullscreen window can go straight from the app to the screen, without a copy by the graphics card.
Poise does this by itself when the window is alone on the screen, opaque, exactly as large as the
screen and in its colours. The pointer may be over it.

`poisectl debug dump` counts such frames for each screen as `direct_scanout_frames`.
`scanout_refused` counts the fullscreen frames that Poise drew instead, by reason:

| Reason | Meaning |
| --- | --- |
| `alpha` | The window can be see-through and does not say that it is opaque |
| `subsurfaces` | The window has several surfaces, such as a video under its controls |
| `layer_surface`, `other_surfaces` | Something is over it: a notification, a volume display, an animation |
| `color` | Its colours are not the screen's. Always so for an ordinary window in HDR |
| `kms_test`, `framebuffer` | The card does not take the format, the size or the bandwidth |
| `video_coding` | The card cannot read a video with the matrix and range that its app names |
| `shm` | The app draws in shared memory instead of on the graphics card |

[internals/RENDERING.md](internals/RENDERING.md) has the details.

## Input devices

Keyboards, mice, touchpads and lid switches work through libinput. Settings can be for one device,
for one kind of device or for all: see [SETTINGS.md](SETTINGS.md#input-output-and-seat).

A mouse or keyboard that behaves oddly can be repaired with a
[libinput plugin](https://wayland.freedesktop.org/libinput/doc/latest/lua-plugins.html) in
`/etc/libinput/plugins`, with libinput 1.30 or newer. Poise reads them when it starts.

Touchscreens work with several fingers, and pens with pressure, tilt, side buttons and eraser. The
buttons and rings of drawing tablets do nothing.
[SWAY_PARITY.md](SWAY_PARITY.md#touchscreens-and-pens) has the full list.

## See what your computer has

```sh
poisectl debug dump                            # what Poise found and uses
nix run nixpkgs#drm_info                       # everything the driver offers
for c in /sys/class/drm/card*-*; do echo "$c $(cat $c/status)"; done
```
