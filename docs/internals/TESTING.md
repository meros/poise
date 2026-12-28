# Testing

This page says which tests to run for a change, how to write one, and how to run Poise without risking your
own session. `nix develop` has everything these need, and `just` lists the shortcuts.

## What to run when

| When | Command | What it does |
| --- | --- | --- |
| After an edit | `just check` | Format, the [crate rules](ENGINE_AND_SHELL.md#crates), clippy. No tests |
| While working | `cargo nextest run --workspace <name>` | The tests whose name contains `<name>` |
| Before a pull request | `just pr` | `just check`, and the tests of the crates you changed. For a crate where you changed only test files, those files |
| After a change to `drm/` | `dev/run-vkms.sh` | The real screen code on [virtual screens](#virtual-screens) |
| When a change may cost something | `just baseline` | [The benchmark](PERFORMANCE.md) |
| Before a release | `just gate <commit>` | Everything, on a computer with a graphics card and KVM |

CI runs the checks of `just check` and every test on each pull request (`.github/workflows/checks.yml`). It
compiles only what differs from `main` there (`scripts/ci-sources.sh`), and all of Poise on `main`. On `main` it
also builds the package for x86 and ARM, tries real clients against it, logs in and upgrades in virtual
machines, and runs the checks on virtual screens (`.github/workflows/main.yml`).

GitHub's runners have no graphics card, so tests that need one skip themselves there. `just gate` fails when one
does. With `POISE_OLD=<an older poise>` it also tests a live switch from that build. `dev/release.sh` checks that
a commit can be released, and its first lines explain the steps around it.

### From main to the owner's computer

The owner's computer updates itself. A systemd user timer, `poise-auto-live`, runs `dev/auto-live.sh` every few
minutes. It takes the newest commit of `main` whose Checks and Main workflows both passed, and `dev/live.sh` does the
work in two parts:

1. `--stage`: the tests that need this computer (`dev/gate.sh --here`), and the package. They may run while the
   screen is locked, but not on battery.
2. The Nix profile and the live switch. They wait until the screen is unlocked and no app shares or records it,
   because a [switch ends that](../LIVE_SWITCH.md#what-survives).

A commit that fails is left alone until `main` moves, and a notification says so. After a failed switch
`poise-host` brings the old build back, and the profile goes back to it too. A build you left with
`poise-host ctl back` does not return by itself either; the next commit is installed as usual.

| To | Do |
| --- | --- |
| Stop the updates | `touch ~/.config/poise/no-auto-live`. `no-host` stops them too |
| See what it does | `journalctl --user -u poise-auto-live` |
| Try a commit again | `dev/auto-live.sh --again <commit>` |
| Look for a new commit now | `systemctl --user start poise-auto-live` |

It also stands still while you try a build with `poise-host ctl switch -- <poise>`, or when the profile holds a
commit that is not on `main`.

Give each git worktree a `target` folder of its own. With one `CARGO_TARGET_DIR` for several, cargo can mistake a
crate from another branch for a finished build, and a check passes that should fail. The dev shell shares
compiled libraries through sccache, which is safe.

## The four levels

| Level | What | Run |
| --- | --- | --- |
| 1. Logic | The crates without Smithay. Random sequences of commands (`proptest`) check that the tree stays whole, tiles never overlap and the focus is on a window that exists, along with [the laws](LAYOUT_ENGINE.md#laws) | `just test-core` |
| 2. Pictures | The render graph with a renderer that only records, and pictures on Mesa's software drivers, compared with `crates/poise-render/tests/goldens/` and [between GLES and Vulkan](RENDERING.md#parity-tests) | `just test-render` |
| 3. A whole Poise | `poise-harness` starts Poise without a screen, on sockets of its own, and drives it with real Wayland clients, keys, pointer and IPC | `just test-harness` |
| 4. By hand | Poise in a window | `just nested` |

Put a test on the lowest level that can show the bug.

- **Golden pictures.** `just update-goldens` draws them again. Look at each one that changed before you commit
  it.
- **One program per crate.** The test files of `poise-harness` are one program, and so are those of
  `poise-render`, because linking the compositor for each file would take most of a test build. A new file needs
  a line `mod <name>;` in `tests/main.rs`, and a test fails until it is there. Run one file by its module's name:
  `cargo nextest run -p poise-harness overview::`.
- **Use nextest.** It gives every test a process of its own, and some tests set variables of their process.
- **Ignored tests** need a graphics card or an older build, draw pictures, or measure something. `dev/gate.sh`
  runs most of those that need the card.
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

### Look at pixels cheaply

A test that films a change looks at each pixel of hundreds of pictures. Use `poise_harness::frame` for that: it is
quick also in a debug build. Give a test the smallest picture that still shows the bug, and check that it does:
break the code and see the test fail. Two renderers at once hold twice the memory, so draw with one after the other.

The `just` recipes and CI set `LP_NUM_THREADS=0`: tests run beside each other, so llvmpipe draws each on the
test's own thread.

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
dev/run-vkms-hdr.sh                    # the switching of HDR, with a pretended HDR screen
```

Without such a card, `dev/vkms-vm.sh run-vkms <folder>` does the same in a virtual machine. GitHub runs all three
scripts that way for each commit on `main`.

It checks that each screen has its own CRTC and shows frames, that the pointer alone draws new ones, and that
nothing timed out or crashed. Drawing is in software. It does not cover a real driver's formats and timing,
console switches, suspend or input devices.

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
| `POISE_UPDATE_GOLDENS=1` | Draws the golden pictures again (`just update-goldens`) |
| `POISE_TEST_RENDERER=vulkan` | The harness draws with Vulkan |
| `POISE_TEST_TIMEOUT_SCALE=<n>` | Longer limits, for a slow computer |
| `POISE_REQUIRE_XWAYLAND=1` | Fails instead of skipping where Xwayland is missing |
| `PROPTEST_CASES=<n>` | Longer runs of the random tests |

**For one test**

| Variable | What it does |
| --- | --- |
| `POISE_FUZZ=<n>`, `POISE_SEED=<n>` | Rounds of the random tests of `host_relay` and `live_switch_hostile`, and the first seed of `host_relay` |
| `POISE_SWAY_BIN`, `POISE_PARITY_RUNS`, `POISE_PARITY_SEED` | The comparison with sway; `dev/run-sway-parity.sh` sets them |
| `POISE_PARITY_REPORT=1` | Prints how far GLES and Vulkan are apart in each picture, and does not fail |
| `POISE_OLD`, `POISE_OLD_TEST` | An older `poise` and `test-poise`, for switches from and to an older build |
| `POISE_GTK_PROBE` | The program made from `tests/clients/gtk-probe.c`, for `live_switch_gtk` |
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
| `POISE_TEST_HDR`, `POISE_TEST_LIGHT_FAILURES`, `POISE_TEST_GPU_RESTORE_DELAY_MS` | A pretended HDR screen, frames that fail, and a slow return of graphics memory. The scripts for virtual screens set them |
