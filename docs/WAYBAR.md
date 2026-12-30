# Waybar, fuzzel and mako on Poise

You can build a desktop from small programs, as many do with sway: [Waybar](https://github.com/Alexays/Waybar) for the
bar, [fuzzel](https://codeberg.org/dnkl/fuzzel) as the launcher and [mako](https://github.com/emersion/mako) for the
notifications. Each is a project of its own, not part of Poise, and each works without a change for Poise.

A setup for sway keeps working as it is. Here Poise runs a plain sway config with Waybar:

![Poise with a plain sway config: square windows, a tab group, and Waybar at the top](assets/sway-config.webp)

This page has a complete theme to start from, in the colours of
[Kanagawa](https://github.com/rebelot/kanagawa.nvim). It was tested with Waybar 0.16, fuzzel 1.15 and mako 1.11.

![A desktop on Hokusai's Great Wave: a book in a tab group and the bars of the music float over the print, under a bar in three parts](assets/waybar-kanagawa.webp)

## Install

On NixOS:

```nix
{ pkgs, ... }:
{
  programs.poise.enable = true;
  environment.systemPackages = with pkgs; [ waybar fuzzel mako swaybg swaylock sway-unwrapped ];
  fonts.packages = with pkgs; [ lexend nerd-fonts.symbols-only noto-fonts-cjk-serif ];
}
```

Elsewhere, the packages have the same names. `sway` brings `swaymsg`, and `swaybg` draws the wallpaper. Install
swaylock from your distribution and not from Nix, or it cannot check your password.

## Poise

`~/.config/poise/config`:

```
set $mod Mod4

output * bg ~/Pictures/great-wave.jpg fill
exec waybar
exec mako

gaps inner 14
corner_radius 14
# A blur behind windows that let some of the wallpaper through
blur enable
blur_passes 4
blur_radius 8
font Lexend 10

client.focused          #7e9cd8 #1f1f28 #dcd7ba #7e9cd8 #7e9cd8
client.focused_inactive #54546d #1f1f28 #727169 #54546d #54546d
client.unfocused        #54546d #1f1f28 #727169 #54546d #54546d
client.urgent           #e82424 #1f1f28 #dcd7ba #e82424 #e82424

# Tabs and title bars like the parts of the bar
layer_effects "tab-strip" {
    liquid_glass enable
    liquid_glass_fill_color #1f1f28
    liquid_glass_fill_alpha 0.97
}
poise_style title "font Lexend; font_size 13; font_weight 400 500; radius 17; padding 14; line none; text #a6a69c"
poise_style title.current "fill #2a2a37; text #dcd7ba; radius 99"
poise_style title.focused "fill #7e9cd8; text #16161d; radius 99"
poise_style * "text #dcd7ba; text_soft #a6a69c; fill #1f1f28; danger #e82424; font Lexend"

# A blur behind the launcher and the notifications
layer_effects "launcher" "blur enable; corner_radius 18"
layer_effects "notifications" "blur enable; corner_radius 14"

bindsym $mod+Return exec foot
bindsym $mod+d exec fuzzel
bindsym $mod+n exec makoctl dismiss
bindsym $mod+Ctrl+l exec swaylock -c 1f1f28
bindsym $mod+q kill
bindsym $mod+o poise_overview
bindsym $mod+space floating toggle
bindsym $mod+w layout toggle tabbed split
floating_modifier $mod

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

bindsym --locked XF86AudioRaiseVolume exec wpctl set-volume @DEFAULT_AUDIO_SINK@ 5%+
bindsym --locked XF86AudioLowerVolume exec wpctl set-volume @DEFAULT_AUDIO_SINK@ 5%-
bindsym --locked XF86AudioMute exec wpctl set-mute @DEFAULT_AUDIO_SINK@ toggle
```

A bar with the class `focused` on its workspace button, a tab with the focus and the ring around a window have one
colour, `#7e9cd8`. Change it in all four files for a theme of your own.

## Waybar

`~/.config/waybar/config.jsonc`:

```jsonc
{
  "layer": "top",
  "height": 34,
  "margin": "14 14 0 14",
  "modules-left": ["sway/workspaces", "mpris"],
  "modules-center": ["clock"],
  "modules-right": ["tray", "sway/mode", "network", "wireplumber", "battery"],
  "sway/workspaces": {
    "format": "{icon}",
    "format-icons": { "1": "一", "2": "二", "3": "三", "4": "四", "5": "五", "default": "・" },
    "persistent-workspaces": { "1": [], "2": [], "3": [], "4": [] }
  },
  "mpris": {
    "format": "󰎇  {title}",
    "format-paused": "󰏤  {title}",
    "max-length": 40
  },
  "clock": { "format": "{:%a %d %b   %H:%M}", "tooltip-format": "{calendar}" },
  "network": {
    "format-wifi": "󰖩  {essid}",
    "format-ethernet": "󰈀",
    "format-disconnected": ""
  },
  "wireplumber": { "format": "󰕾  {volume}%", "format-muted": "󰝟", "on-click": "wpctl set-mute @DEFAULT_AUDIO_SINK@ toggle" },
  "battery": { "format": "󰁹  {capacity}%", "format-charging": "󰂄  {capacity}%" }
}
```

`~/.config/waybar/style.css`:

```css
* {
  font-family: Lexend, "Symbols Nerd Font";
  font-size: 13px;
  border: none;
  min-height: 0;
}
window#waybar { background: transparent; color: #dcd7ba; }

#workspaces, #mpris, #clock, .modules-right {
  background: #1f1f28;
  border-radius: 17px;
}
#workspaces { padding: 4px; }
#workspaces button {
  color: #a6a69c;
  padding: 0 9px;
  border-radius: 13px;
}
#workspaces button label { font: 900 15px "Noto Serif CJK JP"; }
#workspaces button:hover { background: #2a2a37; box-shadow: none; text-shadow: none; }
#workspaces button.focused { background: #7e9cd8; color: #16161d; }
#workspaces button.urgent { background: #e82424; color: #dcd7ba; }
#mpris { margin-left: 10px; padding: 0 16px; color: #e6c384; }
#clock { padding: 0 18px; }
.modules-right { padding: 0 6px; }
#tray, #mode, #network, #wireplumber, #battery { padding: 0 10px; }
#mode { color: #ffa066; }

tooltip { background: #1f1f28; border: 1px solid #54546d; border-radius: 12px; }
tooltip label { color: #dcd7ba; }
```

The parts of this bar are opaque, which reads best on a light wallpaper. For parts that show a blur of what is behind
them, add `layer_effects "waybar" "blur enable"` to the config of Poise and give them a background such as
`rgba(31, 31, 40, 0.8)`. The gaps between them stay clear.

## fuzzel and mako

`~/.config/fuzzel/fuzzel.ini`:

```ini
font=Lexend:size=11
icon-theme=Papirus-Dark
prompt="› "
lines=6
width=34
horizontal-pad=22
vertical-pad=18
inner-pad=12
line-height=26

[colors]
background=1f1f28dc
text=dcd7baff
prompt=7e9cd8ff
input=dcd7baff
match=e6c384ff
selection=2d4f67ff
selection-text=dcd7baff
selection-match=e6c384ff
border=54546dff

[border]
width=1
radius=18
```

`~/.config/mako/config`:

```ini
font=Lexend 10
background-color=#1f1f28dc
text-color=#dcd7ba
border-color=#54546d
border-size=1
border-radius=14
padding=14,18
margin=14
width=340
default-timeout=6000

[urgency=critical]
border-color=#e82424
default-timeout=0
```

## What does not work

- **Waybar's `hyprland/*`, `niri/*` and `river/*` modules** ask those compositors. Use the `sway/*` ones.
- **A blur that the config does not ask for.** Poise blurs behind such a program only when `layer_effects` names it. The
  surface of Waybar is called `waybar`, that of fuzzel `launcher` and that of mako `notifications`.
