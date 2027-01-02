# Testing

This page says which tests to run for a change, how to write one, and how to run Poise without risking your
own session. `nix develop` has everything these need, and `just` lists the shortcuts.

## What to run when

| When | Command | What it does |
| --- | --- | --- |
| After an edit | `just check` | Format, the [crate rules](ENGINE_AND_SHELL.md#crates), clippy. No tests |
| While working | `cargo nextest run -p <crate> [<name>]` | The tests of one crate, or those whose name contains `<name>` |
| Before a pull request | `just pr` | `just check`, and the tests of the crates you changed. For a crate where you changed only test files, those files |
| After a change to `drm/` | `dev/run-vkms.sh` | The real screen code on [virtual screens](#virtual-screens) |
| When a change may cost something | `just baseline` | [The benchmark](PERFORMANCE.md) |
| Before a release | `just gate <commit>` | Everything, on a computer with a graphics card and KVM |

CI runs the checks of `just check`, every test and [WLCS](#wlcs) on each pull request
(`.github/workflows/checks.yml`). It compiles only what differs from `main` there (`scripts/ci-sources.sh`), and
all of Poise on `main`. After the merge the tests run again only if no pull request has passed them on exactly the
same files, and a change to documents alone runs none (`scripts/ci-tested.sh`). On `main` it also builds the
package for x86 and ARM, tries real clients against it, logs in and upgrades in virtual machines, and runs the
checks on virtual screens (`.github/workflows/main.yml`). One such run goes on at a time, and only the newest
commit waits for it, so quick merges share one.

GitHub's runners have no graphics card, so tests that need one skip themselves there. `just gate` fails when one
does. With `POISE_OLD=<an older poise>` it also tests a live switch from that build. `dev/release.sh` checks that
a commit can be released, and its first lines explain the steps around it.

### Optional: run main on your own computer

If you develop Poise and also use it, `dev/live/` can install each commit of `main` that has passed and move your
session to it. It is a developer tool, and nothing starts it by itself.
[Its README](../../dev/live/README.md) says what it needs, what it changes and how to stop it.

Give each git worktree a `target` folder of its own. With one `CARGO_TARGET_DIR` for several, cargo can mistake a
crate from another branch for a finished build, and a check passes that should fail. The dev shell shares
compiled libraries through sccache, which is safe.

`-p <crate>` and `--workspace` use the same build. Cargo alone would give the libraries other features for each
choice of crates and build them again, for minutes, so every crate has `poise-same-features` among its
dev-dependencies. `just check` fails when a change to a `Cargo.toml` breaks this, and says what to do
(`dev/check-features.py`).

[`fussy`](FUSSY.md) does by hand or by command what only a certain app does: hold the pointer, open a menu in a
menu, show a notification with buttons. Use it to try a change to a protocol in a real session, and
`dev/run-fussy.sh` to compare Poise with sway.

## The four levels

| Level | What | Run |
| --- | --- | --- |
| 1. Logic | The crates without Smithay. Random sequences of commands (`proptest`) check that the tree stays whole, tiles never overlap and the focus is on a window that exists, along with [the laws](LAYOUT_ENGINE.md#laws) | `just test-core` |
| 2. Pictures | The render graph with a renderer that only records, and pictures on Mesa's software drivers, compared with `crates/poise-shell-i3/tests/goldens/` and [between GLES and Vulkan](RENDERING.md#parity-tests) | `just test-render` |
| 3. A whole Poise | `poise-harness` starts Poise without a screen, on sockets of its own, and drives it with real Wayland clients, keys, pointer and IPC | `just test-harness` |
| 4. By hand | Poise in a window | `just nested` |

Put a test on the lowest level that can show the bug.

- **Golden pictures.** `just update-goldens` draws them again. Look at each one that changed before you commit
  it.
- **What is drawn, as text.** For each part that Poise draws beside windows (the overview, the switchers, pins,
  notices, questions), `crates/poise-shell-i3/tests/paint/` lists what is painted, from the back to the front, in
  both looks. They find a colour that is off by one step, which a picture allows as rounding. `just update-goldens`
  writes these lists too. A new part needs a line in `tests/pictures/beside_windows.rs`.
- **One program per crate.** The test files of `poise-harness` are one program, and so are those of
  `poise-render`, because linking the compositor for each file would take most of a test build. A new file needs
  a line `mod <name>;` in `tests/main.rs`, and a test fails until it is there. Run one file by its module's name:
  `cargo nextest run -p poise-harness overview::`.
- **Use nextest.** It gives every test a process of its own, and some tests set variables of their process.
- **Ignored tests** need a graphics card or an older build, draw pictures, or measure something. `dev/gate.sh`
  runs most of those that need the card.
- **Awkward apps.** `poise-harness/tests/fussy_cases.rs` runs the cases of [`fussy`](FUSSY.md).
- **What apps are told.** `poise-harness/tests/shell_messages.rs` compares every message about windows, menus and
  panels with the lists in `poise-harness/tests/told/`, and each mistake with the error that it ends in. Apps rely
  on more than the protocols promise, so explain each line that changes ([real apps](#what-real-apps-are-told)).
- **A real input method.** `poise-harness/tests/fcitx5.rs` writes Japanese and Chinese with fcitx5.
- **The conformance suite.** `dev/run-wlcs.sh` runs [WLCS](#wlcs), which others wrote to test any compositor.
- **Against sway.** `dev/run-sway-parity.sh` sends the same commands to Poise and to a real sway and compares the
  trees ([SWAY_PARITY.md](../SWAY_PARITY.md)).
- **Settings.** `crates/poise-config/tests/settings_doc.rs` compares [SETTINGS.md](../SETTINGS.md) with the parser.
  A new setting, command or default has to be on that page.

## Writing a harness test

A harness test starts a Poise, connects clients, acts, waits for a condition and checks it. Start from a file in
`crates/poise-harness/tests/` that covers something close.

### Wait for a condition

Never wait for a time. A test that waits for a condition does not fail on a busy machine.

- Use `wait_until`, `pump_until` and `wait_for_size` of the test clients, and the functions in
  `poise_harness::wait`. Their only limit is a guard against a hang: 30 s, or 60 s for IPC, times
  `POISE_TEST_TIMEOUT_SCALE`. It counts only while the test process runs.
- `pump(d)` makes at least one roundtrip for each 10 ms of `d`.
- `pump_for` and `holds_within` check that something does *not* happen. Load can make such a check weaker, never
  wrong.
- A test that depends on Poise's own timers counts in Poise's time: an IPC event stream with a `SEND_TICK` mark,
  or `HeadlessCompositor::ai_call_armed`.

`poise_test_screen_device`, `poise_test_touch` and `poise_test_pen` simulate a touchscreen and a pen; see
`tests/touch_and_pen.rs`. Only the harness can turn them on (`HeadlessConfig::test_screen_input`), and an
installed Poise refuses them.

### Draw in software

Use llvmpipe unless the test is about the GPU. This goes for scripts that take pictures too. Programs on the GPU
share [locks in its driver](RENDERING.md#known-causes), so a GPU test can stop the frames of the desktop you are
working on.

`start_with_gles` and `start_drawing_in_software_with` draw in software. `start_drawing_on_the_gpu` is for tests of
the driver, of GPU buffers and of speed.

### With screens

`poise_harness::on_card::OnCard` starts the same Poise on a fake graphics card with two screens. All of it is the
real code, from the app's socket down to the calls to the kernel; not real are the kernel, the card and the
renderer, which only notes what it was asked to draw.

- **Time is the test's.** It stands still until `stage.advance`, `refresh` or `until`. Poise then goes from one event
  to the next, so an hour takes no time, and a busy computer changes nothing. Timers of the event loop itself run
  on real time: the try of an HDR setting, and pings of apps.
- **The test has the card in hand** (`stage.card()`): what is on each screen, how often the kernel was asked, and
  what the card refuses next. `stage.plug`, `switch_away` and `switch_back` act as the cable and the other session.
- **No pixels.** `drawn` says which windows were drawn and whether one lacked its picture.

- **Drivers that refuse.** `FakeCard::with_driver` is a card with what one kind of driver is known for: little
  bandwidth (older Intel), no fences and no numbers of refreshes (NVIDIA), one layer that covers the screen (virtio).
  `FakeCard::rule` refuses what the test says. A new case goes into [QUIRKS.md](QUIRKS.md) too.

The fake answers as `poise_kms::fake::compare` has seen a real card answer. A test of a screen belongs here, unless only
a kernel can tell:

| On virtual screens | Why not on the fake card |
| --- | --- |
| What the card is asked and answers (`kms-check`) | The fake is made after it |
| A CRTC that is off, a turned screen and the ramp of the night light, as `/sys/kernel/debug` shows them | It is the kernel's own word |
| The pixels of real buffers, while a window is moved and after the dark | The fake card's renderer draws none |
| Formats and a video's colours on a layer | vkms mixes them, and its picture is compared |
| The helper that brings graphics memory back, Vulkan that fails | They need a device |
| A start, a crash and a live switch under `poise-host` | They are other processes |

### Look at pixels cheaply

A test that films a change looks at each pixel of hundreds of pictures. Use `poise_harness::frame` for that: it is
quick also in a debug build. Give a test the smallest picture that still shows the bug, and check that it does:
break the code and see the test fail. Two renderers at once hold twice the memory, so draw with one after the other.

The `just` recipes and CI set `LP_NUM_THREADS=0`: tests run beside each other, so llvmpipe draws each on the
test's own thread.

## WLCS

[WLCS](https://github.com/canonical/wlcs) is the Wayland conformance suite that comes from Mir. It tests a
compositor as an app sees it: surfaces, windows, popups, pointer, touch, the clipboard.

```sh
dev/run-wlcs.sh                        # every test
dev/run-wlcs.sh 'XdgToplevelStable*'   # some: a filter of GoogleTest
```

WLCS is a program from nixpkgs that loads a library, `crates/poise-wlcs`, which starts a headless Poise for each
test. The library places windows, moves the pointer and touches the screen through Poise's IPC. WLCS is GPL:
nothing of it is copied into Poise, and nothing of this is in the package. No desktop is touched, and drawing is
not tested, since the headless Poise only records what it would draw.

`crates/poise-wlcs/expected.toml` names every test that does not pass, with the reason and, where Poise is wrong, the
issue. The script compares each run with it and fails on any difference: a test that got worse, and one that got
better while the file says it fails. So a change that repairs something takes its tests out of the file. A test may
be called unsteady only with a reason why both answers are right.

A test that fails: `WLCS_OUT=<folder>` keeps what each test printed. GitHub keeps it as the artifact `wlcs`. With
`WAYLAND_DEBUG=1` that has all messages between WLCS and Poise.

## What real apps are told

`dev/record-apps.py` runs real apps, each on a Poise that nobody sees and with a home and a D-Bus of its own.
It opens, resizes, hides and closes their windows, opens their menus, and writes down each message about them. Use it
for a change to a protocol that every app speaks: record with the build before it and the build after it, and
compare.

```sh
POISE_BIN=<the old poise> nix develop -c dev/record-apps.py before
nix develop -c dev/record-apps.py after
dev/record-apps.py --compare before after
```

It takes the apps that it finds: terminals, GTK 3 and 4, Qt, Firefox, Chrome, mpv, an X11 app through
`xwayland-satellite`, and Posture with its launcher, settings and lock. `RECORD_APPS_PATH` names folders with
more of them. A busy computer changes when an app answers, so record twice before you believe a difference.

## Virtual screens

`dev/run-vkms.sh` runs the real `poise --drm`, with device discovery, KMS commits, buffers and page flips, on the
kernel's virtual graphics card (vkms). It needs no screen, and no root after the setup. The virtual card is on a
udev seat of its own, `seat-vkms`, so your compositor ignores it and the script never touches your card or your
session. Run it before a change to `drm/` goes to a real screen.

Set the card up once, as root, in one of two ways:

- With a NixOS module:
  `imports = [ poise.nixosModules.vkms ]; services.poise-vkms = { enable = true; owner = "<you>"; };`
- Until the next restart: `sudo dev/vkms-setup.sh` (`--teardown` removes it).

Then:

```sh
dev/run-vkms.sh                        # start, check, take pictures, stop; exit 0 is a pass
dev/run-vkms.sh --keep                 # leave it running and print its sockets
dev/run-vkms.sh -- --exec alacritty    # arguments for poise
dev/run-vkms-hosted.sh                 # under poise-host: crashes, switches, the lock
dev/vkms-vm.sh run-vkms-devices <folder>   # keyboards, mice, pens: only in a virtual machine
```

First it asks the virtual card and the fake one of `poise-kms` the same questions (`kms-check`). Where they differ,
the fake is wrong, and with it the tests that use it.

Without such a card, `dev/vkms-vm.sh run-vkms <folder>` does the same in a virtual machine. GitHub runs all three
scripts that way for each commit on `main`.

It checks that each screen has its own CRTC and shows frames, that the pointer alone draws new ones, and that
nothing timed out or crashed. Drawing is in software. It does not cover a real driver's formats and timing,
suspend, or logind's own console switches.

In the virtual machine `run-vkms-hosted` also has a keyboard (`VKMS_KEYBOARD=1`). It takes the keyboard and the card away,
with and without a word to Poise, also while Poise stands still. **Do not set `VKMS_KEYBOARD` on your own computer:** the
keyboard would type into your session.

`run-vkms-devices` makes a keyboard, a mouse, a touchpad, a touch screen, a pen and the switches of a lid with uinput.

- It compares what each one reports with `dev/devices/expected.json`. `--update` writes a new one into the folder.
- It takes the devices and the card away as logind does, and gives them back, in every order in which Poise can hear of it
  or not, alone and under `poise-host`, with a key and a button held. Afterwards each device has to work and nothing is held.
- `--from <package>` does a few of those after a live switch from that build, and after one back to it.

## Record a device, and play it

`poise --record-input <file>` writes every event of the input devices to a file, one JSON object in each line. **It holds
all you type, passwords too**, so only you can read the file; look through it before you give it to anyone. In the harness,
`poise_test_play <file>` plays it, so a fault with a device that you do not have can become a test.

## Beside your own session

| Script | What it does |
| --- | --- |
| `dev/run-nested.sh` | Poise in a window |
| `dev/run-hosted.sh` | Poise under `poise-host` in a window, to try a [live switch](../LIVE_SWITCH.md) |
| `dev/isolated-session.sh <command>` | Runs a command with its own D-Bus and runtime directory, so that a panel or a lock screen in the test does not reach your session |

For Poise without a window, run `dev/isolated-session.sh poise --offscreen --exec "<app>"`, and take a picture
with `poisectl poise_screenshot <file.png>`.

Do not pass `--run-startup` with your own config: its `exec` lines would act on your real session.

## On a real screen

`dev/run-tty.sh`, on a free text console, builds Poise, checks the config and starts it. It stops a Poise that
does not answer, and gives the console back. `POISE_BIN` uses an existing build. Read the ways out in
[TROUBLESHOOTING.md](../TROUBLESHOOTING.md) before you start.

After a change to screens, input or the session, check what only a real screen can show:

1. Every screen lights up, with a pointer and a terminal. Typing, scrolling and tapping work.
2. A video in fullscreen covers the panel, and the panel comes back.
3. Unplug a screen and plug it in again. The windows survive, and the screen is back in its place.
4. Go to another console and back, three times. Suspend, and wake up.
5. Lock, let the screens go dark, press a key: only the lock screen shows.
6. Run `poise-host ctl switch` and `ctl back`. The picture stands still for a moment, and everything is where it
   was.
7. Log out: the login screen is back.

Then run `poisectl report`.

## Real Chrome

Start Chrome from the dev shell with:

```sh
env -u LD_LIBRARY_PATH -u __EGL_VENDOR_LIBRARY_FILENAMES <chrome>
```

With the shell's values its graphics process crashes. After three crashes Chrome draws in software, which hides
every bug with GPU buffers. To be sure that it uses them, run it with `WAYLAND_DEBUG=1` and look for
`zwp_linux_buffer_params_v1.add` in its log.

## Switches for tests and debugging

These are environment variables. What a user can set is in [SETTINGS.md](../SETTINGS.md).

**For any test run**

| Variable | What it does |
| --- | --- |
| `POISE_FAILED_FRAMES=<dir>` | Saves the pictures of a failed comparison there |
| `POISE_UPDATE_GOLDENS=1` | Draws the golden pictures again (`just update-goldens`), and writes the lists in `tests/told/` and `tests/paint/` |
| `POISE_TEST_RENDERER=vulkan` | The harness draws with Vulkan |
| `POISE_TEST_TIMEOUT_SCALE=<n>` | Longer limits, for a slow computer |
| `POISE_REQUIRE_XWAYLAND=1` | Fails instead of skipping where Xwayland is missing |
| `POISE_REQUIRE_FCITX5=1` | Fails instead of skipping where `POISE_FCITX5` does not name fcitx5. The dev shell sets that |
| `PROPTEST_CASES=<n>` | Longer runs of the random tests |

**For one test**

| Variable | What it does |
| --- | --- |
| `POISE_FUZZ=<n>`, `POISE_SEED=<n>` | Rounds of the random tests of `host_relay` and `live_switch_hostile`, and the first seed of `host_relay` |
| `POISE_SWAY_BIN`, `POISE_PARITY_RUNS`, `POISE_PARITY_SEED` | The comparison with sway; `dev/run-sway-parity.sh` sets them |
| `POISE_PARITY_REPORT=1` | Prints how far GLES and Vulkan are apart in each picture, and does not fail |
| `POISE_OLD`, `POISE_OLD_TEST` | An older `poise` and `test-poise`, for switches from and to an older build |
| `POISE_GTK_PROBE` | The program made from `tests/clients/gtk-probe.c`, for `live_switch_gtk` and the GTK test of `poise-tiny` |
| `POISE_BIN`, `POISE_SHOT_DIR` | The `poise` that `vulkan_window_gpu` and the scripts in `dev/` run, and where that test keeps its pictures |
| `POISE_EDGE_SHOT_*` | Pictures of a sway config: see `tests/edge_shot.rs` |
| `POISE_LOAD`, `POISE_LOAD_SECS` | A busy graphics card, or frames beside one: see `gpu_load.rs` |

**Read by Poise itself**

| Variable | What it does |
| --- | --- |
| `POISE_VULKAN_FAIL=start\|frame\|lost\|crash\|hang\|crash-late` | Vulkan fails in this way |
| `POISE_TEST_AUTO_SOFTWARE=1` | `auto` may take a Vulkan that draws in software |
| `POISE_GLES_NO_FETCH=1` | GLES blends without reading the picture back, as on a card that cannot |
| `POISE_VK_ALLOC_SITES=1` | Logs at the end which code asked for Vulkan memory |
| `POISE_TEST_SLOW_SEAT=<ms>` | For `poise-host` with `LIBSEAT_BACKEND=noop`: each answer of the seat takes so long, as from a slow logind |
| `POISE_TEST_GPU_RESTORE_DELAY_MS` | A slow return of graphics memory. The scripts for virtual screens set it |
