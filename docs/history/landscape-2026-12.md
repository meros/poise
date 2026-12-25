# Poise beside the other compositors, December 2026

What others can do, what they do to make hardware and apps work, and what belongs where. It replaces
[sota-gaps.md](sota-gaps.md). Poise was read in the code at `d0e07864` on 25 December 2026, the
others in their source at the commits in the links. **Nothing was run**: a fault below is what the
code says. `BE` is `crates/poise-backend/src`. Sizes: S is one place in the
code, M is several files, L is a design of its own. "+48" is 48 reactions on an issue.

## 1. Summary

- **Poise has nearly all of sway, and more.** The largest gaps are not features. They are docking,
  hidden apps that go on working, and screen sharing.
- **Settings.** Beyond the look ([edge-settings-2026-12.md](edge-settings-2026-12.md)), four things
  others have are worth it here: errors on the screen, input settings for one device, gestures you
  choose, and rules for sharing. Most of the rest has few users.
- **Where things belong.** The overview, swipes, snapping and everything else that moves real windows
  belong in Poise. The others learned it the hard way: COSMIC is moving its overview into the
  compositor, and Hyprland dropped its overview plugin and took scrolling into the core. Panels,
  pickers, schedules and choices belong outside.
- **X11, scaling and night colour:** Poise owns what must be right for every app, and nothing that
  depends on which app it is or on the time of day.

### The top ten for this laptop

| # | What | You would notice | Size |
|---|---|---|---|
| 1 | **Docking just works.** Workspaces return to the monitor and not to the port; a swapped monitor is read again; a lower mode when the best one fails | Everything is where it was, and no black screen | M |
| 2 | **Small fixes others already made.** A leak while films play, a dead screen after sleep, apps thrown out by a Mesa fault | Nothing on a good day; fewer strange evenings | S to M |
| 3 | **Hidden apps rest.** Apps are told when nobody sees them | Battery and fan, with Chrome and Teams on other workspaces | S to M |
| 4 | **Nothing steals the focus.** Only a click or a key may bring a window forward; a slow app opens where you started it | No typing into the wrong window | M |
| 5 | **Private windows stay private.** A rule keeps a window out of screen sharing, and what is shared has a mark | Chats and notes are not in the share | M |
| 6 | **A pointer that behaves.** It cannot leave the screens, and hides while you type | No lost pointer beside the laptop's screen | S |
| 7 | **Settings that answer.** An error shows on the screen, no command claims success for nothing, and input settings work for one device | You see at once why a setting does nothing | M |
| 8 | **Sharp text in older apps.** Two session settings, then a small change in xwayland-satellite | X11, Qt and Java apps are clear on both screens | S, then M |
| 9 | **Gestures you choose.** Any swipe or pinch, following the fingers, also on the touchscreen | One program less, and no swipe that does two things | M |
| 10 | **Windows come back after a restart.** Chrome's windows return to their workspaces | No sorting after a login | L |

Next in line: zoom (among sway's most wanted, [#2781](https://github.com/swaywm/sway/issues/2781), +109);
a scratchpad for one app with one key; a Chrome tab that follows the pointer when torn off; file
dialogs that stay with their window; and the move to smithay's master, which makes several of these
easier.

Already in work elsewhere: the overview ([STEP_BACK.md](../STEP_BACK.md)),
the menu for choosing what to share, and the settings of the look.

### What we should not do

| Not | Why |
|---|---|
| Plugins inside the process | The worst record of all, see part 3 |
| Lua or another language in the config | A slow line there "freezes input and the entire desktop", says [Hyprland's wiki](https://github.com/hyprwm/hyprland-wiki/blob/b557374bff4633fb168f961483529440020d1de3/content/configuring/core/binds/_index.md?plain=1#L12). Scripts over sway's IPC do the same from outside |
| An X11 window manager in Poise | xwayland-satellite does it, and X11 shrinks |
| Rules by app name in the code | They harm once the app is fixed |
| A lock screen, notifications, a launcher or night hours in Poise | niri, COSMIC, Hyprland, sway and scroll keep the lock and the notifications outside |
| Blur everywhere, shaders, bouncy springs | Few use them, and they cost |
| A change in what a word of sway means | scroll did it with `layout` and `split`, so sway configs no longer fit |

## 2. What people can configure elsewhere

Only what Poise lacks or has in part. The last column is for the machine Poise is used
on today: a laptop with a dock, a second screen, touch and a pen.

### Rules for windows

| What | Who | Used? | In Poise | Worth it |
|---|---|---|---|---|
| Hide from screen sharing | [niri](https://github.com/niri-wm/niri/blob/7ad955d730e45ebe9eb1401e8101018522630cbb/docs/wiki/Configuration:-Window-Rules.md?plain=1#L554), Hyprland, mango, KWin | Four built it on their own | Missing | **Yes**, M |
| Who may take the focus, for each app | niri (next version), KWin | COSMIC has it for all apps, [#2363](https://github.com/pop-os/cosmic-comp/issues/2363) +17 | One setting for all apps | Yes, S, after the check for a real click |
| `no_focus`, `inhibit_idle` | sway | Plain sway | Warning; `inhibit_idle` claims success as a command | Yes, S |
| Remember size and place of a floating window | Hyprland, [KWin](https://invent.kde.org/plasma/kwin/-/blob/04a2ee8545bf1b09ca369ad3b398a965e3b47590/src/rules.h#L115) | [Hyprland #1543](https://github.com/hyprwm/Hyprland/issues/1543) +27, [COSMIC #2774](https://github.com/pop-os/cosmic-comp/issues/2774) +65 | Missing | Maybe, M |
| Match by `tag`, `urgent`, window type | sway 1.12, Hyprland | No numbers found | Error. `tag` would suit terminals with agents | Maybe, S |
| Rules that follow the focus, or while shared | niri, Hyprland | No numbers found | Rules act once, as in sway | No. The look covers it |

### Input

| What | Who | Used? | In Poise | Worth it |
|---|---|---|---|---|
| Settings for one device | sway, Hyprland, [COSMIC](https://github.com/pop-os/cosmic-comp/blob/2b5c481f8bd4ad8d6b9cce6a8c2e6837204a544d/cosmic-comp-config/src/lib.rs#L85) | [niri #371](https://github.com/niri-wm/niri/issues/371) +85 | One set for each kind; only `map_to_output` is for one device | **Yes**, M |
| Hide the pointer while typing, when idle | sway, Hyprland, COSMIC | [Hyprland #3045](https://github.com/hyprwm/Hyprland/issues/3045) +18 | Missing; `hide_cursor` is ignored | **Yes**, S |
| `input` at run time | sway | Plain sway | Does nothing | Yes, S, with the row above |
| Pointer follows the focus | sway `mouse_warping` | Plain sway | Ignored with a warning | Yes, S |
| No paste with the middle button | sway, Hyprland, mango | [sway #4511](https://github.com/swaywm/sway/issues/4511) +35 | Missing | Maybe, S |
| Three-finger drag, scroll with a button, left-handed | sway, labwc | Few | Warning | For others, S |
| Pen area, pressure, tablet buttons | sway, labwc | [sway #6529](https://github.com/swaywm/sway/issues/6529) +13 | Missing | For others, M |

### Keys and gestures

| What | Who | Used? | In Poise | Worth it |
|---|---|---|---|---|
| Choose what a swipe does, and it follows the fingers | [Hyprland](https://github.com/hyprwm/hyprland-wiki/blob/b557374bff4633fb168f961483529440020d1de3/content/configuring/core/binds/gestures.md), mango | [KDE 402857](https://bugs.kde.org/show_bug.cgi?id=402857), 83 people follow it; [niri #372](https://github.com/niri-wm/niri/issues/372) +84 | Overview, strip and workspace follow; `bindgesture` acts at the end only | **Yes**, M |
| Swipes on the touchscreen | river's own protocol | [sway #1904](https://github.com/swaywm/sway/issues/1904) +44, open | Missing | Yes, with the row above |
| Mouse buttons and `--input-device` in `bindsym` | sway | Plain sway | Read, no effect | Maybe, S |
| Send a key to an app that has no focus | Hyprland, scroll | [sway #4937](https://github.com/swaywm/sway/issues/4937) +50, open | Missing | Maybe, S. Not while locked |
| A key sheet from the config | niri, Hyprland (names on bindings) | In niri at the first start | Posture has one | No: outside |
| Long press, cooldown, modes that close by themselves | Hyprland, niri | No numbers found | Missing | No |

### Layouts and workspaces

| What | Who | Used? | In Poise | Worth it |
|---|---|---|---|---|
| Layout chosen in the config, for a workspace or a screen | Hyprland, niri, mango | [Hyprland #10293](https://github.com/hyprwm/Hyprland/issues/10293) +58 | Only by a command for the focused workspace | Yes, S: `poise_engine` for a workspace name |
| Save and load a layout | [scroll](https://github.com/dawsers/scroll/blob/56c2383f7e279de716135c33404e4de6fca34464/sway/scroll.5.scd?plain=1#L1097) | [Hyprland #1426](https://github.com/hyprwm/Hyprland/issues/1426) +107, [sway #1005](https://github.com/swaywm/sway/issues/1005) +47 | Kept over a switch, not over a login | Later. Number 10 comes first |
| A scratchpad for one app, one key | mango, Hyprland's special workspace | [sway #4790](https://github.com/swaywm/sway/issues/4790) +22 | With criteria and a script | Yes, S to M |
| Space between windows by side or workspace | sway, Hyprland | 1 of 98 files | Missing; `current` changes all | In the thread for the look |
| Vertical strip on a tall screen | none here | [niri #1071](https://github.com/niri-wm/niri/issues/1071) +257 | Missing | No tall screen |
| Own workspaces for each screen, one shown on both | Hyprland's add-ons, KWin | [Mutter #37](https://gitlab.gnome.org/GNOME/mutter/-/issues/37) +210 | As sway: each workspace is on one screen | Nothing to do |

### Screens

| What | Who | Used? | In Poise | Worth it |
|---|---|---|---|---|
| Setups for each set of monitors | [COSMIC](https://github.com/pop-os/cosmic-comp/blob/2b5c481f8bd4ad8d6b9cce6a8c2e6837204a544d/cosmic-comp-config/src/output/comp.rs#L37), KWin; kanshi for the rest | kanshi on 3.6 % of [reporting Arch systems](https://pkgstats.archlinux.de/) | Posture has it | No: outside. Poise must undo a setup that fails |
| Mirror a screen | Hyprland, COSMIC | [sway #8644](https://github.com/swaywm/sway/issues/8644) +26 | Missing | For meeting rooms, M |
| Split a wide screen | scroll | [Hyprland #3575](https://github.com/hyprwm/Hyprland/issues/3575) +65 | Missing | No wide screen |
| `max_render_time`, `allow_tearing`, `color_profile` | sway | Few | Ignored with a warning; `max_render_time` claims success as a command | The colour profile, later |

### The file, errors and scripts

| What | Who | Used? | In Poise | Worth it |
|---|---|---|---|---|
| An error on the screen, with the line | niri, Hyprland, sway | On by default in all three | Only in the log and `--check-config` | **Yes**, S to M |
| Reload when the file changes | niri, Hyprland, mango | Their default | By command, as sway | Maybe, S. A Nix config changes by a link |
| An event "config loaded" or "failed" | [niri](https://github.com/niri-wm/niri/blob/7ad955d730e45ebe9eb1401e8101018522630cbb/niri-ipc/src/lib.rs#L2049) | Panels use it | Missing | Yes, S: then Posture can show the error |
| Ask what this version knows | nobody; the Dux shell tests about 25 words one by one | – | Missing | Yes, S. Posture tests the same way today (inferred) |
| The change of keyboard layout as an event | sway | Waybar uses it | Missing | For others, S |
| `ext-workspace` | sway 1.12, Hyprland, niri | Waybar, Quickshell | Missing | For others, M |
| A first config with help | niri, Hyprland | Default | Keys without a config, no sheet | For others, S |
| `title_format` with `%title` | sway | Plain sway | A fixed text only | Maybe, S |

**What nobody needs from us:** Lua (Hyprland, scroll), conditions in the config (labwc), limits on
frames for one window (KWin), a language of our own. TOML beside sway's syntax is already more than
most have.

## 3. Where functions belong that i3 does not have

### What the others found out

| Split | Good | Bad | Evidence |
|---|---|---|---|
| **Built in** | Follows the fingers, one frame, one release | A fault takes all down; hard to remove again | niri and KWin draw their overview inside. labwc, the strictest of all, still keeps snapping and window pictures in Alt+Tab inside |
| **Plugin in the process** | Full power without a protocol | Breaks at every release, and crashes everything | Hyprland's wiki on crashes: ["Usually means a plugin is broken"](https://github.com/hyprwm/hyprland-wiki/blob/b557374bff4633fb168f961483529440020d1de3/content/hyprland-plugins/using-plugins.md?plain=1#L131). It [dropped five plugins](https://github.com/hyprwm/hyprland-plugins/pull/663) in May 2026. A KWin effect must be [rebuilt for each point release](https://invent.kde.org/plasma/kwin/-/blob/04a2ee8545bf1b09ca369ad3b398a965e3b47590/src/effect/effectloader.cpp#L299). PaperWM needs a release for each GNOME |
| **Another program over a protocol** | Crashes alone, updates alone | Late by a frame or more; live pictures cost copies | COSMIC takes its overview back in: ["the current approach has multiple shortcomings"](https://github.com/pop-os/cosmic-workspaces-epoch/issues/300#issuecomment-5315620827). On this laptop's graphics chip it even used the slow copy ([`buffer.rs#L94`](https://github.com/pop-os/cosmic-workspaces-epoch/blob/2d649141055844da53d8f76fe82b5bdf44b4517f/src/backend/wayland/buffer.rs#L94)). River, with the window manager outside, has [no live pictures](https://codeberg.org/river/river/issues/1384) and [no touchpad gestures](https://codeberg.org/river/river/issues/1182) for it yet |
| **A script over IPC** | Cheap and safe | Only what the host offers | swayr, autotiling, kanshi |

Nobody measured how late the outside ways are; these are the makers' words and users' reports.

### The rule

Ask in this order. The first yes decides.

| # | Question | Then |
|---|---|---|
| 1 | Does it follow a finger or the pointer, or take input from an app half way? | **Poise** |
| 2 | Does the real window move, change size or appear somewhere else? | **Poise** |
| 3 | Must it hold while locked or shared, whatever other programs do? | **Poise** decides; a program outside may draw |
| 4 | Must it be right for every app, and only a compositor can do it (scale, colour tables, focus)? | **Poise** |
| 5 | Does it draw its own things: lists, text, icons, pictures of windows in a panel? | **Posture**, or any panel, over open protocols |
| 6 | Is it a choice, a schedule or a profile? | **Posture** or the config. It sets a state, and Poise keeps the last one if the program dies |
| 7 | Is it a habit of one person? | **A script** over sway's IPC |
| 8 | Is it about one app? | **The app, xwayland-satellite or the session's settings** |

Questions 1 and 2 are the split of [STEP_BACK.md](../STEP_BACK.md):
"if the real window moves, it is Poise; if it is a picture inside a panel, it is Posture". The others
cover what does not move.

Inside Poise ([ENGINE_AND_SHELL.md](../ENGINE_AND_SHELL.md)):

- **Engine:** true for any window system. Buffers, screens, devices, protocols, what is captured,
  the lock. It knows no workspace.
- **Shell and window manager:** which window is where, what a gesture or a key means, rules, layouts.
- **Look:** how it is drawn. It decides nothing.
- Test: if `poise-shell-float` would need it too, it is the engine's. If `win31` would draw it in
  another way, that part is the look's.

### Applied

| Feature | Question | Place | Change from today |
|---|---|---|---|
| Overview | 1, 2 | Shell; names and field in the look | As designed in STEP_BACK |
| Super+Tab: moving the workspaces | 2 | Shell (`workspace_transform`) | None |
| Super+Tab: which ones, in what order | 6 | Posture | None |
| Scrolling and other layouts | 2 | Window manager | A setting for each workspace |
| Swipes and pinches | 1 | Engine reads, shell decides | The user's choice in the config; `libinput-gestures` goes |
| Snapping, dragging tiles | 1, 2 | Shell; the preview in the look | None |
| Picture in picture, sticky windows | 2 | Shell | None; the protocol when it is final |
| Pins, peek, window search | 5 | Posture | None |
| Choosing what to share | 5 | Outside, through the portal | None |
| Hiding a window from a share, the mark on what is shared | 3 | Rule in the shell, black picture in the engine, mark in the look | New |
| Glass and blur behind panels | 4 | Engine draws, config or panel asks by name | `ext-background-effect` later, so any panel can ask |
| Look settings | 6 | Config; a panel may send them | In the Edge thread |
| Night colour | 4 and 6 | Table in the engine, hours in Posture | None |
| Light and dark | 6 | Posture | None |
| Screen setups | 6 | Posture chooses; the engine tests the setup and goes back when it fails | Going back is new |
| Zoom | 1, 4 | Engine | New |
| Lock | 3, 5 | Poise keeps it locked, a program draws | None |
| Notifications, volume, screenshots, key sheet | 5 | Posture | None |
| Windows back after a restart | 2 | Engine speaks the protocol, window manager remembers | New |
| Tasks: names and moves of workspaces | 7 | Scripts and Posture | `poise_workspace_title` from STEP_BACK |

### Names and files

What others do: SwayFX and scroll put plain new words beside sway's, so a sway config runs there
unchanged but not the other way round. None of them uses a prefix. scroll also changed old words,
and its configs parted from sway's. Hyprland's `plugin:hyprscrolling:` options had to be renamed when
scrolling moved into the core.

For Poise:

1. **A word of sway or SwayFX means what it means there.** If we cannot do it, it is an error.
2. **What only Poise has starts with `poise_`.** Others manage without, but sway still grows, and a
   word we take today may mean something else there tomorrow. The prefix also shows at once which
   lines sway will not know.
3. **One feature, one name.** One setting: `poise_overview_gesture 4`. More than three: a block, as
   `poise_edge { … }`. The command and the setting have the same name.
4. **Never the place in the name:** no "plugin", "shell" or "experimental".
5. **Old names without the prefix** (`floating_snap`, `settle_hold_ms`, `lock_fade`) get one, and the
   old word keeps working.
6. **Two files, already possible today:** `~/.config/sway/config` stays plain sway.
   `~/.config/poise/config` begins with `include ~/.config/sway/config` and adds the lines only Poise
   knows. Without that file, Poise reads the sway config as it is.
7. **A panel's settings come over IPC, or in a file of its own that is included.** Poise says
   whether it loaded.

## 4. X11, scaling, night colour, light and dark: who owns it

The same rule as in part 3. One recommendation for each.

| Area | Today | Recommendation |
|---|---|---|
| **Which windows X11 apps get** | xwayland-satellite, a program of its own, started when the first X11 app comes and again after a crash (`BE/xwayland.rs:202`) | **Keep it**, as niri does. An X11 window manager inside Poise would be a second one to look after. Update it on purpose and test it: 0.8.2 broke dropdown menus ([#468](https://github.com/Supreeeme/xwayland-satellite/issues/468), +46) |
| **Size of X11 apps on two screens** | satellite has one size for all X11 apps, the **smallest** scale of all screens ([`mod.rs#L730`](https://github.com/Supreeeme/xwayland-satellite/blob/024fb12d91dea0910ab86b8b587e8f61be99231d/src/server/mod.rs#L730)). With 2.0 and 1.5 they draw for 1.5 and are enlarged on the laptop, so they look soft there (inferred) | **Patch satellite, not Poise**: a choice "largest scale", as KWin ([`workspace.cpp#L702`](https://invent.kde.org/plasma/kwin/-/blob/04a2ee8545bf1b09ca369ad3b398a965e3b47590/src/workspace.cpp#L702)). Shrinking looks better than enlarging. First move apps off X11, see the next row |
| **Settings for each toolkit** | In the session's settings. Two that are often set are wrong for a 1.5 screen: `QT_SCALE_FACTOR_ROUNDING_POLICY=RoundPreferFloor` makes Qt skip the exact scale ([`qwaylandwindow.cpp#L244`](https://github.com/qt/qtbase/blob/9e6872a93ff9ae83e0dafeb0da16ea0b67dbb7ba/src/plugins/platforms/wayland/qwaylandwindow.cpp#L244)), and `_JAVA_OPTIONS` fixes Java at 2.0 on both screens | **The session config.** Remove both lines, then look at a Qt and a Java app on both screens. Poise sets no toolkit variables: it cannot know the app, and they are fixed at start |
| **Size of Wayland apps** | Right for each screen, also in subsurfaces and menus (`BE/state/surfaces.rs:209`). The whole-number hint is missing on purpose until `poise-host` knows it | **Poise** |
| **Night colour** | Poise takes colour tables (`BE/protocols/gamma_control.rs`), restores them after dark screens, and applies them itself in HDR. Posture has the sun, the temperature and the fades (`crates/ambient/src/gamma`) | **Split as now.** Poise: apply the table exactly, on every screen, also after sleep. Posture: when and how warm. COSMIC users ask for it inside ([#2059](https://github.com/pop-os/cosmic-comp/issues/2059), +187) because they have no panel that does it |
| **Light and dark** | Posture tells the apps through the desktop settings, and tells Poise by colours | **Posture.** Poise only follows the colours it is given |
| **Colour of a wide-gamut screen** | Nothing. sway 1.12 can correct it with `color_profile --device-primaries` ([`output.c#L575`](https://github.com/swaywm/sway/blob/1654442acf5c8a8e6cace89a664510597921191f/sway/config/output.c#L575)) | **Poise**, later: only it touches every pixel. On an OLED, web colours are otherwise too strong (inferred; not measured on this laptop) |
| **An app that behaves badly** | A few tolerances in Poise | Fix the cause in the app or in satellite. In Poise only when the protocol leaves room for it, never by app name, with the reason and a test beside it. Hyprland had to remove old rules for JetBrains that did harm once the app was fixed ([JBR-9638](https://youtrack.jetbrains.com/issue/JBR-9638)) |

So the answer to "should we own those quirks in Poise?" is: **own what must be right for every app,
and nothing that depends on which app it is or on the time of day.**

## 5. Quirks: what makes hardware and apps just work

Sorted by how much it matters on this laptop and how often others hit it. "Read" means read in
source and not tried. 

### Poise has a fault or a gap

| What goes wrong | How others do it | In Poise | Size, and how to test |
|---|---|---|---|
| **Kernel memory leaks while a video or game is shown directly.** Every such frame from an app with explicit sync leaves one kernel object behind | Fixed upstream in smithay [`0d49747f`](https://github.com/Smithay/smithay/commit/0d49747f72b281eb5ecf7e61e221d55dcb8732c7), July 2025. A second leak at each resize: [`52a47d10`](https://github.com/Smithay/smithay/commit/52a47d1086ebf5dd74b7d354c4c9bd10efa963a5) | Has both: `BE/drm/scanout.rs:1318` and `:1944` call `export_sync_file`, which never frees it in the pinned smithay. How much memory: not measured | S. Play a fullscreen video for an hour, count the objects |
| **Hidden windows believe they are visible.** Chrome, Teams and web apps keep working on workspaces nobody sees | Mutter tells them after 3 s ([`window.c#L110`](https://gitlab.gnome.org/GNOME/mutter/-/blob/9214ce77d5273766ee94e0401964fa744e7d4b93/src/core/window.c#L110)); labwc and niri too | Offers `xdg_wm_base` 6 and never sends `suspended`. Chrome then turns its own guess off ([`wayland_frame_manager.cc#L706`](https://github.com/chromium/chromium/blob/8f638eb92eccd24308c06d9664a28ae639a59160/ui/ozone/platform/wayland/host/wayland_frame_manager.cc#L706), read for version 162; the laptop has 159) | S to M. Not for windows that are being shared or drawn in the overview |
| **The screen stays black or wrong after a dock change** | Hyprland tries lower modes, then 8 bits ([`Monitor.cpp#L703`](https://github.com/hyprwm/Hyprland/blob/eb2e20647629e210ea5e8add5a05ebc103a3fdd8/src/output/Monitor.cpp#L703)); sway solves all screens together ([`output.c#L834`](https://github.com/swaywm/sway/blob/1654442acf5c8a8e6cace89a664510597921191f/sway/config/output.c#L834)); wlroots listens to a lost link. [aquamarine#386](https://github.com/hyprwm/aquamarine/issues/386): +26, 48 comments, same kind of laptop with a dock | One try, no lower mode (`BE/drm/mod.rs:1611-1890`). A connector that is still connected is not read again, so another monitor on the same dock port keeps the old modes (`:1492`) | M. Virtual screen that refuses a mode; swap the monitor during sleep |
| **Workspaces come back to the wrong screen** | sway matches the port or the monitor ([`workspace.c#L773`](https://github.com/swaywm/sway/blob/1654442acf5c8a8e6cace89a664510597921191f/sway/tree/workspace.c#L773)); KWin by monitor id, then port; niri keeps a list ([`mod.rs#L759`](https://github.com/niri-wm/niri/blob/7ad955d730e45ebe9eb1401e8101018522630cbb/src/layout/mod.rs#L759)) | By port name only (`crates/poise-wm/src/state.rs:685-695`). The same monitor can have another port name the next day | S to M. Replug under another name in the harness |
| **A dead screen after sleep** | smithay [`e68923f2`](https://github.com/Smithay/smithay/commit/e68923f219e13770b165f9b44442b1c257f7f3ab) makes the mode again after sleep | Not in the pinned version; Poise calls that code at `BE/drm/scanout.rs:1078` | S, with the next row |
| **Chrome is thrown out, with all its windows** | Mesa 26.3.1 and later make some buffers a little too small on the newer Intel driver; the compositor must refuse them. Fixed in Mesa's main branch only ([`0d6029ef`](https://gitlab.freedesktop.org/mesa/mesa/-/commit/0d6029ef5d88c74a04dd537acdb095134402bbbf)), [KDE 529446](https://bugs.kde.org/show_bug.cgi?id=529446) | The same check, in smithay's `dmabuf/mod.rs:1187`. Not seen here so far; the reports are from other Intel chips | S: the Mesa patch in the NixOS config, and a clear log line when an app is thrown out |
| **Any app can take the focus** | KWin and Mutter want a real click or key behind the request ([`activation.cpp#L574`](https://invent.kde.org/plasma/kwin/-/blob/04a2ee8545bf1b09ca369ad3b398a965e3b47590/src/activation.cpp#L574)); niri marks the rest urgent ([`mod.rs#L909`](https://github.com/niri-wm/niri/blob/7ad955d730e45ebe9eb1401e8101018522630cbb/src/handlers/mod.rs#L909)) | Checks only that the request is under 10 s old (`BE/state/toplevels.rs:104`), and drops it when the window is not up yet | S. Accept key, press, touch and pen serials, or links stop raising the browser |
| **The pointer disappears beside the smaller screen** | wlroots and KWin keep it on a screen | Kept in one box round all screens (`BE/state/pointer.rs:367`). With 1440 px and 900 px high screens side by side there are empty areas above and below the laptop's | S. Pure function, easy to test |
| **SDL 3 games choose X11** | SDL wants `fifo-v1` ([`SDL_waylandvideo.c#L586`](https://github.com/libsdl-org/SDL/blob/4bfd37513cc099f79cda9b8cf3617351b3daf185/src/video/wayland/SDL_waylandvideo.c#L586)) | Missing. smithay has the module | M, with `commit-timing` |
| **File dialogs lose their window** | `xdg-foreign`, in GTK, Qt and Chrome | Missing. smithay has the module | S |
| **Typing with a second input field fails** | smithay [`ca932e04`](https://github.com/Smithay/smithay/commit/ca932e042fa9ad150605c150a86275b85f9ad5b3) | The pinned version tells only one of an app's fields | S, with the update |
| **No icons for web apps in panels** | `xdg-toplevel-icon` | Off because of a fault in the pinned smithay (`BE/desktop_compat.rs:112`) | S after the update |
| **A menu opens on the wrong screen or closes at once** | labwc places it by the menu's anchor ([`xdg-popup.c#L42`](https://github.com/labwc/labwc/blob/907c695a543679a5bc781327ad2a775213ac5d29/src/xdg-popup.c#L42)); sway [#6147](https://github.com/swaywm/sway/issues/6147), +68, 106 comments | By the corner of the parent window, else the primary screen (`BE/popups.rs`) | S. A window that hangs over two screens |
| **Dock events make apps crash** | wlroots hides a screen first and removes it 5 s later ([`global.c#L25`](https://gitlab.freedesktop.org/wlroots/wlroots/-/blob/9c05a3a16c4d7fcd96845a0d396320e13e1f2c77/util/global.c#L25)) | Removed at once (`BE/state/managed_outputs.rs:283`) | S |

### Worth a test, unknown today

- Chrome leaves fullscreen after 1.5 s, or puts the browser instead of the video in fullscreen
  (COSMIC [#2677](https://github.com/pop-os/cosmic-comp/issues/2677),
  [#1642](https://github.com/pop-os/cosmic-comp/issues/1642), +38).
- Firefox menus are gone after a monitor sleeps (niri
  [#3873](https://github.com/niri-wm/niri/issues/3873), +23, open).
- X11 apps die when a monitor goes off, or cannot be typed in: satellite
  [#239](https://github.com/Supreeeme/xwayland-satellite/issues/239),
  [#278](https://github.com/Supreeeme/xwayland-satellite/issues/278).
- Drag and drop leaves an Electron app dead (VS Code
  [#156723](https://github.com/microsoft/vscode/issues/156723), +74).
- GTK 4 apps lose dead keys such as ä and ~ without an input method (niri's
  [notes](https://github.com/niri-wm/niri/blob/7ad955d730e45ebe9eb1401e8101018522630cbb/docs/wiki/Application-Issues.md)).
- The screen freezes after sleep on this laptop's graphics driver
  ([KDE 529181](https://bugs.kde.org/show_bug.cgi?id=529181)): a kernel fault, nothing for Poise.

### Already right in Poise

Read in the code: windows hear their own screen's scale; idle inhibitors count only when seen;
gamma comes back after dark screens; a slow app delays the others at most 50 ms; a screen that was
turned off stays off after a replug; clipboard and popup serials are checked; fixed-size windows and
dialogs float; X11 starts late and again after a crash; the number of open files is raised; a busy
app gets a 16 MiB buffer under `poise-host`; panels learn of one focused window only; a finger or pen
is cancelled at the lock; showing a window directly is tested before it is done.

## 6. Upkeep: what the others learned

| Lesson | Evidence | For Poise |
|---|---|---|
| **Follow smithay's master, in small steps.** Releases are rare: 0.7.0 June 2025, 0.7.1 December 2026 with one fix | niri and COSMIC both pin a December commit; niri made about 21 updates this year ([`Cargo.toml#L40`](https://github.com/niri-wm/niri/blob/7ad955d730e45ebe9eb1401e8101018522630cbb/Cargo.toml#L40)) | Poise is on 0.7.1 plus one fix: about 18 months and 570 commits behind. Take the small fixes above now, then move to master as a project of its own (L: new handlers, new drag and drop), then update every month |
| **Offering a protocol version is a promise.** Apps change behaviour on it | Chrome and `suspended`, SDL and `fifo` (part 5) | Offer a version only when all of it works |
| **Screens that come and go cause the most crashes** | [KDE 504959](https://bugs.kde.org/show_bug.cgi?id=504959); labwc [#2914](https://github.com/labwc/labwc/issues/2914); KWin has a random hotplug test | Random plug, sleep and lid sequences in the harness |
| **A clean rewrite loses old workarounds** | Hyprland's own drawing layer after wlroots: [#6608](https://github.com/hyprwm/Hyprland/pull/6608) and the reports after it | Every workaround has its reason and a link beside it |
| **Risky graphics features stay off**, with a switch to try them | KWin's overlay planes ([`drm_output.cpp#L375`](https://invent.kde.org/plasma/kwin/-/blob/04a2ee8545bf1b09ca369ad3b398a965e3b47590/src/backends/drm/drm_output.cpp#L375)); niri keeps such switches outside its promise | As HDR and GLES now |
| **Plugins in the process break at every release** | Part 3 | No plugins |
| **Do not ship experimental protocols** | Chrome plans to drop `xx-session-management` for the final one | Wait for staging |
| **sway's new issues are a free test list** for an i3 tree | [sway issues](https://github.com/swaywm/sway/issues) #9361 to #9547 this autumn | Go through them at each release |

Protocols to watch: `ext-image-copy-capture` and `ext-data-control` replace sway's older ones, which
wlroots 0.20 calls outdated; keep both for now. `xdg-session-management` is final since April 2026
and Chrome has it on (version 162 read). `fifo`, `commit-timing`, `xdg-foreign`, `system-bell` and
`toplevel-tag` exist in the smithay Poise uses. `ext-workspace` exists in neither smithay version.
Picture in picture is still a draft.

## 7. Other people's machines

A second, shorter list, for the day others use Poise.

1. **More than one graphics card** (L). Poise uses the first and ignores the rest. Gaming laptops and
   docks with their own chip need it.
2. **Lower modes when the best one fails** (M, also in the top ten).
3. **`fifo`, `commit-timing`** (M): games choose Wayland, and Vulkan programs pace better.
4. **NVIDIA** (M, needs a machine): overlay planes off
   ([COSMIC](https://github.com/pop-os/cosmic-comp/blob/2b5c481f8bd4ad8d6b9cce6a8c2e6837204a544d/src/backend/kms/mod.rs#L1144)),
   early page flips
   ([niri](https://github.com/niri-wm/niri/blob/7ad955d730e45ebe9eb1401e8101018522630cbb/src/utils/vblank_throttle.rs#L1)),
   memory that grows ([niri's note](https://github.com/niri-wm/niri/blob/7ad955d730e45ebe9eb1401e8101018522630cbb/docs/wiki/Nvidia.md)).
5. **Mouse capture in X11 games** (M): lost in fullscreen is COSMIC's most discussed fault
   ([#1874](https://github.com/pop-os/cosmic-comp/issues/1874), +34, 103 comments).
6. **Repair after a graphics reset in GLES** (M). AMD cards reset more than Intel (inferred).
7. **DisplayLink docks** (S): no cursor plane
   ([COSMIC](https://github.com/pop-os/cosmic-comp/blob/2b5c481f8bd4ad8d6b9cce6a8c2e6837204a544d/src/backend/kms/mod.rs#L1153)).
8. **Two equal monitors** (S): the same name, model and number twice; niri had to handle it
   ([`tty.rs#L1075`](https://github.com/niri-wm/niri/blob/7ad955d730e45ebe9eb1401e8101018522630cbb/src/backend/tty.rs#L1075)).
9. **Steam's menus and windows** through satellite
   ([#156](https://github.com/Supreeeme/xwayland-satellite/issues/156)).
10. **Input settings for one device** (M), and drawing tablet buttons (M).

## 8. How this was made, and what is not known

- Read in source: niri, COSMIC, Hyprland, sway, wlroots, SwayFX, scroll, mango, labwc, river, KWin,
  Mutter, smithay, xwayland-satellite, and parts of Chrome, Firefox, GTK, Qt, SDL and Mesa. Research
  helpers read the others; the statements about Poise were checked against its code in a second step.
- Numbers of reactions and comments are from 25 December 2026. They say what people write about, not
  how often it happens. Hyprland moved wishes to its discussions, so its numbers are too low.
- Chrome was read at version 162 and Qt at 6.14 in development; the laptop has older ones.
- Not measured: the size of the leak, the battery that hidden apps cost, how late outside overviews
  are.
- Not looked at: dwl, Weston, Wayfire, the source of GNOME Shell, and trackers that need a login.
