# Private windows

A private window looks normal on your own screen and never shows in a screen share. Use it for
chats, notes and password managers.

```
for_window [app_id="org.keepassxc.KeePassXC"] poise_private on
bindsym $mod+Shift+o poise_private toggle
```

`poise_private on|always|off|toggle` works in a rule, on a key, or from a terminal with
`swaymsg '[app_id="..."] poise_private on'`. Dialogs of a private window are private too. In
`swaymsg -t get_tree` the window has `"poise_private": "on"` or `"always"`.

## Two levels

| | `on` | `always` |
| --- | --- | --- |
| A shared or recorded screen | Covered | Covered |
| Sharing that window alone | Refused | Refused |
| Your screenshots | Shown | Covered |
| Live pictures that your panels take | Shown | Refused |
| Live windows that Poise draws in a panel | Shown | Shown, as on the screen itself |
| Pictures for AI agents | Refused | Refused |

A screenshot is something you take on purpose and see before you send it, so `on` leaves it alone.
`always` is for windows that should not be in one either.

## What people see in a share

- A plain grey area stands in place of the window, with its position, shape and shadow. It stays
  while the window opens, closes, slides, or is small in the overview.
- Its menus are grey areas too. Its title, the menu of an input method that types into it, and
  anything you drag out of it are left out.
- What you [type in the overview](OVERVIEW.md#type-to-filter) is left out of every share, also when no window
  is private: the field, the number of matches and the mark. A private window looks the same whether
  it matches or not, so its title cannot be guessed from what stays bright.
- In a [pin](PINS.md) it is covered too, and so is its name there.
- Glass and blur of other windows show the grey area behind them, not the window.
- A panel that may hold a picture of the window is left out of the share, as described
  [below](#panels).

Sharing a private window alone is refused, so that you notice. A black picture would leave it to the
people watching to tell you. To share it on purpose, run `poise_private off` first.

## What it protects against

The case in mind is a mistake: you share your screen, and a window you forgot is on it. It does not
protect against programs on your computer. A program outside a sandbox can ask for pictures the same
way your screenshot tool does. Sandboxed programs, such as Flatpak apps, reach the screen only
through the portal.

## How Poise recognises a share

The capture protocols do not say why a program wants a picture: a screenshot tool and a recorder
start with the same request. Poise goes by who asks and how often, and treats doubtful cases as a
share.

| Request | Treated as |
| --- | --- |
| From the portal: browsers, Teams, OBS, and screenshots by Flatpak apps | A share, from the first picture. Poise knows the portal by its program, `xdg-desktop-portal-*` |
| `wlr-screencopy` | A share when it uses `copy_with_damage`, or from the second picture of a screen on one connection |
| `ext-image-copy-capture` of a screen | A share from the second picture of a screen on one connection |
| `ext-image-copy-capture` of a window | The portal gets nothing. A program that draws a panel gets live pictures. Any other gets one picture, as a screenshot |
| `capture_window` from an AI agent | Refused |
| Anything while the session is locked | Every picture is black |

## Poise's own pictures

The overview, the pins and the row of `Alt+Tab` stay in a share. In them a private window is covered, and
its title, app and workspace are left out.

## Panels

A bar or a window switcher draws for your eyes, so it may get live pictures of private windows. But
what it draws is on the screen, and the screen may be shared. Once a program has a picture of a
private window, Poise leaves its panels out of shares and shows what is behind them. They come back
when the window closes or is made public by a command.

A panel that lets Poise draw the window ([how that works](internals/ENGINE_AND_SHELL.md)) never has
a picture of it. It stays in the share, and the window inside it is covered like any other.

You can decide for each panel, as a setting or a command:

```
poise_private_layer <namespace> off|on|auto
```

| Value | The panel |
| --- | --- |
| `auto` | Follows the rule above. The default |
| `off` | Is always in the share. For a bar that never shows pictures of windows. Its menus follow the rule above, as they may hold a picture |
| `on` | Is never in the share. For notifications that show what is in a chat |

## Limits

Poise cannot promise the following:

- **A recorder that reads the screen without the portal** (`wf-recorder --no-damage`, some OBS
  plugins) can get one picture with the window in it, its first. `always` closes that gap.
- **What other programs say about the window** is not covered: a notification, a title in a bar, a
  taskbar. Use `poise_private_layer <namespace> on` for those.
- **Moving the mark with the arrows while you type** can be noticed: the label of a workspace names the
  marked window, and no label does while the mark is on a private one.
- **That the window exists** is not hidden, nor its size, nor that something in it changed.
- **A picture that has already left** cannot be called back when you make a window private.
- **A second camera** or an HDMI splitter sees what you see.
- **After a [live switch](LIVE_SWITCH.md),** Poise does not know who had which picture. Panels that
  were open during the switch are left out of shares while a window is private, unless
  `poise_private_layer` says `off`.
