# Tests, and running Poise without a screen

`nix develop` has everything these need. `just` lists the shortcuts.

- [What to run, and when](#what-to-run-and-when)
- [The four levels](#the-four-levels)
- [Writing a harness test](#writing-a-harness-test)
- [Virtual screens](#virtual-screens)
- [Beside your own session](#beside-your-own-session)
- [On a real screen](#on-a-real-screen)
- [Real Chrome](#real-chrome)

## What to run, and when

| When | Command | What |
| --- | --- | --- |
| After an edit | `just check` | Format, the [crate rules](ENGINE_AND_SHELL.md#crates), clippy. No tests: run the one you work on, `cargo nextest run --workspace <name>` |
| Before a pull request | `just pr` | `just check`, and the tests of the crates you changed; of a crate where you changed only test files, those files. In a fresh worktree the first build takes long; pushing a draft pull request is then the faster answer |
| On the pull request | by itself | GitHub runs `just check`'s checks and every test (`.github/workflows/checks.yml`) |
| When `main` has moved since those checks | by itself | Fyr tests the waiting pull requests together on the newest `main`, on the owner's computer (`scripts/merge-queue.sh`), and merges them. Do not rebase or push only to catch up with `main` |
| On `main` | by itself | GitHub Actions builds the package for x86 (on the owner's server) and ARM, tries real clients against it, and logs in, updates and crashes in virtual machines (`main.yml`) |
| Before a release | `just gate <commit>` | Everything on a computer with a graphics card: all tests, virtual screens, the package, the VMs (needs KVM). `POISE_OLD=<an older poise>` adds a live switch from that build |
| To release | `dev/release.sh <commit>` | Checks that the commit can be released and prints the release. `--publish` tags it. Its first lines say what comes before and after |

GitHub's runners have no graphics card, so tests that need one skip themselves there. `just gate`
fails when one does. A change to `drm/` also needs [virtual screens](#virtual-screens) before its
pull request.

Give each git worktree a `target` folder of its own. With one `CARGO_TARGET_DIR` for several, cargo can
take a crate as built that came from another branch, and a check passes that should fail. The dev shell
shares the compiled libraries through sccache, which is safe.

## The four levels

| Level | What | Run |
| --- | --- | --- |
| 1. Logic | The crates without Smithay. Random sequences of commands (`proptest`) check that the tree stays whole, tiles never overlap and the focus is always on a window that exists | `just test-core` |
| 2. Pictures | The render graph with a renderer that only records, and real pictures on Mesa's software drivers, compared with those in `crates/poise-render/tests/goldens/` and between GLES and Vulkan | `just test-render` |
| 3. A whole Poise | `poise-harness` starts Poise without a screen, on sockets of its own, and drives it with real Wayland clients, keys, pointer and IPC | `just test-harness` |
| 4. By hand | Poise in a window | `just nested` |

`just update-goldens` draws the golden pictures again. Look at each one that changed before you
commit it.

The test files of `poise-harness` are one program, and so are those of `poise-render`: linking the
compositor for each file took most of a test build. A new file needs a line `mod <name>;` in
`tests/main.rs`, and a test fails until it is there. Run one file by its module's name:
`cargo nextest run -p poise-harness overview::`. Use nextest, which gives every test a process of
its own; some tests set variables of their process.

Tests with `#[ignore]` need a graphics card or an older build, draw pictures, or measure something.
`dev/gate.sh` runs most of those that need the card.

`dev/run-sway-parity.sh` sends the same commands to Poise and to a real sway, and compares the
trees: see [SWAY_PARITY.md](SWAY_PARITY.md).

`crates/poise-config/tests/settings_doc.rs` compares [SETTINGS.md](SETTINGS.md) with the parser. A
new setting, command or default has to be in that page.

## Switches for tests and debugging

These are environment variables. What a user can set is in
[SETTINGS.md](SETTINGS.md#environment-variables).

| Variable | What it does |
| --- | --- |
| **For any test run** | |
| `POISE_FAILED_FRAMES=<dir>` | A comparison of pictures that fails saves them there |
| `POISE_UPDATE_GOLDENS=1` | Draws the golden pictures again (`just update-goldens`) |
| `POISE_TEST_RENDERER=vulkan` | The harness draws with Vulkan |
| `POISE_TEST_TIMEOUT_SCALE=<n>` | Longer limits, for a slow computer |
| `POISE_REQUIRE_XWAYLAND=1` | Fails instead of skips where Xwayland is missing |
| **For one test** | |
| `POISE_FUZZ=<n>`, `POISE_SEED=<n>` | Rounds of the random tests of `host_relay` and `live_switch_hostile`, and the first seed of `host_relay` |
| `POISE_SWAY_BIN`, `POISE_PARITY_RUNS`, `POISE_PARITY_SEED` | The comparison with sway; `dev/run-sway-parity.sh` sets them |
| `POISE_PARITY_REPORT=1` | Prints how far GLES and Vulkan are apart in each picture, and does not fail |
| `POISE_OLD`, `POISE_OLD_TEST` | An older `poise` and `test-poise`, for the switches from and to an older build |
| `POISE_GTK_PROBE` | The program made from `tests/clients/gtk-probe.c`, for `live_switch_gtk` |
| `POISE_BIN`, `POISE_SHOT_DIR` | The `poise` that `vulkan_window_gpu` and the scripts in `dev/` run, and where that test keeps its pictures |
| `POISE_EDGE_SHOT_*` | Pictures of a sway config: see `tests/edge_shot.rs` |
| `POISE_LOAD`, `POISE_LOAD_SECS` | A busy graphics card, or frames beside one: see `gpu_load.rs` |
| **Read by Poise itself** | |
| `POISE_VULKAN_FAIL=start\|frame\|lost\|crash\|hang\|crash-late` | Vulkan fails in this way |
| `POISE_TEST_AUTO_SOFTWARE=1` | `auto` may take a Vulkan that draws in software |
| `POISE_GLES_NO_FETCH=1` | GLES blends without reading the picture back, as on a card that cannot |
| `POISE_VK_ALLOC_SITES=1` | Logs at the end which code asked for Vulkan memory |
| `POISE_TEST_HDR`, `POISE_TEST_LIGHT_FAILURES`, `POISE_TEST_GPU_RESTORE_DELAY_MS` | A pretended HDR screen, frames that fail, and a slow return of graphics memory. The scripts for virtual screens set them |

## Writing a harness test

**Wait for a condition, never for a time.** Then a busy machine cannot fail the test.

- Use `wait_until`, `pump_until` and `wait_for_size` of the test clients, and the functions in
  `poise_harness::wait`. Their only limit is a guard against a hang: 30 s, and 60 s for IPC, times
  `POISE_TEST_TIMEOUT_SCALE`. It counts only while the test process runs.
- `pump(d)` makes at least one roundtrip for each 10 ms of `d`.
- `pump_for` and `holds_within` are for checking that something does *not* happen. Load can make
  such a check weaker, never wrong.
- A test that depends on Poise's own timers counts in Poise's time: an IPC event stream with a
  `SEND_TICK` mark, or `HeadlessCompositor::ai_call_armed`.
- `poise_test_screen_device`, `poise_test_touch` and `poise_test_pen` simulate a touchscreen and a
  pen: see `tests/touch_and_pen.rs`. Only the harness can turn them on
  (`HeadlessConfig::test_screen_input`); an installed Poise refuses them.

**Draw in software unless the test is about the GPU.** This goes for scripts that take pictures too.
Programs on the GPU share locks in its driver, so a test there can stop the frames of the desktop
it runs beside ([VULKAN.md](VULKAN.md), "Single long frames"). `start_with_gles` and
`start_drawing_in_software_with` use llvmpipe; `start_drawing_on_the_gpu` is for tests of the
driver, of GPU buffers and of speed.

## Virtual screens

`dev/run-vkms.sh` runs the real `poise --drm`: device discovery, KMS commits, buffers, page flips.
It uses the kernel's virtual graphics card (vkms), so it needs no screen and no root, and never
touches your card or your session. Run it before a change to `drm/` goes to a real screen.

Once, as root, one of:

- a NixOS module:
  `imports = [ poise.nixosModules.vkms ]; services.poise-vkms = { enable = true; owner = "<you>"; };`
- until the next start of the computer: `sudo dev/vkms-setup.sh` (`--teardown` removes it).

Then:

```sh
dev/run-vkms.sh                        # start, check, take pictures, stop; exit 0 is a pass
dev/run-vkms.sh --keep                 # leave it running and print its sockets
dev/run-vkms.sh -- --exec alacritty    # arguments for poise
dev/run-vkms-hosted.sh                 # under poise-host: crashes, switches, the lock
dev/run-vkms-hdr.sh                    # HDR's switching, with a pretended HDR screen
```

It checks that each screen has its own CRTC and shows frames, that the pointer alone draws new ones,
and that nothing timed out or crashed. The card is on a udev seat of its own, `seat-vkms`, so your
compositor ignores it.

Not covered: a real driver's formats and timing, console switches, suspend and input devices.
Drawing is in software.

## Beside your own session

| Script | What it does |
| --- | --- |
| `dev/run-nested.sh` | Poise in a window |
| `dev/run-hosted.sh` | Poise under `poise-host` in a window, to try a live switch |
| `dev/isolated-session.sh <command>` | Runs a command with its own D-Bus and runtime directory, so that a panel or a lock screen in the test does not reach your session |

Poise without a window: `dev/isolated-session.sh poise --offscreen --exec "<app>"`, and
`poisectl poise_screenshot <file.png>` for a picture. Do not give a test your own config with its
`exec` lines through `--run-startup`: they would act on your real session.

## On a real screen

`dev/run-tty.sh`, on a free text console, builds Poise, checks the config and starts it. It stops a
Poise that does not answer, and gives the console back. `POISE_BIN` uses a build that exists. The
ways out are in [TROUBLESHOOTING.md](TROUBLESHOOTING.md#ways-out).

What only a real screen can show, after a change to screens, input or the session:

1. Every screen lights up, with a pointer and a terminal. Typing, scrolling and tapping work.
2. A video in fullscreen covers the panel, and the panel comes back.
3. Unplug a screen and plug it in again. The windows survive, and the screen is back in its place.
4. Go to another console and back, three times. Suspend, and wake up.
5. Lock, let the screens go dark, press a key: only the lock screen shows.
6. `poise-host ctl switch` and `ctl back`: the picture stands still for a moment, and everything is
   where it was.
7. Log out: the login screen is back.

Then `poisectl report`.

## Real Chrome

Start Chrome from the dev shell with `env -u LD_LIBRARY_PATH -u __EGL_VENDOR_LIBRARY_FILENAMES`.
With the shell's values its graphics process crashes; after three times Chrome draws in software,
and that hides every bug with GPU buffers. With `WAYLAND_DEBUG=1` its log must show
`zwp_linux_buffer_params_v1.add`.
