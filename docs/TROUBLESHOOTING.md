# When something goes wrong

- [Ways out](#ways-out)
- [What happened? Logs](#what-happened-logs)
- [Common problems](#common-problems)
- [Report a problem](#report-a-problem)

## Ways out

Try them in this order.

| Situation | Do |
| --- | --- |
| The screen stands still | Wait 20 seconds. `poise-host` starts a Poise that does not answer again, and your apps stay |
| It still stands still | **Ctrl+Alt+Shift+Escape** ends Poise. It works with any config, but not while the screen is locked. Your apps close |
| The keyboard does nothing | **Ctrl+Alt+F2** opens a text console, also while locked. Log in there and run `pkill -TERM poise-host` |
| The picture is black after `hdr on` | Ctrl+Alt+F3: Poise turns HDR off before the console shows. Then see [HDR](HARDWARE.md#hdr) |
| Something is drawn wrong | `touch ~/.config/poise/no-vulkan`, then `poise-host ctl switch`: GLES draws instead of Vulkan. See [VULKAN.md](VULKAN.md#choose-gles) |
| A new build is worse than the old | `poise-host ctl back`. From a console: see [below](#poise-host-from-another-console) |
| You cannot log in to Poise | On a console: `touch ~/.config/poise/no-host`, and log in again. Then Poise runs without `poise-host` |
| The screen stays black after a login | On a console: `touch ~/.config/poise/no-vulkan`, and log in again. Then GLES draws |
| Still not | Choose another session in the login screen |

If `~/.config/poise` does not exist, make it first: `mkdir -p ~/.config/poise`.

Do not run `pkill poise`: a Poise that is asked to stop ends the session. To test a crash, take
`poise_pid` from `poise-host ctl status` and `kill -9` it.

## What happened? Logs

| Where | What |
| --- | --- |
| `journalctl -t poise -b` | Poise, since the computer started. `-f` follows it |
| `~/.local/state/poise/poise.<date>.log` | The same in files, the last 7 days |
| `~/.local/state/poise/crash-*.log` | One file for each crash inside Poise, with where it happened |
| `journalctl -b \| grep poise-host` | `poise-host` and `poise-session`, when the login screen sends its output to the journal |
| `poise-host ctl status` | What runs, since when, and how the last switch went |
| `poisectl debug dump` | Screens, frames, planes, windows and settings, right now |

For more detail, set `POISE_LOG` before Poise starts: `POISE_LOG=debug,smithay=info`.

## Common problems

**A setting does nothing.** A mistake shows at the top of the screen, with the file and the line. A
line of sway's that has no effect here is only in the log: `poise --check-config` names them all. The [settings page](SETTINGS.md) says what works.

**Poise starts with the wrong keys, or no wallpaper.** The config could not be read, and Poise took its
defaults. The box at the top of the screen says why. Correct it, then `poisectl reload`.

**A screen stays dark.** Poise drives one graphics card. The log names the screens that it leaves
out. Otherwise look at the output in `poisectl debug dump`.

**An app closes with all its windows.** If Poise disconnected it for a protocol or buffer error, the
log has one line with the app and the reason: `journalctl -t poise -b | grep "disconnected "`.
Without such a line the app went by itself.

**X11 apps do not start.** `poisectl poise_xwayland` says which display they get and if
xwayland-satellite runs. `xwayland disable` in the config turns X11 off.

**Apps started from Poise use another graphics library than before.** They should not: Poise takes
its own library paths out of their environment. Check with `env | grep LD_LIBRARY_PATH` in a
terminal.

**An app asks for a password and nothing shows.** The polkit agent is your own to start, with an
`exec` line or a systemd user service.

### `poise-host` from another console

There `ctl` does not know which session you mean. Name its socket, before the word `ctl`:

```sh
ls $XDG_RUNTIME_DIR/*.host
poise-host --admin-socket $XDG_RUNTIME_DIR/wayland-1.host ctl status
```

## Report a problem

```sh
poisectl report
```

It puts the logs of the last hours, crash reports and facts about the computer into one file and
prints its name. For an earlier time: `poisectl report "yesterday 18:00"`. The file stays on your
computer and is sent to nobody. It holds window titles and app names: look through it before you give
it to anybody. `ABOUT.txt` in it says what is where. Add what you did, what you saw, on which screen,
and the time.

There is no issue list yet, and no support is promised: see
[SCOPE.md](SCOPE.md#if-something-breaks), which also says how to report a security problem.
