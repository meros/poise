# Dux Shell (DankMaterialShell) on Poise

[Dux Shell](https://github.com/duxlabs-dev/dux-shell), formerly DankMaterialShell, is a desktop shell in
the style of Material Design: a bar, a dock, a launcher, notifications, a control centre, a wallpaper and a lock
screen. It takes its colours from the wallpaper. It is a project of its own, not part of Poise. This page
describes version 2.2. The program is still called `dms`.

Dux Shell finds Poise through `SWAYSOCK` and treats it as sway. There is nothing to switch on.

![A light desktop in the greens of Van Gogh's Wheat Field with Cypresses: a letter and an editor, and over them the music panel of the shell](assets/dux-wheat.webp)

## Install

**NixOS.** The module is in nixpkgs unstable. In releases that do not know it yet it is `programs.dms-shell`:

```nix
{ pkgs, ... }:
{
  programs.poise.enable = true;
  programs.dux-shell.enable = true;
  programs.dux-shell.systemd.enable = false;   # the Poise config starts it
  environment.systemPackages = [ pkgs.sway-unwrapped ];   # for swaymsg
  fonts.packages = [ pkgs.inter ];
}
```

**Elsewhere.** Take it from your distribution, as its
[install page](https://duxlabs.dev/docs/dms/installation) shows. The package `sway` brings `swaymsg`.

## A config to start from

`~/.config/poise/config`:

```
set $mod Mod4
set $shell dms ipc call

include ~/.config/poise/dux
exec dms run

gaps inner 14
corner_radius 16
# A blur behind windows that let some of the wallpaper through
blur enable
blur_passes 4
blur_radius 8
font Inter 10

bindsym $mod+Return exec foot
bindsym $mod+q kill
bindsym $mod+d exec $shell spotlight toggle
bindsym $mod+a exec $shell control-center toggle
bindsym $mod+m exec $shell dash toggle media
bindsym $mod+v exec $shell clipboard toggle
bindsym $mod+Shift+e exec $shell powermenu toggle
bindsym $mod+Ctrl+l exec $shell lock lock
bindsym $mod+o poise_overview

bindsym $mod+Left focus left
bindsym $mod+Down focus down
bindsym $mod+Up focus up
bindsym $mod+Right focus right
bindsym $mod+Shift+Left move left
bindsym $mod+Shift+Down move down
bindsym $mod+Shift+Up move up
bindsym $mod+Shift+Right move right
bindsym $mod+1 workspace number 1
bindsym $mod+2 workspace number 2
bindsym $mod+3 workspace number 3
bindsym $mod+Shift+1 move container to workspace number 1
bindsym $mod+Shift+2 move container to workspace number 2
bindsym $mod+Shift+3 move container to workspace number 3

bindsym --locked XF86AudioRaiseVolume exec $shell audio increment 3
bindsym --locked XF86AudioLowerVolume exec $shell audio decrement 3
bindsym --locked XF86AudioMute exec $shell audio mute
```

The included file does not exist before Dux Shell has written it, and `poise --check-config` says so. The
[next step](#one-theme-for-the-shell-and-the-windows) makes it.

Take out other bars, notification programs, wallpaper programs and `swayidle` lines from a config that you bring
along: Dux Shell does their work.

To look at it in a window of your present session first, let Poise run the `exec` line there too:

```sh
poise --nested --run-startup
```

## One theme for the shell and the windows

Dux Shell makes its colours with [matugen](https://github.com/InioX/matugen), and fills in your templates along
with its own. With this one, a new wallpaper, or a change from light to dark, also recolours the borders, the tabs
and the overview of Poise.

`~/.config/matugen/config.toml`:

```toml
[config]

[templates.poise]
input_path = "~/.config/matugen/poise.template"
output_path = "~/.config/poise/dux"
post_hook = "swaymsg reload"
```

Save as `~/.config/matugen/poise.template`:

```
client.focused          {{colors.primary.default.hex}} {{colors.surface_container.default.hex}} {{colors.on_surface.default.hex}} {{colors.secondary.default.hex}} {{colors.primary.default.hex}}
client.focused_inactive {{colors.outline.default.hex}} {{colors.surface.default.hex}} {{colors.on_surface_variant.default.hex}} {{colors.outline.default.hex}} {{colors.outline.default.hex}}
client.unfocused        {{colors.outline_variant.default.hex}} {{colors.surface.default.hex}} {{colors.on_surface_variant.default.hex}} {{colors.outline.default.hex}} {{colors.outline_variant.default.hex}}
client.urgent           {{colors.error.default.hex}} {{colors.surface.default.hex}} {{colors.on_surface.default.hex}} {{colors.error.default.hex}} {{colors.error.default.hex}}
poise_edge tone {{mode}}

# Tabs and title bars: a bar like that of Dux Shell, with a pill like that of the workspace
layer_effects "tab-strip" {
    liquid_glass enable
    liquid_glass_fill_color {{colors.surface_container.default.hex}}
    liquid_glass_fill_alpha 0.8
}
poise_style title "font Inter; font_size 13; font_weight 400 500; radius 16; padding 14; line none; text {{colors.on_surface_variant.default.hex}}"
poise_style title.current "fill {{colors.surface_container_highest.default.hex}}; text {{colors.on_surface.default.hex}}; radius 99"
poise_style title.focused "fill {{colors.primary.default.hex}}; text {{colors.on_primary.default.hex}}; radius 99"

# Labels of the overview, pins and notices
poise_style * "text {{colors.on_surface.default.hex}}; text_soft {{colors.on_surface_variant.default.hex}}; fill {{colors.surface_container.default.hex}}; danger {{colors.error.default.hex}}; font Inter"
```

The `include` line in the Poise config reads the result. Then, under *Appearance* in the settings of Dux Shell:

- Choose the *Dynamic* colours, those of the wallpaper. Templates are filled in for the other themes too.
- Choose Inter as the font, or write your font in the template: the tabs then have the font of the bar.
- Turn on *Background blur* and make the popups a little transparent. Poise draws the blur behind them. In
  `~/.config/dms/settings.json` that is `"blurEnabled": true` and `"popupTransparency": 0.8`.

The terminals let some of the wallpaper through, with `alpha=0.8` in `foot.ini`.

The same by night, with Rousseau's *Fight Between a Tiger and a Buffalo*, in the overview of Poise:

![A dark green desktop on a jungle painting: the overview shows three workspaces with a book, an editor, pictures and music, under the bar of the shell](assets/dux-jungle.webp)

## What works

Tested with Dux Shell 2.2.0:

| Part | Notes |
| --- | --- |
| Bar and dock | On each screen. Workspaces by click, urgent ones marked |
| Launcher, control centre, dash | With the blur of Poise behind them |
| Notifications, clipboard history, volume messages | |
| Wallpaper | On each screen |
| Lock screen | Locks and unlocks. Its password check was not part of the test |
| Night mode | |
| Screenshots | |
| Colours | A change of wallpaper or from light to dark reaches Poise too |

Wi-Fi, Bluetooth, battery, brightness, idle and the [live switch](LIVE_SWITCH.md) were not tested.

## What does not

- **The names.** The control centre says "Sway".
- **Its overview** is made for other compositors. Use `poise_overview`.
- **Less motion.** Dux Shell has its own switch for its animations and does not follow the one of Poise.
- **A picture of the lock screen** is black, by [design](SCREEN_CAPTURE.md).
