# Release notes

Newest first. Each version starts with what you must do.

## What a version number means

Poise is young, so numbers start with 0. The middle number goes up (0.10 to 0.11) when something
may need a change from you. The last number (0.10.1) is for fixes only: your config, commands,
and `poise_features` names keep working. Anything removed or changed is listed under "What you
must do". Where possible, the old name keeps working or an error says what is wrong. Run
`poise --check-config` to catch it before you switch. What sway names follows sway; these rules
cover Poise's own names.

[Posture](https://github.com/meros/posture), the desktop shell made with Poise, checks features
by name ([PANELS.md](PANELS.md)) and never compares versions. You can update the two separately.
There is no release yet, and no tag: `main` is what you install, and you can
[stay on one commit](INSTALL.md#stay-on-one-commit). Fixes go into `main`; older commits get none, and no
support is promised ([../CONTRIBUTING.md](../CONTRIBUTING.md)).

## Not released yet

- **A window can open without taking the keyboard:** `no_focus [app_id="^signal$"]` in the config works as in sway: the
  windows that match open without the focus, so a chat that comes up does not get what you type elsewhere.
- **Programs such as `wlopm` turn screens off and on:** Poise now has the protocol that they use
  (`wlr-output-power-management`), beside `output <name> power off`. They also hear when a command or the lid turns a
  screen off.
- **A window can keep the screen awake although its app does not ask for it:** `for_window [app_id=".*"] inhibit_idle
  fullscreen` in the config works as in sway, for games and players. `focus`, `visible` and `open` work too. While the
  session is locked no rule counts. `get_tree` tells of it with `inhibit_idle` and `idle_inhibitors`.
- **Input methods:** When an app started, the app in front could hear a second time that you type into it. Now it hears
  so once. Poise is now tested with a real fcitx5, in Japanese and Chinese. A key that the input method took is not
  held for the window you go to next, and when the input method ends, no window hears that key come up. When an app
  closed the text field you wrote in, its other fields could stay without the input method. Now they work.
  so once. Poise is now tested with a real fcitx5, in Japanese and Chinese.
- **Vulkan on the processor takes over when the graphics card's Vulkan fails:** Until now that was OpenGL ES. It is
  slower, but needs nothing of the card that failed. If it cannot draw either, Poise ends with a reason and the login
  screen comes back. `renderer = "software"` chooses it, and the file `no-vulkan` now means it too. Virtual machines
  whose OpenGL the host accelerates now draw on the processor.
- **A floating window that you move or resize stays in front:** With `floating_modifier` it was in front only while you
  held it, and then went back behind the others. Now it stays in front and gets the focus, as in sway.
- **A button on the side of a pen comes up where you pressed it:** When you held it while the pen went from one window to
  another, the first window never heard that you let it go, and the next one heard only that. Apps now also hear the
  right serial number of a pen, so what you have set up for a pen in a drawing program may need to be set up once more.
- **Discord and Steam stay open over a live switch:** Some packages start an app so that it is killed when the
  program that started it ends, and that was Poise. Now no app belongs to Poise. An app that the build before
  started still closes at the first switch to this one.
- **A part of a window changes its fade and its colours together with its picture:** When an app drew a part of its
  window anew, such as a video in a browser, and said how it fades or what its colours mean, that could show one
  picture too early. Now it comes with the picture that it is for.
- **Unplugging a screen closes no app:** An app that asked for a screen in the moment it was unplugged lost its
  connection, and with it its windows. Now it gets a screen that says nothing.
- **A screen changes in one step for apps:** When you changed the mode, the place and the turning of a screen at once,
  apps heard of sizes in between that it never had, and could draw for them.
- **The screen stays on as long as anything asks for it:** When two parts of an app kept the screen on for the same
  window and one of them stopped, the screen could turn off although the other still asked. Now it waits for both.
- **A busy app is no longer closed when much happens at once:** Without `poise-host`, as when you try Poise in a
  window, an app that stood still for a moment under a fast mouse could lose its connection, and with it all its
  windows. Now Poise keeps what the app has not read yet.
- **HDR comes on together with its picture:** The mode, the colours and the picture reach the screen in one step. If the
  screen or a dock refuses HDR, the picture stays as it is and does not blink. Before you go to a console, a screen in
  HDR goes dark and the console shows in ordinary colours. To try HDR without turning the screen off for it, also after
  a sleep, send `poisectl poise_hdr_switch direct` ([HARDWARE.md](HARDWARE.md#hdr)).
- **Night light changes the colours without a hitch:** A new colour temperature goes to the screen together with the
  picture, and Poise no longer stands still for it. A card with a finer colour table gets finer steps. If you log in
  after another desktop that left its own colours in the card, they are gone with Poise's first picture.
- **A floating window fits what its app draws:** When an app makes its window larger or smaller by itself, as a dialog
  does for "Details", the frame, the shadow and the clicks follow, and a dialog in the middle stays there. Before, they
  kept the old size. A tile keeps its place, and a size that you or your config chose stays until the app changes it.
- **A click on what an agent asks for stays there:** It went to the window below the line, and so did the wheel. Now it
  does nothing: only your keys answer. With the overview open, a picture below the notice about the config no longer
  lights up while the click goes to the notice.
- **Menus stay on the screen:** When a window moves while its menu or list of suggestions is open, the menu moves along
  and keeps inside the screen, if the app asks for that. Before, a part of it could end up off the screen.
- **Menus get the keys themselves:** While an app has a menu open, that menu has the keyboard, as in GNOME and KDE, and
  its window has it again when the menu closes. Before, it stayed on the window, and an app could miss keys in its menu.
- **What a share hides stays out of your own picture:** With the OpenGL renderer, the covers over private windows in a
  screen share could show on your own screen until something changed there. On a screen in HDR, a share also made Poise
  do much more work for each picture.
- **Parts of a window lie in the right order:** Where an app puts its video or page below its window, that covered the
  buttons and subtitles on top of it, and of two parts the wrong one was in front.
- **A part of a window goes with the part it is in:** When an app hid a part that has other parts in it, those stayed on
  the screen and took clicks.
- **Parts of a window move in step with it:** Where an app shows a video or a page in a part of its own, that part could
  be in the wrong place until it drew again, or move before the rest of the window was ready.
- **Pictures that an app turns itself are upright:** Some games and video players hand over their picture turned or
  mirrored, mostly on a turned screen. Poise now shows it the right way round, also in screenshots and shared windows.
- **An app that opens a menu at a point is no longer closed:** Poise took a menu that belongs to a single point, and not
  to a button or a line, for a mistake, and closed the app with all its windows. Now the menu opens at that point.
- **An app knows that you drag its window:** While you move or resize a floating window, its app is told that the pointer
  left it, as in sway, and that it is back when you let go. Before, the app heard nothing until the drag was over.
- **Keyboard and mouse no longer stay dead after a quick console switch:** When you went to a text console and back within
  a moment, mostly right after a sleep, Poise could lose every keyboard, mouse and touchpad until it was started again.
  Now it notices and opens them again by itself. It needs no new login.
- **Alt+Tab:** `bindsym Mod1+Tab poise_window_switcher next` goes to the window you used last, on any workspace or
  screen, and another tap returns. Hold `Alt` and your windows show in a row with live pictures. With `next workspace`
  only those of this workspace do, and with `next stay` the row needs no held key. It has no default key.
  [How it works](SETTINGS.md#the-window-switcher)
- **Small pictures of terminals keep up:** An app that draws in shared memory, as many terminals do, could stand still in
  the overview while it went on in its window.
- **The overview opens evenly:** With many large windows, a fast screen could miss a refresh as it opened.
- **Names on what you find in the overview:** When you type, every match shows its name on its picture. A shared screen
  no longer shows what you type there, nor whether a private window matches. See
  [OVERVIEW.md](OVERVIEW.md#type-to-filter).
- **Bars hear about a new workspace:** A new workspace sends the `workspace` event `init`, as in sway. Bars that wait for
  it, like the one of Dux Shell (DankMaterialShell), now show each workspace at once.
- **An app can no longer end Poise with a bad request:** Some requests with a wrong size, format or object, or about a
  monitor that was just unplugged, stopped Poise, and without `poise-host` the whole session. Now at most the app that
  sent one is closed. If an app still ends Poise twice in a row, `poise-host` closes that app and keeps the session; this
  part works after your next login. See [when a build is bad](LIVE_SWITCH.md#when-a-build-is-bad).
- **Poise's own code now drives the screens,** in place of Smithay's. Tried on virtual screens and on one Intel laptop
  with two screens. Not tried: NVIDIA and AMD cards, and sleep and wake on a real screen. If a screen stays dark, press
  Ctrl+Alt+F2, log in and run `WAYLAND_DISPLAY=wayland-1 poise-host ctl back`, which returns to the build before with
  your apps open.
- **Graphics cards need atomic commits:** Poise no longer runs on drivers without them, such as `radeon` for old AMD
  cards. It then ends with a sentence that names the card, and the login screen comes back. How to check yours:
  [HARDWARE.md](HARDWARE.md#support).
- **Mirrored screens show the right way round:** `output <name> transform flipped`, and the three others that mirror,
  no longer show an unturned or wrongly turned picture on a real screen.
- **Fewer screens that stay dark:** Some graphics cards accept a screen's resolution and then refuse the first picture,
  mostly with several large screens or a dock. Poise now tries simpler kinds of picture first, and then a lower
  resolution, until the screen lights up. The log says what was refused.
- **The scratchpad in the overview:** Windows that you put away stand in a row below the workspaces. Click one to
  bring it to you, drag it onto a workspace to make it a tile, or drag a window onto the row to put it away. See
  [OVERVIEW.md](OVERVIEW.md#windows-that-are-put-away).
- **A switch for hardware overlays:** `output * overlays off` keeps videos off the graphics card's extra layers, for
  cards that change colours or flicker with them. With NVIDIA's own driver they are off unless you turn them on.
- **Jump to the window that asks for attention:** `bindsym Mod4+x [urgent=latest] focus` works, as in sway, also when
  the window is in the scratchpad. `oldest` takes the one that has waited longest.
- **A screen comes back after its cable had trouble:** When a long cable, dock or adapter loses the connection for a
  moment, Poise sets the resolution again instead of leaving the screen without a picture. If that fails again within 30
  seconds, it takes a lower one until you plug the screen in again.
- **Fewer long freezes when memory is short:** On Intel graphics, a program that nobody sees can stop the whole
  screen while its memory comes back from the disk, probably for seconds. Poise now lets go of the pictures of windows that
  it has not shown for a while. A window that is on the screen can still cause such a freeze.
- **Take a key away from a shared config:** `unbindsym`, `unbindcode` and `unbindswitch` work, as in sway. After an
  `include`, `unbindsym Mod4+x` removes that binding; its flags must be the same. One that finds nothing is an
  error, as in sway.
- **When the computer is overloaded:** After a sleep with little free memory, Ctrl+Alt+F3
  could do nothing, and Poise was stopped although it worked. The console switch no longer waits for a
  slow Poise or a slow logind, and Poise is restarted only when it hangs. When something stands still
  for a second, the log says what. **Most of this is in `poise-host`, which changes only at your next login.** See
  [when a build is bad](LIVE_SWITCH.md#when-a-build-is-bad).
- **Titles that say more:** `title_format "%app_id: %title"` works, as in sway, and follows the app. Markup in it, such
  as `<b>`, is left out. With a `title_format`, `get_tree` now has the app's own title in `name`, as in sway.
- **HDR after a restart of Poise:** One hang no longer turns HDR off if it had worked before. When it does stay
  off, after a crash, a box on the screen says so and how to get it back.
- **The bar when you switch to something fullscreen:** The workspace that comes now covers the bar, and one that
  goes uncovers it, as when a window becomes fullscreen. Before, the bar stayed on top and was gone from one
  frame to the next. It follows your fingers in a swipe, and stays away between two fullscreen workspaces.
- **Blur for apps and panels that ask for it:** Poise speaks `ext_background_effect_v1`. Shells such as Noctalia, and
  apps that use it, get a blur behind their translucent parts without a line in your config. `layer_effects` with
  `blur disable` turns it off for one panel ([PANELS.md](PANELS.md#wayland-protocols)).
- **Tabs and title bars take a whole style:** `poise_style title` sets their corners, edge, room, font and size too,
  not only colours, and `material none` draws the strip of tabs without glass, which saves graphics work. If you
  set a font or a size for all parts with `poise_style *`, titles now have it as well. Panels ask for
  `title_styles` ([PANELS.md](PANELS.md#title_styles)).
- **Tabs in your colours:** `poise_style title.current` and `title.focused` give the tab that shows a fill and a
  text colour. The title bar of a floating window now takes the `fill` of `poise_style title`. See
  [LOOK_EDGE.md](LOOK_EDGE.md).
- **A guide for Noctalia:** [NOCTALIA.md](NOCTALIA.md) sets up this desktop shell on Poise, and gives the windows the
  colours of its theme.
- **The pointer over X11 apps:** It was half as large as elsewhere on a screen at scale 2 (Steam, for one). It now
  has the same size over every app and at every scale. A pointer that an app draws itself, such as a game's
  crosshair, keeps its size, and its hot spot is right. The pointers of Wayland apps follow the scale that the app says.
- **Windows programs in the right size:** Programs in Wine and Proton, such as the start window of a game, were half
  as large as they should be on a screen at scale 2. Poise now enlarges their windows. Fullscreen games keep every
  pixel. For another X11 app that is too small, set `POISE_X11_ENLARGE=1` for it
  ([TROUBLESHOOTING.md](TROUBLESHOOTING.md)). This works after your next login, not after a live switch.
- **A tile that you moved once:** It no longer gets a shadow each time a window opens, closes or changes size
  beside it. It has one only while it goes where you sent it.
- **Less work for each picture of an app:** Builds of 29 December worked out the scene twice for each.
- **Many live windows without Vulkan:** With the GLES renderer, ten videos of apps that draw in shared memory, as in
  the overview, could play with fewer frames than they have. Now they play in full.
- **An app's own window buttons:** Maximise and minimise work on every floating window, also for X11 apps such as
  Steam, whose close button minimises too. A minimised window goes to the scratchpad, and a taskbar or
  `scratchpad show` brings it back. Tiles stay where they are. For X11 apps this works after your next login, not
  after a live switch. See [LAYOUTS.md](LAYOUTS.md#floating-windows).
- **Colours of video:** Apps can say how the colours of their video are coded
  (`wp_color_representation_manager_v1`). A video that says nothing is now read as BT.709 instead of BT.601, as in
  other desktops, so its colours change a little.
- **Windows that go to the scratchpad:** With a panel that shows them, such as Posture, a window goes to its mark
  there when you put it away, and comes out of it. Its title bar now goes with it. A panel of your own can say
  where its marks are ([PANELS.md](PANELS.md#put_away_marks)).
- **News for panels:** Poise tells a panel in a few words what a command did, such as another layout for the
  workspace, so that it can show them for a moment. See [PANELS.md](PANELS.md#news_event).
- **Keys that show nothing do nothing:** In dwindle, master-stack and scrolling, `split` and `layout tabbed`
  changed the hidden manual tree, and you met the result when you went back to `manual`. Now they change
  nothing there, and `swaymsg` says why. `swap` and `move container to mark` leave that tree alone too, and
  `poise_layout` fails behind a fullscreen window. Tabs that are seen, as in a floating group, work as
  before. See [change the layout](LAYOUTS.md#change-the-layout).
- **Beside GNOME, Plasma or COSMIC:** The NixOS module no longer replaces the portal settings of another desktop.
  Before, screen sharing and file choosers there could stop working when you turned Poise on.
- **NVIDIA on NixOS:** Poise forced Mesa's OpenGL also where NVIDIA's driver is installed. It now takes the
  drivers that the system lists. Still untested on a real card.
- **Without NixOS:** `poise --nested` starts on distributions whose OpenGL setup does not name Mesa, where
  it ended with an EGL error. [INSTALL.md](INSTALL.md#without-nixos) has the steps for a login, tested on Ubuntu.
- **NixOS options:** `programs.poise.extraConfig` adds settings for everybody without a config, and
  `programs.poise.portal.enable` leaves the portals to you. With `services.pulseaudio` the system builds again.
- **GDM on NixOS:** GDM left Poise out, or came straight back after the password, because it looked for `poise`
  where NixOS does not put it. It now offers Poise, and starts it when it is the only session.
- **Poise with your own nixpkgs:** `overlays.default` builds Poise with the packages it is added to. Before, it
  brought the ones from Poise's own flake along.
- **Your keyboard layout, without a config:** Poise uses the layout that the computer is set to, where it always
  used the American one. With a config of your own nothing changes.
- **The pointer follows the focus:** When a key or a command takes the focus to another screen, the
  pointer goes along, as in sway. `mouse_warping none` keeps it where it is, as before, and
  `container` moves it to each window that gets the focus.
- **A video as the wallpaper costs less:** Only the part of it that shows between the windows is drawn again,
  and a video that windows cover is not asked for more pictures, so its player rests.
- **Tabs out of the browser:** Drag a tab out of Chrome, or another app that can do it, and it is a window that
  follows the pointer. Drop it where a tile can go, or on a row of tabs to put it back. See
  [a tab dragged out of an app](LAYOUTS.md#a-tab-dragged-out-of-an-app).
- **Pins:** `poise_pin` keeps a workspace, or a part of a window, in sight as a small live picture.
  Click it to go there, drag it to move it. See [PINS.md](PINS.md).
- **Workspace titles:** The overview and the switcher leave out the last word of a title when the key beside it
  says the same: "Mail m" with the key M is "Mail".
- **Fullscreen on all screens:** A window made fullscreen on all screens inside a fullscreen container
  leaves that container fullscreen, as in sway: it covers its workspace again afterwards.
- **Taskbar clicks:** A click on a window hidden in the scratchpad shows it, and a floating window that
  comes forward, by a click or because its app asks, is raised above the others, as in sway.
- **Small differences from sway, gone:** `resize set` works on a fullscreen window and sets its tile.
  A window that `swap` brings out of the scratchpad gets the focus, not the split it comes into. With
  a whole workspace focused, a new window opens beside the window that you used last, and
  `move workspace to output` to the output where it is already focuses that window.
- **A tile moved to a floating window:** `move container to mark` with the mark of a floating window made the
  tile float almost too small to see, in the corner of the screen. It now stays where it is, a little smaller.
- **Push-to-talk and other shortcuts of apps:** An app can have keys that work while you use another one.
  Poise asks you first. See [GLOBAL_SHORTCUTS.md](GLOBAL_SHORTCUTS.md).
- **Bindings for mouse buttons:** `bindsym` and `bindcode` take mouse buttons and the wheel, as in sway:
  `bindsym --whole-window $mod+button4 workspace prev`. If your config has such lines, they did
  nothing before and work now. A button that does not exist, such as `button10`, is an error.
- **Tabs to tiles and back:** A window that was behind a tab now fades in on its tile, and fades out
  there on the way back, instead of flying between the two. It comes in as it goes, backwards, so that you
  see it while the other window still makes room. So does a window from the scratchpad. When you change
  your mind halfway, it turns round where it is.
- **Style of Poise's own parts:** `poise_style`, or `[appearance.parts]`, sets the colours, corners, font
  and glass of pins, notices, tags and the labels of the overview and the switcher. A panel can send it.
  See [the parts beside the windows](SETTINGS.md#the-parts-beside-the-windows).
- **Reduced motion:** `poise_reduced_motion on` puts everything in its place at once, and `off` gives
  your own animations back. What your fingers or the pointer hold still follows them. A panel can send
  it. See [Reduced motion](SETTINGS.md#reduced-motion).
- **For panels:** Tags have the glass `tab-strip`, as titles do. Before, they took over the glass of a
  surface named `posture-bar`.
- **Workspaces come in from the right place:** In the overview and the workspace switcher, a workspace
  that was out of sight no longer starts from where it was last. What you see never jumps when you
  interrupt a motion with a key or with your fingers.
- **Title bars:** When the bar of a floating window comes or goes, its title and buttons slide with
  it as one strip, cut off at the window's upper edge. They no longer fade, shift or vanish early.
  The window keeps its round corners all the way. Before, the upper ones were square for a moment and then
  showed a hole, while the bar was lower than the corner is round.
- **HDR after sleep:** a built-in OLED screen with `hdr on` stayed black after sleep until you went to
  another console and back. After a sleep the screen now shows SDR first, and HDR about a second later.
- **Windows in the scratchpad can call you:** One that asks for attention is marked urgent, or shown
  with `focus_on_window_activation focus`. Programs now get the `window` event `urgent`, as in sway.

## 0.10.0

**Not released:** there is no tag or download for this version. What it describes is in `main`.

This will be the first release of Poise, a tiling Wayland compositor for Linux written in Rust
that reads a sway config. It is for people who like sway's keys and config and want updates
without logging out, a calm look, and an overview. Poise is not a full desktop: panels, a
launcher, and a lock screen are separate programs. Tested with Posture 0.1.0. Earlier builds
from `main` showed version 0.9, which had no tag.

### What you must do

New users can skip to "Install, and go back". If you ran a build that says 0.9.0:

1. **Log out and in once:** Do this after updating so the new `poise-host` runs. Until then,
   switching while the screen is locked is refused; all else comes with `poise-host ctl switch`.
2. **AI agent socket:** The socket is off by default now. Add `poise_ai_socket on` to your config
   if you use it.
3. **Check your config:** Run `poise --check-config`. It exits with status 1 on a bad line, and
   `poise-host ctl switch` then refuses to switch.
4. **Touchpad three-finger swipe:** Three fingers up opens the overview. Remove it from tools like
   libinput-gestures, or keep it for apps with `unbindgesture swipe:3:vertical`.
5. **`input` blocks:** `input *` reaches touchpads now, and one device's rule no longer reaches
   others of its kind. Check your `input` blocks. [Input](SETTINGS.md#input-output-and-seat)
6. **Scripts:** Commands that did nothing and said "done" now fail and say why (for example
   `inhibit_idle`, or a `mode` that does not exist). `[criteria] move workspace to output` now moves
   the workspace of the window that matches, as in sway. It moved the focused workspace before.
7. **Debug commands:** `poise_debug_dump` and `poise_inspect_*` are gone. Use
   `poisectl debug <part>` instead, such as `poisectl debug dump`.
8. **Links in Alacritty:** Links only mark the browser urgent, as Alacritty sends no token. A small
   script helps: [who comes forward](SWAY_PARITY.md#focus-requests-and-where-apps-open).
9. **Window look settings:** `opacity`, `border pixel <n>`, and `gaps` do what they say now. A
   config that sets them can look different.

### What you get

- **Sway config and `swaymsg`:** Your sway config and `swaymsg` work. Run `poise --check-config`
  to see what does not apply.
- **Updates without logging out:** Switch to a new build while apps stay open. If it fails, the old
  one comes back by itself. `poise-host ctl back` returns to the old one when you want.
- **Workspace overview:** View all workspaces as live pictures with three or four fingers up, or
  `Super+Tab` when you have no config of your own.
- **Layouts and snapping:** Use sway's manual tree, a dwindle layout as in Hyprland, a master-stack
  layout, or a scrolling strip per workspace, plus window snapping.
- **Look:** A coloured focus ring, shadows, and glass tabs.
- **Private windows:** Mark windows as private to keep them out of screen shares.
- **AI agent socket:** An optional socket for AI agents, off by default.

### What it needs

- **System:** Linux on x86_64 (aarch64 builds, not tested). Tested on NixOS.
- **Nix with flakes:** There is no binary cache, so Nix compiles Poise on your computer.
- **Graphics and session:** A graphics driver with OpenGL ES 3, plus systemd and logind or seatd.
- **Kernel:** Linux 6.8 or newer keeps the picture still during a switch.

### Known limits

- **Tested hardware:** Tested on NixOS with Intel graphics (Lunar Lake, `xe` driver), a 2880x1800
  screen at 120 Hz and an external 4K screen, and in virtual machines. AMD, NVIDIA, and other
  distributions are not tested.
- **One graphics card:** Screens connected to a second graphics card stay dark.
- **HDR:** Off by default, because a built-in OLED screen has shown both a right picture and a black
  one, and the cause is not known. Not tested on external screens. [HDR](HARDWARE.md#hdr)
- **OpenGL ES is slower than Vulkan:** Vulkan is the default on a real graphics card, and OpenGL ES
  draws where Vulkan cannot. In most scenes it needs more graphics time. It can drop many frames
  while several apps that draw in shared memory, not on the graphics card, change their picture at
  the same time, such as ten small videos in a panel. Seen with Intel graphics, where the driver
  sometimes takes over 40 ms for one picture; others were not tried. Vulkan did not do this in the
  same test. [How to choose](HARDWARE.md#choose-the-renderer)
- **Short freezes:** At times the picture stands still for 1 to 5 seconds while Poise waits for the
  graphics driver. Seen a few times with Intel graphics, mostly while the computer was busy. The
  cause is not known yet. The log says what a frame of 250 ms or more waited for, so a report with
  those lines helps. [What the lines mean](internals/RENDERING.md)
- **Variable refresh rate, touch, and pens:** Not tested on real screens yet, only with simulated
  ones.
- **Screen sharing during switches:** Screen recordings and shares stop at a switch and must be
  started again.
- **Missing features:** No colour profiles, zoom, screen reader, on-screen keyboard, or touchscreen
  gestures. `bar` blocks do nothing; Waybar works.
- **More details:** See [HARDWARE.md](HARDWARE.md), [SWAY_PARITY.md](SWAY_PARITY.md), and
  [ROADMAP.md](ROADMAP.md).

### Install, and go back

[INSTALL.md](INSTALL.md) has the steps.

`poise --nested --exec alacritty` tries it in a window first. Keep another session in the login
screen.

To go back, run `poise-host ctl back` to return to the previous build with your apps open, or
`nixos-rebuild switch --rollback` for the next login (`nix profile rollback` in a profile).

### New since 0.9

#### Windows and layouts

- **Who comes forward:** An app comes forward only when you did something for it: a clicked link, a
  notification, the launcher. Others are marked urgent.
- **Launch workspace:** An app opens on the workspace where you started it, even if it starts
  slowly and you have already moved on.
- **Workspace switcher:** `bindsym $mod+Tab poise_workspace_switcher next` shows your workspaces in a
  row, the last used first. A tap goes back one, and nothing switches until you let go of the
  modifier. It has no default key. [How it works](SETTINGS.md#the-workspace-switcher)
- **Gaps:** Works as in sway, with per-side, per-workspace, negative, and plus/minus/toggle gaps.
- **Master-stack:** `poise_layout stack_zoom toggle` shows the windows beside the master zoomed out,
  and `poise_layout promote` makes the focused window the master. Neither has a default key. X11
  apps look less sharp when zoomed out. [How it works](LAYOUTS.md#zoom-out-the-stack-and-promote)
- **All layouts but the manual one:** `focus` and `move` go to the window that is there, so in
  master-stack `focus left` goes from the stack to the master. `focus next` and `focus prev` go through
  all windows and around. A step and the step back bring everything back. `move` goes for the whole
  group after `focus parent` when its windows lie together. A layout starts with the order that the last
  one had, and the manual tree is as you left it. [How a layout works](internals/LAYOUT_ENGINE.md)
- **Fixed in the layouts:** Members of a tabbed group are all shown in master-stack, dwindle, and the
  strip; their places were empty. `move` no longer changes which window is fullscreen. A window of the
  strip starts to float where you see it. Focus from another screen enters at the edge it comes over.
- **Dwindle:** `poise_engine dwindle` tiles by itself: each new window takes half of the focused
  one, along its longer side. `poise_layout preselect left` picks the side of the next one. It has
  no default key. Before `ctl back` to an older build, set those workspaces to `poise_engine
  manual`, or all windows are laid out anew. [How it works](LAYOUTS.md#dwindle)
- **The look Retro works everywhere:** `poise_look retro` shows the focus, what wants attention, signs,
  drags, resizing and the overview, with sharp lines at every scale. A window's menu opens from its
  box, with the right button on a title or a tab, and with `poise_window_menu`. It has only what
  works; "Minimize" sends the window to the scratchpad. The width of `default_border`, the size in
  `font`, `title_align` and dimming count. [The look Retro](LOOK_RETRO.md)
- **Drag a tab without the modifier:** So its window leaves the group, in both looks. In Retro the title
  of a tile does the same. The wheel over tabs works in Retro too.
- **`border pixel` on a tile:** It has no title bar then, as in sway. That shows in Retro only.
- **Title bars on floating windows:** A floating window whose app leaves it to Poise has a title bar in
  the look `edge`, with maximise and close. Apps with a bar of their own, such as Chrome, keep it, also
  as tiles; no window has two. `default_floating_border pixel` turns the bars off, and `border pixel`
  does it for one window. Tiles look as before. [How it works](LOOK_EDGE.md#title-bars)
- **Zoom any window:** Hold `Mod4+Ctrl` (your `floating_modifier` and Ctrl) and turn the wheel to zoom
  the window below the pointer in its place; a middle click takes it back. As a command:
  `poise_window_zoom +10|-10|<percent>|reset`. No default keys.
  [How it works](LAYOUTS.md#zoom-any-window)
- **Floating desktop:** `poise_engine floating` opens new windows of a workspace floating, in the size that
  the app asks for. `poise_maximize` fills the screen with a floating window and puts it back; a double
  click on its title bar does the same. No default keys. [How it works](LAYOUTS.md#floating-desktop)
- **Resize floating windows by their edges:** Without a modifier, from just outside the border.
- **Resize tiles with the mouse:** Drag the edge between two tiles, or the corner where edges meet.
  Super and a right-drag inside a tile moves its nearest edges. A double-click makes both sides
  equal, and Esc puts the sizes back. [How it works](LAYOUTS.md#resizing-tiles-with-the-mouse)
- **No holes while you resize:** A window whose app is slower than your hand repeats its last row and
  column of pixels until the app has drawn the new size. The wallpaper no longer shows through there.

#### Look and motion

- **The look as commands:** Every setting of the look works as a command too, and many for one
  window: `for_window [app_id="mpv"] opacity 0.9`. A command holds until a reload.
  [All settings](SETTINGS.md)
- **The `edge` look and dimming:** `default_dim_inactive 0.15` darkens unfocused windows. Settings
  unique to `edge` live in `poise_edge { ... }`. [The look edge](SETTINGS.md#the-look-edge)
- **Renamed `retro` look:** The look `win31` is now called `retro`; the old name still works.
- **Workspace motion:** A switch fades one workspace out and the next one in, a little smaller below
  it, and keys go there at once. Moving a workspace between screens is one motion. Use
  `poise_edge { animation move off }` for a cut. Animations step evenly when the computer is busy.
- **Windows move as one:** A window's place, zoom, border, corners and titles, and the scroll of its
  workspace, wait for slow apps together and then move together. A tile goes straight to its place
  after a resize key: it swung past it before. `stack_zoom` and `poise_window_scale` grow or shrink
  the content in a frame that stands still. The same change looks the same at any refresh rate.
- **Two moving screens:** When two screens move at once, a frame can wait for one of the other
  screen that is due sooner. The gain is small: in a test at the lowest graphics speed, a 120 Hz
  screen got a new picture at 63 % of its refreshes instead of 59.5 %, and a 60 Hz one at 97.8 %
  instead of 98.5 %. At full speed nothing changes. `POISE_URGENT_FIRST=0` turns it off.
  [What it gains](internals/PERFORMANCE.md#is-motion-smooth-on-a-real-screen)

#### Overview and touchpad

- **Live overview:** View all workspaces as live pictures, drag windows between them, or type to
  find a window. [Overview](OVERVIEW.md)
- **One empty place in the overview:** Each screen has one, always the last. The empty workspace you
  come from is that place, so the grid looks the same as from a workspace with windows.
- **Moving windows by key in the overview:** Your keys for `move left|right|up|down` take the marked
  window through the workspaces in the order they are shown, and to the next screen only after the
  last one. You stay where you are. The window flies straight there, and comes in on the side it
  came from: first when you go right, last when you go left. [How it works](OVERVIEW.md)
- **Focus keys in the overview:** Your keys for `focus left|right|up|down` move the mark from the
  marked window, as the plain arrows do. `move workspace to output` by key takes the workspace of
  the marked window.
- **Overview of workspaces that scroll:** They are shown whole, in wider pictures, instead of cut to
  what the screen shows. Every window along them can be picked, dragged and dropped beside.
- **Translucent windows in the overview:** They are as see-through there as on their workspace.
  Before, they were more see-through.
- **A window in the hand stays there:** Drag a window and open or close the overview, or swipe to
  another workspace: it stays under the pointer, and lands where you let it go. In a swipe that is
  the workspace you see below it. [How it works](internals/ENGINE_AND_SHELL.md#who-has-the-pointer)
- **Commands in the overview:** A held key, a tap, a gesture and a lid switch now act on the marked
  window, as keys do. They acted on the focused one.
- **Gestures:** Choose what follows your fingers. [Gestures](SETTINGS.md#touchpad-gestures)
  Example: `bindgesture swipe:3:horizontal poise_follow workspace`; `unbindgesture` works too.

#### Screens and power

- **Hidden windows:** A window that nobody sees is told so after three seconds, so that its app can
  rest. Apps on a screen that is off do not draw. [How](SWAY_PARITY.md#windows-that-nobody-sees)
- **Docks and display modes:** Workspaces follow their monitor when a dock changes its connector
  name. A mode the graphics card refuses no longer leaves the screen dark.
- **A workspace you move to another screen stays there:** Holding the key a little long no longer
  brings it back, and a nudge of the mouse no longer takes the focus back to the old screen. `move
  workspace to output <direction>` stops at the last screen instead of going round as in sway.
- **Windows that open at once:** `poise_keep_ready alacritty` starts a terminal ahead of time, and the
  key that runs `alacritty` then shows it with its prompt, about 10 ms after the press instead of some
  hundred. Off until you ask for it. [How it works](SETTINGS.md#windows-that-open-at-once)
- **Fullscreen video:** A window that fills the screen, such as Chrome or mpv, can go straight to
  the screen without being drawn, which saves work. Seen on an external 4K screen only.
  [When, and why not](internals/RENDERING.md)
- **HDR test command:** `output <name> hdr try` turns HDR on for 15 seconds, then turns it back off
  unless you keep it.

#### Input

- **Per-device input settings:** `input` matches one device, `type:`, or `*` in config and
  commands, so two keyboards can use different layouts. Tested with simulated devices only.
- **Pointer:** Cannot leave the screens. Off by default, it can hide while typing or after a time:
  `seat * hide_cursor when-typing enable` and `seat * hide_cursor 3000`.

#### Config and commands

- **Config errors:** Show on screen with file, line, and cause. A bad reload changes nothing, and
  unreadable files do not block Poise. [When a line is wrong](SETTINGS.md#when-a-line-is-wrong)
- **Out-of-range values:** An out-of-range value reports an error and keeps the old value.

#### Panels and screen sharing

- **Private windows:** Hide windows from shares with `for_window [app_id="..."] poise_private on`.
  Others see a grey area. [What it can and cannot do](PRIVATE_WINDOWS.md)
- **Panel features:** Panels can ask what Poise can do with `poise_features`.
  [Interfaces for panels](PANELS.md)
- **Live panels and lifecycle:** Panels can show live windows drawn by Poise at full speed, and a
  panel closes with its screen as in sway.

#### Install and updates

- **NixOS module:** Enable Poise with `programs.poise.enable`. With no config, Poise binds keys for
  installed programs and shows a note naming them.
- **Bug reports:** `poisectl report` creates a single bug-report file kept on your computer.
- **Locked switch:** A live switch works while the screen is locked, and the screen stays locked.

#### Fixed

- **Frozen windows:** Chrome no longer freezes at times after a change of look or window size.
- **Slow programs:** A program that takes long to draw its picture holds back only its own window.
  Before, the whole screen waited for it, unless the program used explicit sync.
- **Undo a resize:** `poise_undo` takes back a resize of tiles that ended because the overview opened
  or a swipe began. It was kept, but could not be undone.
- **A lock gives back a floating window** that you drag at that moment, as it did with a tile.
- **`retro` system menu:** Escape, the arrows and Enter work in it.
- **`retro` title bars:** The title bar of a floating window hides the tiles behind it from the
  pointer: it does not resize or move them any more.
- **Swap:** `swap container with` works between two windows of a scrolling strip. It did nothing.
- **Video players:** `mpv` at scale 1 and `ffplay` on some scaled screens now open their window.
- **X11 apps:** They no longer fail to start at times, and their menus no longer stay away.
- **Ended programs:** Programs that exit no longer stay in the process list.
- **Touch after crash:** Apps keep touch if Poise crashes right after a touchscreen is added.
- **HDR brightness:** Brightness keys now work while a screen is in HDR.
- **Unknown app values:** An unknown value from an app no longer ends the session.

## 0.9 and before

Version 0.9 (24 December 2026) had no tag or release. It brought updates without logging out by
default, Vulkan, layouts that change in one piece, snapping, and touch and pen.

If your config is from before 0.9: the `fx` look is gone and gives `edge`; `tab_bar_height` and
`unfocused_border` are gone from the TOML file; `output <name> transform 90` and `270` now turn
the same way as in sway (before, they turned the other way round); many AI agent commands are
gone, and an old name says so. The details are in the git history.
