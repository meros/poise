# Private windows

A private window is on your screen as always, and never in a screen share. For chats, notes and
password managers:

```
for_window [app_id="org.keepassxc.KeePassXC"] poise_private on
bindsym $mod+Shift+p poise_private toggle
```

`poise_private on|always|off|toggle` is a command for one window: in a rule, on a key, or from a
terminal with `swaymsg '[app_id="..."] poise_private on'`. A dialog of a private window is private
too. `swaymsg -t get_tree` says `"poise_private": "on"` or `"always"` on the window.

| | `on` | `always` |
|---|---|---|
| A shared or recorded screen | Covered | Covered |
| Sharing that window alone | Refused | Refused |
| Your screenshots | Shown | Covered |
| Live pictures in your own panels | Shown | Refused. Shown when Poise draws them ([window views](ENGINE_AND_SHELL.md#windows-in-a-panel)), as on the screen itself |
| Pictures for AI agents | Refused | Refused |

## What a share shows

- The window is a plain grey area, with its place, its shape and its shadow. This holds while it
  opens, closes, slides, or stands small in the overview.
- Its menus are plain areas too. Its title, the menu of an input method that types into it, and what
  you drag out of it are left out.
- In a [pin](PINS.md) it is covered too, and so is its name there.
- Glass and blur of other windows show the grey area, not the window.
- A panel that may hold a picture of it (a window switcher, a pinned window, a screenshot you are
  marking up) is left out of the share, see below.

## The threat

Somebody sees your screen because you share it, and a window you forgot is on it. The rule is
against that mistake. It is not against programs on your computer: one that runs outside of a sandbox
can ask for pictures as your screenshot tool does. Sandboxed programs (Flatpak) reach the screen only
through the portal.

## How each way out is closed

| Way out | What happens |
|---|---|
| The portal (browsers, Teams, OBS; a Flatpak app's screenshot too) | Always a share, from the first picture. Poise knows the portal by its program, `xdg-desktop-portal-*` |
| `wlr-screencopy` | `copy_with_damage` is a share. So is the second picture of a screen on one connection |
| `ext-image-copy-capture` of a screen | The second picture of a screen on one connection is a share |
| `ext-image-copy-capture` of a window | The portal gets none. A program that draws a panel gets live pictures. Any other gets one, as a screenshot |
| AI agents | `capture_window` is refused |
| The lock | As before: every picture is black |

The protocols do not say why a program wants a picture. A screenshot tool and a recorder begin with
the same request, so Poise goes by who asks and how often. What it cannot find out about, it takes for
a share.

**Panels.** A program with a layer surface (a bar, a switcher) draws for your eyes, so it gets live
pictures of windows. But what it draws is on the screen, and the screen may be shared. So once a
program has a picture of a private window, its layer surfaces are left out of shares, and what is
behind them shows. They are back when the window is private no more, by a command or because it
closed. A panel that lets Poise draw the window has no picture of it, so it stays in the share, and
the window in it is covered like the window itself. Panels that never show pictures of windows can stay in:

```
poise_private_layer <namespace> off|on|auto
```

`off`: always in the share, such as a bar. Its menus still follow the rule above, as they may hold a
picture. `on`: never in it, such as notifications that show what is in a chat. `auto`, the default,
is the rule above. It is a command and a setting.

## What it cannot promise

- **A recorder that reads the screen without the portal** (`wf-recorder --no-damage`, some OBS
  plugins) can get one picture with the window in it, its first. `always` closes that.
- **What other programs say about the window:** a notification, a title in a bar, a taskbar. See
  `poise_private_layer`.
- **That a window is there,** its size, and that something in it changed.
- **A picture that has already left** when you make a window private.
- **A second camera,** or an HDMI splitter.
- **After a live switch** Poise does not know who had which picture. Panels that were open then are
  left out of shares while a window is private, unless `poise_private_layer` says `off`.

## Why these choices

- **The name.** niri says `block-out-from`, Hyprland `no_screen_share`. Sway has neither, so by our
  [rule for names](SWAY_PARITY.md#two-rules) it starts with `poise_`.
- **Two levels.** niri has them too. A screenshot is something you do on purpose and see before you
  send it. Black boxes in it would mostly annoy, so it needs `always`.
- **Refusing a private window alone.** Others share a black window, and you find out from the people
  watching. To share it on purpose, turn it off first: `poise_private off`.
- **Left out or covered.** A window is covered, so that people see why there is a hole. A panel is
  left out, because its surface often fills the screen and is mostly see-through.
- **Cost.** Without a private window or a `poise_private_layer`, a share takes the same path as
  before, and nothing is done for the screen.
