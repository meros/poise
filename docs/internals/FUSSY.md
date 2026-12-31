# fussy, the awkward app

Many things that a compositor or a shell must handle are used only by a certain game, a VPN, a drawing tablet
or a portal. `fussy` acts as those apps do: it does one such thing at a time, and says what came back. It
runs on any Wayland compositor and beside any desktop shell.

It does not check rules one by one. [WLCS](https://github.com/canonical/wlcs) does that from inside a
compositor. `fussy` is for trying by hand in a real session, for D-Bus, and for protocols that WLCS lacks.

## Use it

```sh
nix run github:meros/poise#fussy          # or, in the checkout: cargo run --bin fussy
```

This opens the window. Type to search, choose a case and press Enter. The right side says what to do and what
should happen, and then shows each message that was sent and that came. "Not offered" means that the
compositor, or the session bus, lacks what the case needs.

By command it runs the same cases:

```sh
fussy list                                       # the cases, and whether each can run here
fussy run popup-grab --wait 60                   # one of them, with a minute for you to click
fussy run windows input                          # whole groups
fussy run all --json > here.json                 # everything that happened, for a program
fussy compare here.json there.json               # what differs between two compositors
```

| Exit code | Meaning |
| --- | --- |
| 0 | Passed. With several cases: none failed or needs a person, and at least one passed |
| 1 | One failed. For `compare`: something differs |
| 2 | The command was wrong |
| 3 | None failed, and one needs a person |
| 4 | Nothing that was asked for is offered here |

### In your own session

It is safe to click around. A case that changes something outside of its windows says so before it starts, undoes
it by itself after a limit, and is left out of `all` and of "Run all shown". Nothing goes over the network, and
nothing needs root.

`lock` locks the screen, so it has three ways out: any key or click, a limit of ten seconds, and another
process that unlocks when `fussy` dies. `output-power` makes the screen dark for three seconds, and the same
process guards that.

`--test-session` says that nobody uses the session. `fussy` then moves the pointer and types by itself, and
`all` has every case. Do not use it in your own session.

## Play a service of the system

Some cases are about Wi-Fi passwords, Bluetooth headphones, an empty battery, a program that wants an
administrator, or sleep. `fussy` plays NetworkManager, BlueZ, UPower, polkit and logind for them, on a system bus
that it has made. They never touch the real one, and are "Not offered" anywhere else.

```sh
fussy session -- sway --config test.conf         # a compositor, on a session bus and a system bus of its own
fussy run wifi-password --wait 60                # in a terminal there
```

Start the shell that you want to try in there too. A service is only there while its case runs. A program that
stops without its service is started while the case waits for it, and `--limit 30` makes that half a minute.

Type anything where a password is asked for, but not your own. `fussy` does not write down what it gets.

`fussy session` gives a program other buses and nothing more. A shell may reach the computer in other ways: by
a socket in `/run`, as a fingerprint or face service has, or by files in `/sys`. Some shells only trust services
that run as root. A box solves both, since `/run` is empty in it and you are its root:

```sh
bwrap --dev-bind / / --tmpfs /run --ro-bind "$(realpath /run/current-system)" /run/current-system \
  --unshare-user --uid 0 --gid 0 --unshare-pid --proc /proc --setenv XDG_RUNTIME_DIR /run \
  fussy session -- ...
```

The line with `/run/current-system` is for NixOS.

## Compare Poise with sway

```sh
dev/run-fussy.sh                 # all cases
dev/run-fussy.sh popup-grab
```

It runs the cases on a Poise and on a sway that nobody sees, each with a runtime folder of its own, and says what
differs. A fault becomes an issue with the name of the case. A difference on purpose goes to
[SWAY_PARITY.md](../SWAY_PARITY.md).

In the harness, `poise-harness/tests/fussy_cases.rs` runs every case that needs no person. A new case needs a
line there, or a reason why not, and a test says so.

## Write a case

A case is one file in `fussy/src/cases/`, named twice in `fussy/src/cases.rs`. It has a `CASE` with what it needs,
what to do and what should happen, and a function that acts. Start from one that is close:

- `fussy/src/cases/pointer_lock.rs`: something a person does with the mouse.
- `fussy/src/cases/popup_grab.rs`: two apps, and popups.
- `fussy/src/cases/cursor_shapes.rs`: something that only an eye can judge.
- `fussy/src/cases/notify_actions.rs`: D-Bus.

The function gets a `Stage` (`fussy/src/stage.rs`):

- `app` opens a connection, `window` a window. `s[app].call(object, "request", args)` sends any request by its
  name, and `s[app].of(object, "event")` has the events that came. There is no toolkit in between.
- `expect` is for what the compositor has to do by itself, `check` for what is so already, and `note` for what is
  worth knowing but neither right nor wrong. Each becomes a line for the reader, so write it as a fact: "The
  pointer is held".
- `person` is for what somebody does. It takes the sentence that asks for it, and a function that does the same
  with the pointer of a test session. `by_person` is for what only a person can do.
- `tiles` puts coloured boxes in a window, to click or to aim at. `judge` asks whether it looks right, with a "Yes"
  and a "No" in the window. In a test session nobody looks, and that becomes a note.
- `looks` is for places in a window that have a known colour. In a test session `fussy` takes a picture of the
  screen and compares them. Otherwise it asks, with the "Yes" and the "No" in a window of their own.
- `judge_desktop` asks whether the shell looks right, for a case without a window.
- `bus` is the session bus: `call`, `listen` for signals, and `serve` with `own` to offer something. `system_bus` is
  that of `fussy session`. `need` waits for the program of the shell that the case is about.
- `panel` makes a bar, a wallpaper or a launcher, and `draw_own` shows a picture that the case makes.

A case ends at the first thing that is not so, and its connections and windows go with it. What breaks a real
client library, such as an event for an object that the app never saw, fails every case.

The cases about D-Bus have their tests in `fussy/tests/`, against a made-up desktop that does it right and ones that
do not. A case has to tell them apart.

A protocol that is new to `fussy` needs a line in `fussy/src/protocols.rs`.

`fussy` depends on no crate of Poise but `poise-wire`, and `dev/check-crate-deps.py` checks that: it has to stay an
outsider.
