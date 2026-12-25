# What Poise is for, and what it is not

Poise is made for its author's own computer and shared as it is. It gets about two hours a week for
other people's questions, so this page says no in advance.

**It is for** people who use sway, like its keys and its config, and want new versions without a
log-out, a calm look, and an overview. NixOS first, because that is what it is tested on.

**It will not become or get:**

- A full desktop with panels, a launcher, a lock screen or a settings program. Use the ones you like;
  [Posture](https://github.com/meros/posture) is made to go with it.
- An installer, or packages for each distribution. If you make one, you maintain it.
- Plugins.
- Config formats beside sway's and the TOML file.
- An X11 session. X11 apps run through xwayland-satellite.
- Support for NVIDIA as a promise. It may work; nobody has tried.
- Behaviour that differs from sway in what a sway config already says.

## If something breaks

[TROUBLESHOOTING.md](TROUBLESHOOTING.md) has the ways out of a frozen screen and what the logs say.

There is no issue list and no chat. Pull requests may stay unanswered; a fork is always fine. This
can change when more people use Poise.

**A security problem**, such as a way past the lock screen: report it with "Report a vulnerability"
under [Security](https://github.com/meros/poise/security), not in public. Those come first, but
without a promised time.
