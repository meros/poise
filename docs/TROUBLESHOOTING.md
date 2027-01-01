# Troubleshooting

How to get out of a frozen or black screen, where the logs are, what usually causes common problems,
and how to report one.

- [Ways out](#ways-out)
- [Logs](#logs)
- [Common problems](#common-problems)
- [Report a problem](#report-a-problem)

## Ways out

| Situation | What to do |
| --- | --- |
| The screen is frozen | Wait 20 seconds. `poise-host` restarts a Poise that does not answer, and your apps stay open |
| It stays frozen | **Ctrl+Alt+Shift+Escape** ends Poise, with any config, but not while the screen is locked. Your apps close |
| The keyboard does nothing | **Ctrl+Alt+F2** opens a text console, also while locked. Log in and run `pkill -TERM poise-host` |
| Black picture after `hdr on` | Press Ctrl+Alt+F3, which turns HDR off, then follow [these steps](HARDWARE.md#if-the-picture-is-black) |
| Something is drawn wrong | `touch ~/.config/poise/no-vulkan`, then `poise-host ctl switch`. OpenGL ES then draws instead of Vulkan: see [Choose the renderer](HARDWARE.md#choose-the-renderer) |
| Black screen after login | On a console: `touch ~/.config/poise/no-vulkan`, then log in again |
| A new build is worse than the old | `poise-host ctl back`, or the same [from a console](#poise-host-from-another-console) |
| You cannot log in to Poise | On a console: `touch ~/.config/poise/no-host`, then log in again. Poise then runs without `poise-host` |
| None of this helps | Choose another session in the login screen |

Poise itself reads both key combinations, so they work only while it still answers. If neither does and
`poise-host` has not helped after 20 seconds, log in from another computer with ssh and run
`pkill -TERM poise-host`, or hold the power button.

If `~/.config/poise` does not exist, create it first with `mkdir -p ~/.config/poise`.

Don't run `pkill poise`: asking Poise to stop ends the session. To try out a crash, take `poise_pid`
from `poise-host ctl status` and `kill -9` that process.

### `poise-host` from another console

On another console, `ctl` does not know which session you mean. Find its socket and name it before
the word `ctl`:

```sh
ls $XDG_RUNTIME_DIR/*.host
poise-host --admin-socket $XDG_RUNTIME_DIR/wayland-1.host ctl status
```

## Logs

| Where | What it holds |
| --- | --- |
| `journalctl -t poise -b` | Poise's log since the computer started. Add `-f` to follow it |
| `~/.local/state/poise/poise.<date>.log` | The same log in files, for the last 7 days |
| `~/.local/state/poise/crash-*.log` | One file for each crash inside Poise, with the place in the code |
| `journalctl -b \| grep poise-host` | `poise-host` and `poise-session`, if the login screen sends its output to the journal |
| `poise-host ctl status` | Which build runs, since when, and how the last switch went |
| `poisectl debug dump` | The current state of screens, frames, planes, windows and settings |

For more detail, set `POISE_LOG` before Poise starts, for example `POISE_LOG=debug,smithay=info`.

## Common problems

**A setting does nothing.** Mistakes show in a box at the top of the screen, with the file and line.
A sway setting that has no effect in Poise is only logged; `poise --check-config` names each kind.
[SETTINGS.md](SETTINGS.md) says what each setting does.

**Poise starts with the wrong keys or no wallpaper.** It could not read the config file and used
its defaults. The box at the top of the screen says why. Fix the file, then run `poisectl reload`.

**One app stands still and all others work.** Before you restart it, save what it waits for:

```sh
journalctl -t poise -b | grep "a window in sight stands still"
poisectl debug dump >dump.json
```

Under `frame_waits` the dump has a line for each window. `waits_for_callback_ms` is how long Poise has not let it
draw, and `waits_for_graphics_ms` how long its last picture has waited for the app's own graphics work.
`waits_for_old_buffer_ms` is how long Poise has kept a buffer that the app has replaced: some apps draw no more until
it is back. For a window in sight (`in_sight_ms`), all three are normally missing or a few milliseconds. When they are
missing and `last_commit_ms_ago` grows, the app has stopped by itself. Of the buffers in `buffers_lent`, those in
`buffers_kept` belong to pictures that Poise still shows or fades out; a screen holds the others.

**Everything stood still for a while, or Poise started again by itself.** The log says who waited, and
for what:

```sh
journalctl -b | grep -E "stood still|has said nothing|does not answer"
```

`the host stood still` is about `poise-host`, `Poise stood still` about Poise. Before the host restarts
Poise it logs where Poise was, how much of it was in swap, and how loaded the computer was.

**HDR is off after a restart of Poise.** After a crash it may be the reason, so it stays off until you
reload the config or turn it on.

**A screen stays dark.** Poise drives one graphics card, and the log names the screens it leaves
out. Otherwise, look for the screen in `poisectl debug dump`.

**A screen has a lower resolution than it can do.** The cable, dock or adapter failed with the higher one,
or the graphics card refused it: the log says `trying a lower mode`. Try another cable or port. After a
failed cable, Poise tries the higher one again when you plug the screen in again.

**The colours change, or the screen flickers, when a video starts or another window moves over it.** The
graphics card may show the video in a layer of its own, and some cards draw that differently. Turn it off
with `output * overlays off` in the config, or try it at once with `swaymsg 'output * overlays off'`. If it
helps, please [report it](#report-a-problem) with the name of your graphics card.

**An app closes with all its windows.** If Poise disconnected it for a protocol or buffer error, the
log has a line with the app and the reason:

```sh
journalctl -t poise -b | grep "disconnected "
```

Without that line, the app ended by itself.

**X11 apps do not start.** `poisectl poise_xwayland` shows which display they get and whether
xwayland-satellite runs. `xwayland disable` in the config turns X11 off.

**An X11 app is tiny on a dense screen.** The app does not know the scale of the screen. Poise finds
this out for Windows programs in Wine and Proton. For another app, start it with
`POISE_X11_ENLARGE=1`: Poise then enlarges its windows, and their text is a little soft. In Steam,
the launch options are `POISE_X11_ENLARGE=1 %command%`. `0` keeps an app as it is. A Wine prefix with
a DPI of its own, set in `winecfg`, is left alone and stays sharp.

**Apps started from Poise use the wrong graphics library.** Poise removes its own library paths from
their environment. Check with `env | grep LD_LIBRARY_PATH` in a terminal.

**An app needs a password, but no dialog shows.** You need a polkit agent. Start one with an `exec`
line or a systemd user service.

## Report a problem

```sh
poisectl report                       # the last hours
poisectl report "yesterday 18:00"     # around an earlier time
```

This collects logs, crash reports and facts about the computer in one file, and prints its name.
Nothing is sent anywhere. The file holds window titles and app names, so look through it before you
give it to anybody; `ABOUT.txt` inside says what is where.

Add what you did, what you saw, on which screen, and when. Then
[open an issue](https://github.com/meros/poise/issues/new). For a security problem, such as a way past the lock screen,
follow [SECURITY.md](../SECURITY.md) and do not post it in public.
