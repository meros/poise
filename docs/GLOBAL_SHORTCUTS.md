# Shortcuts of apps

An app can have keys that work while you use another one, such as push-to-talk in a voice chat during a
game. This page shows how to allow them, change them and take them back, and how to set this up on a
system without the NixOS module.

For a shortcut that you make yourself, a [`bindsym`](SETTINGS.md) is enough.

## Allow an app

Set the shortcut in the app. The first time, Poise asks in the middle of the screen: which app, what
the shortcut does, and which keys the app would like.

| Key | What it does |
| --- | --- |
| Enter | Allows them |
| Escape | Allows none |
| Any other keys, such as F9 or Ctrl+Shift+M | Become the keys of the shortcut |
| Up, Down | Choose which shortcut, when the app wants more than one |

You can click the buttons too. The question has to be on the screen for half a second before an answer
counts, so the Enter of a sentence you were writing allows nothing. Your own bindings still work while
it is shown.

Poise remembers the answer and does not ask again, until the app wants something else.

## Which keys an app can have

- **Your config comes first.** The question says when keys are taken by your config or by another app.
  If you bind them later, the app loses them, and gets them back when you remove the binding.
- **Most keys need Ctrl, Alt or Super.** Alone work F1 to F35, the media keys, Pause, Scroll Lock,
  Print, Menu and Insert.
- The keys do not reach the window that you use.

The app hears nothing while the screen is locked, or while a window has all shortcuts for itself, such as
a remote desktop.

## See and take back

```sh
poisectl shortcuts                          # what each app may hear
poisectl poise_forget_shortcuts <app>       # take it back from one, by the name in that list
poisectl poise_forget_shortcuts all
```

A running app loses its shortcuts at once. To choose other keys, take the shortcuts back and set them in
the app again.

## Set it up

The app has to support the desktop portal's global shortcuts. An older app that reads the keyboard through
X11 hears only what is typed into X11 windows.

On NixOS, Poise's module sets up the rest, and on another Linux with Nix [the steps for a
login](INSTALL.md#without-nixos) do. Elsewhere you need `xdg-desktop-portal`, and three files where it and
D-Bus find them. `just install` puts them in `share/`, below its prefix. Copy `poise.portal` from there to
`/usr/share/xdg-desktop-portal/portals/`: the portal looks for it nowhere else.

| File | What it says |
| --- | --- |
| `xdg-desktop-portal/portals/poise.portal` | That `poise-portal` does global shortcuts |
| `xdg-desktop-portal/poise-portals.conf` | To use it in Poise |
| `dbus-1/services/org.freedesktop.impl.portal.desktop.poise.service` | How D-Bus starts it |

If you have a `poise-portals.conf` of your own in `~/.config/xdg-desktop-portal/`, that one counts. Add this
line to it:

```ini
org.freedesktop.impl.portal.GlobalShortcuts=poise
```

After the first installation, log out and in, or restart the portal:

```sh
systemctl --user restart xdg-desktop-portal
```

To check the result, this prints a line for `org.freedesktop.portal.GlobalShortcuts`:

```sh
busctl --user introspect org.freedesktop.portal.Desktop /org/freedesktop/portal/desktop | grep GlobalShortcuts
```

### When an app gets no shortcuts

- **No question comes.** The portal has to know which app it is. It knows Flatpak apps, apps that say it
  themselves, and apps that a launcher started in a systemd scope of their own. An app started from a
  terminal can be unknown, and then the portal refuses it.
- **The app had them before.** `poisectl shortcuts` shows whether Poise still allows them, and
  `journalctl --user -b | grep poise-portal` what the portal program says.

## How far to trust the name

The name of a Flatpak app comes from the sandbox. Any other program can call itself what it likes, so it
could use what you allowed to another app. Such a program can already read your files. What the question
protects against is an app that listens without you knowing.
