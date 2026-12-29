# Noctalia on Poise

[Noctalia](https://github.com/noctalia-dev/noctalia) is a desktop shell: a bar, a launcher, notifications, a
control centre, a wallpaper and a lock screen in one program. It is a project of its own, not part of Poise.
This page describes version 5, tested with 5.8.

Noctalia finds Poise through `SWAYSOCK` and treats it as sway. There is nothing to switch on.

![A light desktop in rose and violet: an article, a tab group and a terminal under a bar, with a notification in the corner](assets/noctalia-rose-pine.webp)

## Install

Noctalia calls `swaymsg` for the keyboard layout, for turning screens off and for logging out, so install sway
too. You do not have to run it.

**NixOS.** `pkgs.noctalia` is in nixpkgs unstable:

```nix
{ pkgs, ... }:
{
  programs.poise.enable = true;
  environment.systemPackages = [ pkgs.noctalia pkgs.sway-unwrapped ];

  # What its Wi-Fi, Bluetooth, power and battery parts read
  networking.networkmanager.enable = true;
  hardware.bluetooth.enable = true;
  services.power-profiles-daemon.enable = true;
  services.upower.enable = true;
}
```

**Home Manager.** Noctalia's flake has a module, `homeModules.default`, that writes its settings from Nix. The
settings below go into `programs.noctalia.settings`. Leave its `systemd.enable` off, and start Noctalia from the
Poise config.

**Elsewhere.** Take Noctalia from your distribution, as its
[install page](https://docs.noctalia.dev/noctalia/getting-started/installation/) shows. The lock screen of a
Noctalia from Nix cannot check your password there. The package `sway` brings `swaymsg`.

## A config to start from

`~/.config/poise/config`:

```
set $mod Mod4
set $shell noctalia msg

include ~/.config/poise/noctalia
exec noctalia

gaps inner 12

bindsym $mod+Return exec foot
bindsym $mod+q kill
bindsym $mod+d exec $shell panel-toggle launcher
bindsym $mod+a exec $shell panel-toggle control-center
bindsym $mod+Shift+e exec $shell panel-toggle session
bindsym $mod+Ctrl+l exec $shell session lock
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

bindsym --locked XF86AudioRaiseVolume exec $shell volume-up
bindsym --locked XF86AudioLowerVolume exec $shell volume-down
bindsym --locked XF86AudioMute exec $shell volume-mute
bindsym --locked XF86MonBrightnessUp exec $shell brightness-up
bindsym --locked XF86MonBrightnessDown exec $shell brightness-down
```

The included file does not exist before Noctalia has written it, and `poise --check-config` says so. The
[next step](#one-theme-for-the-shell-and-the-windows) makes it.

Take out other bars, notification programs, wallpaper programs and `swayidle` lines from a config that you bring
along: Noctalia does their work.

To look at it in a window of your present session first, let Poise run the `exec` line there too:

```sh
poise --nested --run-startup
```

## One theme for the shell and the windows

Noctalia fills in templates with the colours of its theme. With this one, a new theme also recolours the borders,
the tabs and the overview of Poise.

![The theme changes from Rosé Pine to Gruvbox, to Nord and back: the bar, the tabs, the borders and the apps change colour, then the wallpaper](assets/noctalia-themes.webp)

Save as `~/.config/noctalia/poise.template`:

```
client.focused          {{colors.primary.default.hex}} {{colors.surface_container.default.hex}} {{colors.on_surface.default.hex}} {{colors.secondary.default.hex}} {{colors.primary.default.hex}}
client.focused_inactive {{colors.outline.default.hex}} {{colors.surface.default.hex}} {{colors.on_surface_variant.default.hex}} {{colors.outline.default.hex}} {{colors.outline.default.hex}}
client.unfocused        {{colors.outline.default.hex}} {{colors.surface.default.hex}} {{colors.on_surface_variant.default.hex}} {{colors.outline.default.hex}} {{colors.outline.default.hex}}
client.urgent           {{colors.error.default.hex}} {{colors.surface.default.hex}} {{colors.on_surface.default.hex}} {{colors.error.default.hex}} {{colors.error.default.hex}}
poise_edge tone {{mode}}
layer_effects "tab-strip" {
    liquid_glass enable
    liquid_glass_fill_color {{colors.surface_container.default.hex}}
    liquid_glass_fill_alpha 0.72
}
poise_style title.current "fill {{colors.surface_variant.default.hex}}; text {{colors.on_surface.default.hex}}"
poise_style title.focused "fill {{colors.primary.default.hex}}; text {{colors.on_primary.default.hex}}"
poise_style * "text {{colors.on_surface.default.hex}}; text_soft {{colors.on_surface_variant.default.hex}}; fill {{colors.surface_container.default.hex}}; danger {{colors.error.default.hex}}"
```

The tab with the focus gets the colour of the active workspace in the bar. For the bar's font on tabs too, add a
line such as `font Ubuntu Sans 10` to your Poise config.

Then name it in `~/.config/noctalia/config.toml`:

```toml
[theme]
mode = "dark"
source = "builtin"
builtin = "Nord"

[theme.templates.user.poise]
input_path = "$XDG_CONFIG_HOME/noctalia/poise.template"
output_path = "$XDG_CONFIG_HOME/poise/noctalia"
post_hook = "swaymsg reload"

[shell.panel]
transparency_mode = "glass"
```

The `include` line in the Poise config reads the result. Change the theme in Noctalia's settings, or with a
command:

```sh
noctalia msg color-scheme-set builtin Gruvbox
noctalia msg theme-mode-set light
```

Two more of its themes, Gruvbox with master-stack and Nord with the scrolling layout:

![A warm dark desktop: a large editor with two windows beside it, and a bar down the left edge](assets/noctalia-gruvbox.webp)

![A cool dark desktop: columns that go past the edges of the screen, and a launcher over them that blurs what is behind it](assets/noctalia-nord.webp)

Noctalia's own template named "sway" writes for sway, not for Poise. Leave it off.

`transparency_mode = "glass"` makes the panels translucent. Noctalia then asks for a blur behind them, and Poise
draws it. To choose for yourself, or to turn it off for one panel, name it in the Poise config. The names start
with `noctalia-`, such as `noctalia-panel`, `noctalia-notification` and `noctalia-bar-main` for the bar `main`:

```
layer_effects "noctalia-bar-main" "blur disable"
```

## What works

| Part | Notes |
| --- | --- |
| Bar and dock | Workspaces of each screen by click and wheel, urgent ones marked, window title, taskbar, tray, keyboard layout |
| Launcher, control centre, settings, session menu | Also over a fullscreen window |
| Notifications, clipboard history, volume and brightness messages | |
| Window switcher | With live pictures |
| Wallpaper | One for all screens or one for each, with animated changes |
| Lock screen | If Noctalia crashes, the screen stays locked. Start it again to unlock |
| Idle | Lock, screen off and back, and its switch to stay awake |
| Night light | Stays over a live switch |
| Screenshots | Screen and window |
| [Live switch](LIVE_SWITCH.md) | The shell stays open while Poise is replaced |

## What does not

- **Minimise.** Poise has no minimised windows, as sway has none. The
  scratchpad is the nearest thing.
- **The name.** The control centre may say "Sway" with the version of the `sway` program.
- **Less motion.** Noctalia has its own switch for its animations and does not follow the one of Poise.
- **A picture of the lock screen** is black, by [design](SCREEN_CAPTURE.md).
