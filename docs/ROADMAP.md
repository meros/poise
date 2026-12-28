# Roadmap

Where Poise has gaps, and what it will leave to others. Nothing here has a date, and the order within
a list means nothing. Work in progress is in the
[pull requests](https://github.com/meros/poise/pulls).

## Gaps

**Accessibility**
- A screen magnifier. [Zooming one window](LAYOUTS.md#zoom-any-window) exists, zooming the screen does
  not.
- Screen reader support.

**Colour**
- Colour profiles (ICC).
- HDR as a default. It is [opt-in](HARDWARE.md#hdr), because some panels go black with it.

**Hardware**
- More than one graphics card.
- Verified support for AMD and NVIDIA graphics, and for aarch64.
- Touchscreen gestures for the overview and workspaces, and drag and drop with a finger.
- The buttons, rings and strips of drawing tablets.

**Compatibility**
- The Wayland protocols `ext-workspace`, `xdg-foreign`, `fifo`, `commit-timing` and
  `ext-background-effect`, and popups that follow a window as it moves.
- What sway has and Poise lacks: some [settings](SETTINGS.md#read-but-without-effect), such as bindings for
  mouse buttons, and some [replies over IPC](SWAY_PARITY.md).
- A wallpaper for each screen.
- A `poise_` prefix on every command that is Poise's own.

**Installation**
- A binary cache, so that Nix need not compile Poise.

## Out of scope

- **A full desktop.** Panels, launchers, lock screens and settings programs are separate.
  [Posture](https://github.com/meros/posture) is one that fits.
- **Plugins.** The parts of Poise are compiled together, which is what lets their interfaces change.
- **More config formats.** There is sway's syntax, and TOML.
- **An X11 session.** X11 apps run through xwayland-satellite.
- **swaybar.** Poise ignores `bar` blocks. Waybar and other bars work.
- **Different behaviour for what sway already defines.** What Poise takes from a sway config
  means what it means in sway, apart from a list of
  [deliberate differences](SWAY_PARITY.md#deliberate-differences).
- **Installers and packages for other distributions.** You are welcome to maintain one.
