# Run tested commits of main on your own computer

Developer tools that put a tested commit of `main` on the developer's own computer. Users do not need them:
install Poise with the NixOS module or `nix profile`, as [INSTALL.md](../../docs/INSTALL.md) says.

| Script | What it does |
| --- | --- |
| `live.sh COMMIT` | Installs one commit and moves the running session to it. Your apps stay open |
| `live.sh --ask COMMIT` | Says whether that commit may be installed, and changes nothing |
| `live.sh --stage COMMIT` | Does the slow part ahead of time: the tests and the package. Installs nothing |
| `auto-live.sh` | Looks once for a newer commit that has passed, and installs it at a good moment. For a timer |

A commit has passed when the workflows Checks and Main are green for it on GitHub, and `dev/gate.sh --here` has run
the tests that need a graphics card on this computer.

## What they need

- A checkout with its branch `main` checked out, whose remote `origin` is the repository.
- Poise in your Nix profile, added from that checkout (`nix profile add .`), and a session under `poise-host`.
- `gh`, logged in, and `jq`. `auto-live.sh` also uses `pw-dump`, `notify-send` and `systemd-ac-power`.

Settings are shell variables in the environment or in `~/.config/poise/dev-live.conf`. All are optional:

| Variable | Default | Meaning |
| --- | --- | --- |
| `POISE_LIVE_FROM` | empty: build it here | A Nix store to copy the package from, such as `ssh://builder`. Signatures are not checked, so name only a computer of your own |
| `POISE_LIVE_WAIT` | `3000` | How many seconds `live.sh` waits for you to unlock the screen |
| `POISE_LIVE_TURN` | `180` | How many seconds it waits for another installer that switches at that moment |
| `POISE_LIVE_STALL` | `120` | After how many seconds without progress it stops a copy. A slow copy may go on |
| `POISE_LIVE_HOURS` | `0`: each commit | How many whole hours `auto-live.sh` prepares no newer commit after it has prepared one |
| `POISE_GATE_DIR` | `.claude/worktrees/gate` in the checkout | Where `dev/gate.sh` runs the tests |

To have your own server build the package after each merge, give it a GitHub runner and set the repository variable
`HOME_RUNNER` to the runner's labels, for example `["self-hosted", "nix"]`. Without the variable, that job is
skipped.

## What they change

- `main` in the checkout moves forward to the commit.
- Poise in your Nix profile is upgraded, and the session switches to it as with `poise-host ctl switch`. It does not
  switch when it runs the same package already, for example after a change to the documentation.
- Notes go to `.git/poise-*` in the checkout and to `~/.local/state/poise/auto-live/`.

`auto-live.sh` runs the tests also behind the lock screen, but not on battery. It installs only while the screen is
unlocked and no app shares or records it, because [a switch ends that](../../docs/LIVE_SWITCH.md#what-survives). It
also waits while NixOS switches to a new system, for half a minute after that or after the unlock, and for up to
ten minutes while the computer is short of memory, because the screen would freeze for seconds.

A commit that is ready stays ready while a newer one is prepared, and an unlock installs the newest ready one. The
preparation of the newer one stops for that, and starts again afterwards. A commit that fails is left alone until
`main` moves, and a notification says so. After a failed switch `poise-host` brings the old build back, and the
profile goes back too.

The tests, and a build, take the computer for minutes. With `POISE_LIVE_HOURS=12` that happens about twice a day:
after one commit is prepared, no newer one is for 12 hours. Keep the timer at a few minutes all the same, because
what is ready is still installed at the first good moment. After a commit that failed, the next one waits an hour at
most.

For a fix that you need sooner, `auto-live.sh --now COMMIT` leaves a mark: once that commit, or a later one, has
passed on GitHub, the newest that has passed is prepared, whatever the clock says. Without `COMMIT` that is the
newest one that has passed at the next look.

The package is built on this computer only when `POISE_LIVE_FROM` cannot be reached or does not have it. When a copy
fails twice, nothing is built, and the next look tries again.

While `live.sh` switches, it holds `flock` on `$XDG_RUNTIME_DIR/desktop-switch.lock`. Another program that restarts
a part of the desktop, such as Posture's installer, can take the same lock, so that the two never do it at once.

## Run it on a timer

Nothing here installs a timer. With these two files in `~/.config/systemd/user/`, and the path of your checkout in
place of `%h/poise`, `systemctl --user enable --now poise-auto-live.timer` starts one:

```ini
# poise-auto-live.service
[Service]
Type=oneshot
ExecStart=%h/poise/dev/live/auto-live.sh
```

```ini
# poise-auto-live.timer
[Timer]
OnStartupSec=5min
OnUnitInactiveSec=5min

[Install]
WantedBy=timers.target
```

The service needs `git`, `nix`, `gh`, `jq` and the other programs in its `PATH`.

## Stop it

| To | Do |
| --- | --- |
| Stop the updates | `touch ~/.config/poise/no-auto-live`. `no-host` stops them too |
| Remove the timer | `systemctl --user disable --now poise-auto-live.timer`, and delete the two files |
| See what it does | `journalctl --user -u poise-auto-live` |
| Go back to the build before | `poise-host ctl back`, and `nix profile rollback` for the next login |
| Get a commit without the wait of `POISE_LIVE_HOURS` | `dev/live/auto-live.sh --now <commit>` |
| Try a commit again | `dev/live/auto-live.sh --again <commit>` |

A build that you left with `poise-host ctl back` does not return by itself; the next commit is installed as usual.
The timer also stands still while you try a build with `poise-host ctl switch -- <poise>`, or when the profile holds
a commit that is not on `main`.
