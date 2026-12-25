# Where Poise falls short of the best compositors

**Replaced on 25 December 2026 by [landscape-2026-12.md](landscape-2026-12.md).** This page is kept as
it was.

Reviewed 2026-12-20 against Poise `main` at `e86a15a`, and checked again on 2026-12-23 against the
code of landing group A (`train/a`, `5967d43`). The other compositors were not read again. This is a
list of gaps and an order to close them in, not a plan for how to build each one.

## The short answer

Poise matches sway's window behaviour and adds SwayFX's effects. Of the twelve gaps found on
2026-12-20, the code for ten is done (1 to 7, 10, 11 and 12), though some still need a check on
the laptop. What is left, in order:

1. Survive a GPU reset (#8). Crashes and upgrades no longer close the apps.
2. Start frames later, so that typing and scrolling show sooner (#9).
3. Check on the laptop what has only been tested without it: a return after a long absence (#3), the
   touchscreen and pen (#5) and the everyday fixes in #11 and #12.

How sure we are, per gap:

- **Reproduced**: we ran it and saw it, on the virtual screen (vkms) or with `--check-config`.
- **Seen**: in a log from the owner's laptop. The cause may be open.
- **Code**: the code that would do it does not exist. Not tried on hardware.

Sizes are rough: S is one place in the code, M is several files, L is a design of its own.

## The gaps, ranked

First by what the owner notices daily, then by the risk of losing the session. `state.rs` and `drm/`
are in `crates/poise-backend/src/`.

| # | Gap | What the owner notices | Proof | Size | Must wait for |
|---|---|---|---|---|---|
| 1 | Windows get the focused screen's scale, not their own | Text on the laptop turns blurry while working on the external screen | Reproduced | S | **Fixed** in `fix/per-output-scale` and `fix/output-enter-leave`; hardware check pending |
| 2 | `output power off` leaves the screen on | The OLED stays lit after the idle lock: battery and burn-in | Reproduced | S | **Fixed** in `fix/output-power-off`; confirmed on the laptop 2026-12-23 |
| 3 | Coming back to Poise can freeze everything | Black screen. Once 13 s, ended with the emergency exit, so every app was lost | Cause found (GPU memory in swap) | M | **Fixed on `fix/activate-freeze`:** a helper thread brings GPU memory back before drawing. On the laptop a return after 1.5 s took 1.6 s; a long absence is not tried yet |
| 4 | A client that commits without changes causes full redraws | Fan and battery, if an open app does this | Reproduced with a test client | S–M | **Fixed** in v0.8 step 7a: such a commit is answered from a timer and draws nothing |
| 5 | Touchscreen and pen do nothing | Both are built into this laptop | Code | M | **Done on `feat/touch-and-pen`**, tested with simulated devices; not tried on the real screens yet |
| 6 | Input settings are dropped without a word | The config maps touch and pen to a screen. That had no effect | Reproduced | M to support | **Done:** `map_to_output` works (`feat/touch-and-pen`), and the check names every setting that does nothing (`fix/config-input-warnings`) |
| 7 | ~~Tab titles know one font~~ Closed | Bar height follows the font since `9393447` | Code | S | Done |
| 8 | A crash or a GPU reset ends every app | Rare, but costs all open work | Code | L | **Crash and upgrade: done**, also in the login session (`poise-session` runs Poise under `poise-host`); hardware check pending. GPU reset: open |
| 9 | Frames start right at vblank | Up to one extra refresh of delay when typing or scrolling | Code, not measured | M–L | Steps 0 and 7: done once 7c lands |
| 10 | ~~Swipes act only when the fingers lift~~ Closed | Workspace changes, the overview and strip scrolling follow the hand since M3b | Code | M | Done (`c3ee5e3`) |
| 11 | No picture under the pointer when dragging | A dragged file or tab is invisible | Code | S–M | **Fixed:** `fix/dnd-icon` (`dnd_icon.rs`); hardware check pending |
| 12 | Small everyday gaps: key lights, frozen apps, hidden idle inhibitors | Caps Lock light stays dark; no "not responding"; a hidden tab keeps the screen awake | Code | S each | **Fixed:** key lights and `xkb_numlock` in `fix/keyboard-leds` (`keyboard_leds.rs`); hidden idle inhibitors in `fix/idle-inhibit-visible` (`idle_inhibit.rs`); frozen apps reported in `fix/xdg-ping` (`xdg_ping.rs`), log and debug dump only, no ping on close yet. Hardware checks pending |

### Evidence, and who does it better

The "In Poise" column says what was found on 2026-12-20, with line numbers from `e86a15a`. For a gap
that the table above calls fixed, it describes the old behaviour.

| # | In Poise | Better elsewhere |
|---|---|---|
| 1 | `state.rs:4471` sends the *focused* output's scale on every commit. The right lookup (`state.rs:1660`) runs only when outputs change. A window that stayed on a scale-2 screen was told 2.0, 1.25, 2.0 as focus moved. After `move container to output`, the client also got no leave or enter. No test has two scales | wlroots uses the [largest scale of the outputs a surface is on](https://gitlab.freedesktop.org/wlroots/wlroots/-/blob/0.20.0/types/scene/surface.c) |
| 2 | `drm/mod.rs:1491` sets a flag and `drm/scanout.rs:589` then skips drawing. Nothing disables the CRTC. The kernel still said `On` and `enabled` while IPC said `power: false` | sway [disables the output](https://github.com/swaywm/sway/blob/1.12/sway/config/output.c); niri [clears the surface](https://github.com/niri-wm/niri/blob/v26.04/src/backend/tty.rs). sway and Hyprland also let tools do it over a Wayland protocol |
| 3 | `run-tty-20261220-113337.log`, 18:59 local: `activate` took 2.2 s, then one eDP-1 frame 13,089 ms. `drm.activate(true)` (`drm/mod.rs:1140`) turns every connector off, then each screen is set up again in a blocking call on the main loop. sway logged "Device or resource busy" at the same moment, so the two may have fought over the card. Found later: no kernel or flip timeout; Poise was in D state while about 530 MB came back from swap. A GL test program reproduced it, 14 s in one glFlush after 45 min in the background; the `EBUSY` is routine for sway | Not compared: no other compositor was tried through the same switch |
| 4 | `state.rs:4457` treats every commit as a new buffer, and `state.rs:3604` treats "no damage" as "all of it". The client asked only for frame callbacks: about 60 redraws/s, against 0 when idle | niri [answers such callbacks from a timer](https://github.com/niri-wm/niri/blob/v26.04/src/niri.rs) and does not draw |
| 5 | Was: the seat had only a keyboard and a pointer, and touch and tablet events ended in `_ => {}`. Now `state/touch.rs`, `state/pen.rs` and `state/screen_input.rs` in `poise-backend` handle them; what they do and what is missing is in [SWAY_PARITY.md](../SWAY_PARITY.md#touchscreens-and-pens) | sway, niri, Hyprland and COSMIC support touch and tablets; sway can [map a device to a screen](https://github.com/swaywm/sway/blob/1.12/sway/sway-input.5.scd) |
| 6 | Was: `apply_input_directive` dropped unknown keys in `_ => {}`. Now `poise-config/src/sway_input.rs` warns, with file and line, about every input setting it does not apply as written: a sway setting Poise lacks, an unknown one, a value it changes or cannot read, and a selector it cannot honour. `--check-config` prints the warnings (exit code still 0) and so does the log at start and reload. On the owner's config: `seat xcursor_theme` and three title settings (`font` is applied since `feat/system-fonts`). One setting still applies to all devices (`drm/mod.rs:1714`). What is still dropped without a word is listed below the table | sway applies settings per device |
| 7 | **Closed (`feat/system-fonts`).** Before: `poise-render/src/font.rs` loaded only the built-in Inter. Now Poise loads the fonts fontconfig's configuration lists (fontdb, no libfontconfig) on a helper thread at startup, keeps Inter as the last resort, and falls back per glyph to colour emoji (drawn in colour by the GLES text shader; Vulkan still draws them in the text colour) and to CJK fonts. sway's `font pango:<families> [style] <size>` sets the family list, weight, style and size of titles and tabs, and a reload applies it. Tests and goldens keep the embedded font. Cost on the owner's laptop: 9–14 ms to load 401 faces, off the main thread; 8–50 ms once, the first time a title needs the emoji or CJK font; about 2 MiB RSS for the database and 7.6 MiB after the first such title, mostly mapped font pages. The bar's height follows the font and `titlebar_padding` since `9393447` | sway draws titles with Pango and the system fonts |
| 8 | Nothing in the backend or renderer checks for a lost GL context. The flip watchdog redraws on the same context. [LIVE_SWITCH.md](live-switch-design.md) is the answer for crashes | sway [creates the renderer again](https://github.com/swaywm/sway/blob/1.12/sway/server.c) after a reset |
| 9 | `drm/mod.rs:1222` sends callbacks and draws at once, so a client's answer waits for the next frame. `max_render_time` is accepted and ignored (`poise-wm/src/command.rs:938`). A cursor-only flip also uses up the frame | KWin [predicts the draw time and starts late](https://invent.kde.org/plasma/kwin/-/blob/v6.8.4/src/core/renderloop.cpp); so does [COSMIC](https://github.com/pop-os/cosmic-comp/blob/epoch-1.12.0/src/backend/kms/surface/timings.rs). [GNOME 51](https://release.gnome.org/51/) reports better scheduling too. sway's default and niri do *not* start late |
| 10 | **Closed (M3b).** Gestures reach the shell as begin/update/end (`poise_shell::Gesture`). The overview, workspace switching and strip scrolling follow the fingers, settle by release speed, and rubber-band at the ends with `poise_math`. While the direction is still open, the engine holds the begin and the updates, and replays them to the client under the pointer when the shell lets the swipe go. `bindgesture` claims at the begin and fires at the end, as in sway. **Left:** pinch has no follow-the-fingers use yet; a swipe the shell lets go reaches the client up to 12 px late; live windows scaled down in the overview are sampled without a mipmap pyramid (only clones get one), and the overview doesn't dim the backdrop | [niri](https://github.com/niri-wm/niri/blob/v26.04/docs/wiki/Gestures.md), Hyprland, COSMIC, GNOME and KDE follow the fingers |
| 11 | `ClientDndGrabHandler` is empty (`state.rs:5177`), so the icon surface is never drawn | sway and niri draw it |
| 12 | LED changes are not handled (`state.rs:5142`). No `xdg_wm_base` ping exists. Idle inhibitors count while hidden (`state.rs:4791`) | niri sets the LEDs; Hyprland [has a "not responding" dialog](https://github.com/hyprwm/Hyprland/blob/v0.57.2/src/config/values/ConfigValues.cpp); sway counts only [visible inhibitors](https://github.com/swaywm/sway/blob/1.12/sway/desktop/idle_inhibit_v1.c) |

### Still dropped without a word

Found while doing the warnings for #6; each is small.

- `bindsym` and `bindgesture` ignore `--input-device=`, so the binding fires for every device (`sway.rs`, `parse_bindsym`).
- Commands Poise accepts and ignores, over IPC and in `for_window` and bindings: `max_render_time`, `opacity`, `inhibit_idle`, `shortcuts_inhibitor`, `input` and more (`poise-wm/src/command.rs`, the `Nop` arm). `swaymsg` reports success.
- Values that cannot be read or are out of range: `blur*` and `shadow*` (`apply_window_effect`), `animation_duration_ms`, colours in `client.focused` and `client.unfocused`, `workspace_layout` (an unknown one means split), `hide_lone_tab`.
- In a combined line such as `output X pos 0 0 scal 2`, a misspelt setting is taken as one more value of the setting before it.
- The fallback colour after `output <name> bg <file> <mode>`.
- Unknown keys in `config.toml`.

### Smaller gaps, worth a line each

- **Protocols.** Missing: `ext-workspace` (sway 1.12 and niri have it), `xdg-foreign` (portal dialogs
  cannot attach to their window), `fifo` and `commit-timing` (Smithay 0.7.1 has both). Screen and
  window sharing is in place.
- **Accessibility.** No zoom and no screen reader support. niri has had [Orca
  support](https://github.com/niri-wm/niri/blob/v26.04/docs/wiki/Accessibility.md) since 25.08.
  Hyprland and COSMIC can zoom. sway has neither.
- **VRR.** Per screen: off, always, or (the default) only under fullscreen. niri can also limit it to
  chosen windows, Hyprland to fullscreen games and video.
- **Colour.** No ICC profile, and the screen's own primaries are not read. The wide-gamut OLED may
  show too strong colours. sway 1.12 can fix both, but not by default.
- **Title bars against SwayFX and sway.** No blur behind them, corners round differently, no indicator
  colour on a lone split child, every tab shows as focused when its parent is, no urgent events over
  IPC, and `seat xcursor_theme` cannot change at runtime through `swaymsg`.
- **Releases.** No git tags, only a first record of which hardware checks passed (DOGFOODING.md, "What is confirmed on the laptop"), and no soak
  test. sway, niri and Hyprland ship numbered releases with notes.

## Claims that were larger than the code

The documents were corrected together with this review. This is what they said before.

| Claim | What exists |
|---|---|
| "DRM/KMS device reset resilience" (ROADMAP, `v0.6` M1); "Lost flips / GPU reset" (DOGFOODING) | Lost page flips are handled. A lost GL context is not (#8) |
| "Vulkan / HDR Linear Compositor Backend", Shipped (ROADMAP, `v0.6` M2) | On the real screen Vulkan is only probed (`drm/mod.rs:235`); drawing is always GLES. HDR assumes a 1000-nit screen (`drm/mod.rs:1022`). Both still true on 2026-12-23 |
| "Automatic DRM direct scanout for zero gaming/video penalty" (README) | The code exists. It works on the external screen: 359 frames went direct on DP-3 in the 21–23 December sessions. The 18–20 December sessions say `direct=0`; we do not know whether a fullscreen window was open |
| Frosted blur via `ext-background-effect-v1` (README, ARCHITECTURE) | Only `wlrfx-background-effect-shape-v1` exists. niri 26.04 and Hyprland have the `ext` one |
| "Multi-output fractional scaling" (ROADMAP) | Was wrong with two scales (#1); fixed since |
| AI limits are "strictly" enforced (ROADMAP, `v0.3` M4) | True for a client that uses a token. One that connects without a token is full admin (`poise-ai/src/session.rs:319`). The roadmap says so, but a token then limits only programs that choose it |
| "The backend never sets `VRR_ENABLED`" (HARDWARE) | Out of date the other way: it does (`drm/mod.rs:934`) |

## What Poise already does better

- **Sway behaviour is tested against a real sway.** niri and Hyprland have other layouts, so for an
  i3 user this is the point.
- **Undo for layout changes**, and **an audited control interface for AI agents**. We know of neither in
  the other six, but did not search for them.
- **Real KMS tests without a screen.** Gaps 1, 2 and 4 were reproduced with `dev/run-vkms.sh`.
- **Ways out when stuck:** an emergency key chord, and a console that comes back after a panic.

On par, not better: blur and shadows per window (SwayFX has them), and hiding capture and input
injection from sandboxed apps (sway does it too; Poise has a test for the list).

## Not worth doing now

| Idea | Why not |
|---|---|
| More than one GPU | This laptop has one. Poise ignores the others safely |
| Vulkan on the real screen | No gain the owner would see is known, and GLES works |
| ICC profiles | Wide-gamut colours annoy less than gaps 1–7 |
| Turning on overlay planes for power | KWin measured [13.3 to 11.5 W](https://zamundaaa.github.io/wayland/2025/10/23/more-kms-offloading.html) for 4K video, on AMD. Measure here first |
| niri-style scrolling layout | M3 builds the layouts it needs |
| VR headsets, own remote desktop | No use for them here |

## How to compare fairly (not run)

The baselines in step 0 measure Poise from the inside, without a GPU. They catch regressions, but
cannot compare compositors. This needs tools that look from the outside and treat all four the same.

**Same for all:** one nixpkgs revision (it had niri 26.04 and Hyprland 0.57.2 on the review date),
release builds, eDP-1 at 2880×1800, 120 Hz, scale 2, VRR off, same wallpaper, same clients and window
sizes, no bar, fixed brightness, same power profile. Run Poise and Hyprland twice: effects off and
effects on. sway and niri run without effects. Compare "off" with "off". Two minutes of warm-up, random
order. Five runs of one minute per scene; for idle power, one run of five minutes per scene and login.
Report the median and the spread, and publish the raw numbers. SwayFX, the owner's session today, can
replace sway if the question is "what do I gain by switching".

| Measure | Tool | Scenes |
|---|---|---|
| Frame cost | CPU time from `/proc/<pid>/stat`, GPU time from `/proc/<pid>/fdinfo`, per shown frame. Missed frames from a small `wp_presentation` client | Scrolling terminal, 60 fps video, moving a floating window, workspace switch |
| Input latency, relative | A client changes colour on a key press. The key comes from `uinput`; the end is its `wp_presentation` time | Idle, and with a video beside it |
| Input latency, real | A microcontroller acts as a USB keyboard and reads a photodiode on the screen. 200 presses | The same client |
| Idle power | `BAT0/power_now` each second, plus context switches from `/proc/<pid>/status` as a count of wakeups | Static desktop; blinking terminal cursor; a client that only asks for frame callbacks (#4); screen off (#2) |

**Without a screen, by an agent:** write the client and the scripts, and test them on Poise on vkms.
Count redraws and wakeups when idle, CPU per frame, and memory over 24 hours. Whether sway, niri and
Hyprland also start on the vkms seat must be tried first. vkms numbers say nothing about GPU cost,
latency or power.

**At the real screen, by the owner:**

1. Unplug the dock and charger, with the battery between 40 and 80 %.
2. Log in to one compositor, start the script, and keep hands off until it beeps: about an hour.
   The script stores versions and settings with the results.
3. Repeat for the six set-ups (Poise and Hyprland count twice). Start with Poise and sway. Log in again
   for a second and third pass only where the difference is close to the spread.
4. For real latency only: tape the photodiode to the same spot each time. 10 minutes per compositor.

**What would mislead:** comparing glass against no glass; trusting `wp_presentation` alone, since each
compositor reports its own time; the first run after a login; differences smaller than the spread.

**Status:** the tool is built: `dev/compare/` and [COMPARE.md](../COMPARE.md). On vkms, Poise, sway and Hyprland start and run every scene. niri starts but draws nothing there: it needs a render-capable card. The pinned nixpkgs (`6dadaf43`) has Hyprland 0.57.1, which takes a Lua config. Workspace switching is not a scene; the internal baseline covers it for Poise.

Gap 4, from vkms (not a comparison, the renderers differ): a client that only asks for frame callbacks cost Poise 1221 ms of CPU per second before step 7a and 15 after it; sway takes 9. A blinking cursor wakes Poise 100 times/s and sway 4 times/s; about 90 % of Poise's wakeups there are llvmpipe's threads, which a real GPU does not have ([PERFORMANCE.md](performance-diary.md)).

## What we could not verify

- The 13-second freeze (#3) itself was not reproduced in Poise; its cause was reproduced in a GL test program. It does not need sway: any time in the background under memory pressure will do.
- Gaps 5, 7, 8, 11 and 12 come from reading the code. Nobody plugged in a pen or forced a GPU reset.
- Any claim about speed against the others. No numbers exist for this laptop.
- Overlay planes, tearing and HDR on real hardware, and direct scanout on the built-in screen. HDR is off without `hdr on`: on the built-in screen it gave a black picture (2026-12-23, parked, [HARDWARE.md](hardware-probe.md#hdr-on-the-built-in-panel)), and no external HDR screen has been tried.
- Memory growth over days.

## Versions compared

Release pages and source at the tag, read on 2026-12-20. The others were not run.

| Compositor | Version | Source |
|---|---|---|
| sway / wlroots | 1.12 / 0.20 | [release](https://github.com/swaywm/sway/releases/tag/1.12) |
| niri | 26.04 | [release](https://github.com/niri-wm/niri/releases/tag/v26.04) |
| Hyprland | 0.57.2 | [release](https://github.com/hyprwm/Hyprland/releases/tag/v0.57.2) |
| KWin | 6.8.4 | [source](https://invent.kde.org/plasma/kwin/-/tree/v6.8.4) |
| Mutter | 51 | [GNOME 51 notes](https://release.gnome.org/51/) |
| COSMIC | epoch 1.12.0 | [source](https://github.com/pop-os/cosmic-comp/tree/epoch-1.12.0) |
