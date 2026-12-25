# Poise and Posture for other people

Research of 25 December 2026, for the owner's question: how do we make the pair something other
people can run and enjoy, what has to happen, and where are the gaps?

Read: Poise `d0e07864`, Posture `f8e4af8`, and the owner's own setup. Nothing was built or
run. "Works" below means that the code and the project's own tests say so, not that a stranger tried
it. [What was not checked](#what-was-not-checked) is at the end.

## What the owner decided

On 25 December 2026, after this report:

- **How far:** a small public preview, stage (b).
- **What first:** the pair together, not Poise alone.
- **Poise becomes public** when 0.9 is live, without an announcement.
- **Time:** a fixed small number of hours a week.
- **AI:** off by default for others: the socket in Poise, and the agent fixes in Posture. The owner's
  own setup turns on what it uses.
- **The Windows 3.1 look** gets another name before anything is public. "Retro" was the example.
- **Pictures and test data** use generated wallpapers and made-up names.

This changes the order, not the gaps. The repo being public is not the preview: people may find it
before it is easy to install, so its README has to say that at the top. See
[Before Poise goes public](#before-poise-goes-public). The text below is the report as it was
written; where it proposes something else, the decision counts.

## Summary

**Nobody else can run the pair today.** Poise alone is close. Posture is not: about half of what
makes it a desktop lives in the owner's private NixOS setup, not in its repo.

- **Poise** has a package, a login session, a way back, and good documents. It is a private repo, so
  nobody can get it. It has run on one laptop. Without a config it gives a stranger a terminal key
  and little else.
- **Posture** has a package, but no services, and no module. The files that its lock and its
  password dialog need are not in the package. The glass, its main selling point, needs settings that
  only the owner has.

**The five biggest gaps:**

1. Posture cannot be installed as a desktop. There is no module, no services and no PAM file.
2. The lock and the password dialog need files that the package does not bring.
3. The first screen is empty: no launcher, sound, brightness or lock key, and no glass.
4. Parts made for the owner are on for everybody: `nx`, Fyr, agent fixes, the owner's folders.
5. One laptop. No AMD, no NVIDIA, no install by another person.

**Whom to serve first:** sway users on NixOS. They have a config that Poise reads, they can go back
with one command, and it is the one system we can test.

**Recommendation:** go for stage (a), one friend on NixOS, and decide about the rest afterwards. That
stage is worth doing even if no public release follows: it moves the desktop out of a private config
and into the two repos. Do not announce anything before a second person has used it for two weeks.

## 1. Who is it for?

| Group | Expects on day one | Would they stay? |
| --- | --- | --- |
| **A sway user who wants more** | Their config works, their tools work, a way back | Perhaps. Poise reads the config and Waybar, swayidle, kanshi and others were checked ([SWAY_PARITY.md](../SWAY_PARITY.md#programs-for-sway)). Live switch, undo and the overview are real gains |
| **A NixOS tinkerer** | A flake input, a module, `nixos-rebuild`, options | Yes, if there is a module. They forgive rough edges, and going back is easy |
| **Somebody who wants a finished desktop** | An installer, settings for everything, any laptop | No. COSMIC, GNOME and KDE serve them, with staff and hardware we do not have |

**First: sway users on NixOS**, the overlap of the first two.

**Say no to**, in writing: becoming a full desktop; an installer; a plugin system; X11 sessions;
config formats beside sway's; Posture on compositors that do not speak sway's IPC; NVIDIA support
as a promise.

**Why pick it, honestly**

| Beside | Reason to pick ours | Reason not to |
| --- | --- | --- |
| sway | New version without a log-out, apps survive a crash, overview, undo, a modern look | sway is years old, runs on everything and is in every distribution |
| niri | sway's tree and config; live switch | niri has a large community, wide packaging, screen reader support and [blur since 26.04](https://alternativeto.net/news/2026/4/wayland-compositor-niri-26-04-adds-blur-effects-pointer-warping-and-optional-includes/) |
| Hyprland | A sway config works as it is | More effects, more users |
| COSMIC | Lighter, keyboard first | A whole desktop, [new versions through 2026](https://phoronix.com/news/COSMIC-Epoch-1.12) |
| niri with a shell | One design, glass drawn by the compositor | [DankMaterialShell](https://github.com/AvengeMedia/DankMaterialShell) and [Noctalia](https://raw.githubusercontent.com/noctalia-dev/noctalia/main/README.md) do bar, launcher, lock and settings, install with one command, and run on several compositors. Noctalia lists sway |

Most people would not switch, and that is fine. The strongest reason is **changing the running
compositor while the apps stay open, and surviving its crash with the apps**. It should be the first
sentence about Poise, but not as "the only one". KDE works on the same with apps that connect again,
which [each app's toolkit must support](https://www.phoronix.com/news/Qt-Wayland-Compositor-Restart);
Poise's host keeps the connection, so apps need no support. river can
[change its window manager](https://github.com/riverwm/river) while it runs. Glass is no reason of
its own: others have blur now.

Two facts a careful reader will find at once, so say them first: Poise's first commit is from
18 December 2026, and much of both projects was written with AI (159 commits in Poise and 44 in
Posture say so). Some users mind; [niri forbids it in contributions](https://github.com/niri-wm/niri/blob/main/CONTRIBUTING.md).

## 2. The first hour of a stranger

Another laptop, NixOS, both packages from their flakes. **OK**: works by the code. **Owner**: works
only with the owner's setup. **Missing**: not there.

| Step | Poise | Posture |
| --- | --- | --- |
| Find | **Missing**: private repo. INSTALL says `git clone <this repository>` | OK: public. But the README says Poise is "pre-alpha" and not public |
| Install | OK: `nix profile add .`; no module ([INSTALL.md](../INSTALL.md)) | **Owner**: a binary, and nothing starts it (`nix/package.nix`) |
| Log in | OK: `poise.desktop`, `poise-session`, tested in a VM with greetd | **Owner**: the greeter needs its own compositor config, session script and user list (in the owner's own setup) |
| First screen | An empty desktop. No hint which key does what | **Owner**: the bar comes from a unit in the owner's setup |
| First terminal | `Super+Return` starts `alacritty` (`crates/poise-config/src/lib.rs:506`). **Not installed: nothing seems to happen** | Launcher works without its search service, with less in it; its key is in the owner's config |
| Keyboard layout | US without a config, as the package's own check expects (`flake.nix`, `desktop-compat-smoke`) | Input settings exist |
| Wifi | — | OK with NetworkManager. The fallback is `nm-connection-editor` |
| Sound | No key without a config | OK with PipeWire; keys are in the owner's config |
| Brightness | No key without a config | Needs `brightnessctl` on the unit's PATH, which the owner's unit sets |
| Second screen | OK on the same graphics card. On another card it **stays dark** ([HARDWARE.md](../HARDWARE.md)) | OK: profiles in Settings |
| Lock | OK with swaylock (checked) | **Missing**: the package has to bring the PAM file, see [section 7](#7-trust) |
| Suspend | Left to logind | **Owner**: `posture idle` is bound to `sway-session.target` in the owner's unit |
| Screen share | OK with the portals named in INSTALL. The owner also had to give the chooser a full path to `fuzzel`, or a share did nothing. INSTALL does not say so | — |
| Change a setting | OK: `poise --check-config` names file and line | OK, in the shell |
| Help when it breaks | OK: [TROUBLESHOOTING.md](../TROUBLESHOOTING.md) is good. `dev/collect-logs.sh` needs a checkout, which a user of the package does not have | No page for users |
| Back out | OK: another session, `nix profile remove` | OK: stop it |

**A sway user with a config of their own** skips most of the empty steps in the Poise column. That
is one more reason to begin with them.

### The trial that would prove it

A NixOS test VM with a user `alice`, built **only** from the two flakes and a config that is copied
from the documents. `nix/login-session-test.nix` is a good base. It has greetd and a virtual graphics
card without 3D. The test driver takes each step of the table, types the
keys and keeps a picture of each. It must lock and unlock with the password, and answer one
password dialog.

It cannot run before the module exists, because there is nothing to install Posture from. It cannot
show real wifi, brightness, suspend or speed. Run it when the lead says that group P is live and
gives the computer.

## 3. What assumes the owner's machine

**Breaks for others**

| What | Where |
| --- | --- |
| Services for bar, idle and lock, password dialog, search, fingerprint | Only in the owner's own setup |
| The PAM service `posture-lock` | Registered in the owner's own setup; needed in `crates/lock/src/auth.rs:11` |
| `/etc/posture/glass.json`: without it the glass settings are hidden | `crates/ui/src/glass.rs:6`; written by the owner's own setup |
| Glass per surface (`layer_effects "posture-…"`) | In the owner's sway config, not in Posture |
| Fonts: Ubuntu Sans Nerd Font. Icons in the bar are characters of a Nerd Font | `crates/tokens/src/emit.rs:166`, `crates/bar/src/nx_update.rs`. Without it icons are empty boxes. The package does not bring the font |
| 28 patches to SwayFX, scenefx and wlroots | In the owner's own setup. "Works with SwayFX" in the README is true only with them |
| The system's helper for the password dialog | Set up in the owner's config; see [section 7](#7-trust) |

**Wrong or odd for others, but breaks nothing**

| What | Where |
| --- | --- |
| Settings → System shows `nx`, the owner's update tool, and offers "Apply now" | `crates/settings-system/src/lib.rs:161-193` |
| Settings → Quality: an agent fixes issues, merges and deploys; it looks in one fixed folder | `crates/settings-quality`, `crates/base-core/src/paths.rs:172` |
| Fyr button, on by default. Hidden when there is no such service | `crates/bar/src/fyr.rs`, `crates/model/src/schema.rs:418` |
| Status of Claude Code sessions, from the owner's hooks | `crates/system/src/status/claude.rs` |
| Face unlock talks to the owner's own daemon. The README still names `howdy-verify` | `crates/base-core/src/face.rs:36` |
| Presence sensor of one ThinkPad model, "lock when I walk away" on by default | `crates/system/src/presence.rs` |
| Comments that point to a private repo (`nixos patches/…`) | For example `crates/jump/src/jump/row.rs:7` |

**Looks bad and is harmless:** most hits for `meros` are links, test data and measurements.
Chrome profiles, libinput-gestures and the mouse's keys are in the owner's setup only. Poise's code
has no path of the owner outside a test, and Intel's `ANV_DEBUG` setting does nothing on other
cards.

**Do not copy the owner's setup into a module as it is.** Some of it is a choice for one machine.
Write the module from what the programs need.

## 4. Install

| Way | Needs | When |
| --- | --- | --- |
| **NixOS module, one in each flake** | Poise: session, portals, PAM limits. Posture: PAM `posture-lock`, fonts, the password helper, optional greeter and fingerprint | First |
| **Home Manager module for Posture** | The user services, settings, keys | First, small, together with the above |
| Plain flake on another distribution | Poise is said to use the Nix graphics driver there, never tried. **Posture's lock from Nix is a known kind of trouble**: Nix's PAM library and the system's PAM files do not fit well together | Poise only, as "try it in a window" |
| Arch, AUR | A build recipe, PAM file, units, session file, portal file. Two packages | Second, if a user maintains it |
| Fedora, COPR | The same, plus SELinux to test | Later |
| Debian | Old libraries in stable, and no smithay from git in the archive | No |

The greeter should be last, and optional. It is the hardest part, and every distribution has one.
Neither program needs `setcap`. A normal logind session is enough.

For any way but Nix, Poise has to install its own files. Today `flake.nix` does it (`postInstall`).
A `just install PREFIX=` that both Nix and the others use would keep the lists the same.

### The smithay fork

It is smaller than it looks. Compared through GitHub, `bc657cb4` is smithay's own 0.7.1 plus **one**
commit, 22 lines in `src/wayland/pointer_constraints.rs`. `Cargo.toml` says that the fix is already
in smithay's main branch, so there is **nothing to send upstream**. The fork goes away with the next
smithay release.

The real cost comes then: smithay's main branch is 576 commits ahead of where 0.7 left it, and has
replaced some of its interfaces. Plan that move as work of its own. Until then the fork is public
and pinned, which is good enough. Only a release on crates.io is impossible with it.

## 5. Hardware

| Hardware | Risk | Why | Cheapest test |
| --- | --- | --- | --- |
| AMD laptop | Medium | Same open Mesa drivers, but Vulkan is the default and has never run there | A friend, or a used machine: one evening |
| Older Intel (before Xe) | Medium | Another kernel driver (`i915`). GLES as a fallback | An old laptop with a USB stick |
| NVIDIA | **High** | Never tried. Poise has explicit sync, which its driver needs. [niri documents a memory problem](https://niri-wm.github.io/niri/Nvidia.html) that is cured with a driver file for each program | Say "not supported". Take reports, promise nothing |
| Laptop with two cards | **High** | Screens on the second card stay dark. On many gaming laptops that is the HDMI port | Say so in the README, before the install steps |
| Desktop with one AMD card | Low to medium | One card, several screens | As AMD |
| Virtual machine | Low | Logins in a VM without 3D are tested | Ready |
| aarch64 | Unknown | Builds, never run | Leave it |

**Two things to do first on the owner's own laptop:** the three normal days with Vulkan that
[VULKAN.md](../VULKAN.md#why-vulkan-is-the-default) says were skipped, and a real second screen for
variable refresh rate. For strangers, a good safety net exists: a start that draws nothing goes to
GLES by itself.

Ask every tester for one file. `poisectl debug dump` already has most of it.

## 6. The pair

**Each without the other**

| | State |
| --- | --- |
| Poise with Waybar, fuzzel, mako, swaylock | Works, checked on 24 December ([SWAY_PARITY.md](../SWAY_PARITY.md#programs-for-sway)) |
| Posture on sway | Runs, without glass and transitions, says the README. Its own test suite runs under plain sway |
| Posture on niri, Hyprland | **No.** The bar, switcher and displays read sway's socket (`crates/base-core/src/sway/ipc.rs`). The standard `ext-workspace` is not used |

**What only the pair knows**

| Interface | Where described | Version |
| --- | --- | --- |
| `layer_effects "<name>" "<glass …>"` | In part, in SETTINGS.md | None |
| `workspace_transform` | One line | None |
| `lock_fade`, `handoff` | `lock_fade` in SETTINGS.md; `handoff` on no page that I found | None |
| `wlrfx_background_effect_shape_v1` | Its own XML. The copies in the two repos are the same | `v1`, by Wayland's rules |
| `nop posture …` as a message to the panel | Posture's README | None |

**Neutral?** Almost. Poise looks for glass under the names `posture-bar` and `swaypplet-bar`
(`crates/poise-look-edge/src/edge.rs:867-868`). It should be `tab-strip` only, and Posture can set
that. Elsewhere Posture is named in comments and tests.

**One version story**

- Each repo has its own version and works alone. No shared number.
- Poise answers which of its additions it has, for example in a `poise_features` list. Posture asks,
  and leaves out what is missing. It never compares version numbers. It already falls back this way
  on sway.
- One page in Poise, "Interfaces for panels", describes the list. It is written for any panel.
- Posture's README has the line "needs Poise 0.x or newer for glass". A test in Posture runs against
  the last Poise release and against its main branch.
- Later: move the glass outline to the standard `ext-background-effect` where it can express it.
  niri uses it, so Posture would get blur there too.

## 7. Trust

**The lock**

- *Its PAM file.* Posture asks PAM for `posture-lock`. The package has to bring that file, and the lock
  should check for it before it locks, and say why when it does not.
- *Crashes.* Good: the idle service starts a dead locker again, and Poise shows nothing until a new
  one takes over (`crates/idle/src/locker.rs`, `crates/poise-backend/src/state/lock.rs`).

**The password dialog.** Since version 127 polkit can run its helper through a socket, and newer
systems expect that. Posture's dialog has to learn it.

**The greeter and the fingerprint service** need a review by somebody else before others get them.
Keep both off by default, and leave them out of stages (a) and (b).

**Privacy**

| What | Now | For others |
| --- | --- | --- |
| Problem and crash reports | Being changed to files on the computer only | Done when that lands. A must |
| Logs | Poise keeps 7 days. TROUBLESHOOTING.md warns of window titles in the bundle | Good |
| Clipboard history | In memory only, never on disk. Text. It knows the mark that password managers set (`crates/system/src/clipboard.rs:89`) | Good |
| AI in Poise | A socket with rights by token ([AI_NATIVE_GUIDE.md](../AI_NATIVE_GUIDE.md)) | **Off until turned on** |
| AI in Posture | Agent fixes with the owner's tools | Take it out of the build that others get |
| Camera and presence | Need hardware and a daemon that others do not have | Off by default |
| Network | I found no address in Posture's code but GitHub's and a connection check | Good |

**Licences**

- Code: MIT in both. Poise's 330 or so dependencies allow it; I saw none with a strict licence.
  Neither package ships their licence texts, which several of them ask for. Posture's were not
  listed.
- Fonts: Inter is under the OFL, with its text. Good.
- Wallpapers in pictures: name the source, or use generated ones.
- `docs/assets/icon.jpg` in Poise: write down where it comes from.
- Map data: Natural Earth, public domain. Good.
- **The Windows 3.1 look** draws everything itself and has no Microsoft files or fonts. The risk is
  the name. Call it "Retro" or `classic`, and write "in the style of early 1990s desktops". This is
  a careful choice and not legal advice.

## 8. Private data

Every branch's history in both repos was searched for keys, tokens, passwords, addresses, paths and
material from work, by hand and with gitleaks 8.30.1. **No key, token or password in either.** What
is worth tidying is with the owner and not on this page. Run the search again before the repo goes
public.

## 9. Running a project

**What is missing**

| | Poise | Posture |
| --- | --- | --- |
| Pages for users | Good | A tour, not a guide. 373 of its 899 files are Markdown, nearly all for developers |
| Defaults without a config | Thin | Good for settings, none for keys |
| Messages when a config is wrong | In the log and in `--check-config`. Nothing on the screen by the documents | In the settings pages |
| Releases, tags, changelog | Notes, no tag | None. Version 0.1.0 since March |
| Tests on GitHub | None: `.github` does not exist | None |
| Issue form, contribution page, security contact | None | None |
| Accessibility | No screen reader, no zoom | Some labels; high contrast and reduced motion exist |
| Translations | English | English, with dates in the system's language |

**Tests on GitHub.** Free runners can do format, lint, unit tests and the package. Tests in a VM need
hardware help that not all runners give; the graphics tests stay on the owner's laptop.

**How others cope**

- **niri** had about 400 open issues when I looked. Its maintainer writes that the pull requests are
  ["more than I can manage myself in my free time"](https://github.com/niri-wm/niri/blob/main/CONTRIBUTING.md),
  and sends ideas to Discussions.
- **labwc** keeps a [written scope](https://github.com/labwc/labwc/wiki/Scope-progress) and points to it
  when it says no.
- **river** made itself smaller: it moved the window manager out into
  [programs that others write](https://github.com/riverwm/river).

**Time.** I have no measurement to give a number from. What these projects show is that the work
grows with users, not with code. So choose a limit first and build
the rules around it:

- Ideas go to Discussions. Issues need the report file and a version.
- Hardware we do not own is "help wanted" and may stay open.
- One release a month at most. Serious lock problems get a private address and go first.
- No chat channel. It costs time every day.
- A scope page, with the list of what we say no to from [section 1](#1-who-is-it-for).

## The gaps, ranked

Size: **S** one small change, **M** one thread's work, **L** several.

### Must, before anybody else runs it

| # | Gap | Size | Repo |
| --- | --- | --- | --- |
| 1 | A module for NixOS and Home Manager: units, PAM, fonts, password helper, session, portals with a chooser | L | Both |
| 2 | The lock checks for its PAM file first | S | Posture |
| 3 | The password dialog works through polkit's socket | M | Posture |
| 4 | Reports stay on the computer | M, being built | Posture |
| 5 | A starting config: launcher, sound, brightness, lock and picture keys; a terminal that exists; a line on the first screen that names the keys | M | Both |
| 6 | Glass without `/etc/posture/glass.json` and without the owner's config | M | Posture |
| 7 | Out of the normal build, or off: `nx`, Fyr, agent fixes, Claude status, face, presence | M | Posture |
| 8 | A way to get Poise: invite the friend, or make it public | S | Poise |
| 9 | The trial in a VM, from the documents only | M | Both |

### Must, before telling people

| # | Gap | Size | Repo |
| --- | --- | --- | --- |
| 10 | One AMD computer used for two weeks; NVIDIA and two cards named as limits at the top | M | Poise |
| 11 | Three normal days with Vulkan on the owner's laptop | S | Poise |
| 12 | Tests on GitHub | M | Both |
| 13 | Tags, a changelog, and versions that mean something | S | Both |
| 14 | Wallpapers and icon with a known licence; licence texts of the dependencies | S | Both |
| 15 | A list of features that Posture can ask for, and the page "Interfaces for panels" | M | Both |
| 16 | The AI socket off by default | S | Poise |
| 17 | Issue form, scope page, security contact, a line on how AI is used | S | Both |
| 18 | A README for Posture that is true for a stranger: which parts need Poise, no private patches | S | Posture |
| 19 | A report command in the package, instead of a script in the checkout | S | Poise |
| 20 | Config errors on the screen, not only in the log | M | Poise |
| 21 | The Windows 3.1 look gets another name | S | Poise |

### Nice later

| # | Gap | Size | Repo |
| --- | --- | --- | --- |
| 22 | An Arch package | M | Both |
| 23 | More than one graphics card | L | Poise |
| 24 | Posture's workspaces through `ext-workspace`, so that it runs beside niri | L | Posture |
| 25 | Screen reader and zoom | L | Poise |
| 26 | The next smithay | M | Poise |
| 27 | Settings for each input device; layout changes shown in Waybar | M | Poise |
| 28 | Translations | M | Posture |
| 29 | The greeter as a supported part | L | Posture |

## Three stages

**(a) One friend on NixOS.** What has to be true:

- Gaps 1 to 9 are closed.
- The friend installs from the documents, without help, and sends notes. Every question is a bug in
  the documents.
- Intel or AMD graphics, one card. The old session stays in the login screen.
- No greeter, fingerprint or face from us.
- **Done when** they have worked in it for two weeks, and locked, slept and updated it live.

**(b) A small public preview.** Everything in (a), and:

- Gaps 10 to 21 are closed. Poise is public.
- The README begins with what does not work.
- Told in one place where NixOS and sway people meet. Not on the big news sites.
- **Done when** ten strangers have reported, and the owner still keeps to the chosen hours.

**(c) A real release, 1.0.** Everything in (b), and:

- An Arch package that somebody else looks after.
- AMD and Intel in daily use by several people. No open fault in the lock for three months.
- Somebody from outside has read the lock and the password dialog.
- Interfaces between the two stay compatible, or say when they do not.

**Recommendation: do (a), then stop and look.** Begin with 2. Then 1
and 7 together, since a clean module shows what is still private. The owner's own setup should use
the new modules, or they will rot. If the friend goes back to sway after a week, the answer to
"should we publish" is there, and it was cheap.

**Poise may go first and alone.** For a sway user with their own bar it needs only 5, 8 and 9 of the
first list. That is the smaller promise, and it is the more unusual of the two programs. *(The owner
chose the pair together.)*

### Before Poise goes public

Small, and needed on the day that 0.9 is live:

1. The secret scan ([section 8](#8-private-data)): no secrets found. Run it again on what
   lands after `6a88a139`.
2. The README says at the top: early, one Intel laptop, one graphics card, NixOS, no support
   promised. INSTALL gets the real address instead of `<this repository>`.
3. The new name of the Windows 3.1 look (decided: rename), and the source of `docs/assets/icon.jpg` (gaps 14 and 21).
4. Issues closed, or a form and a scope page (gap 17). An open tracker without either costs more time
   than there is.
5. Posture's README no longer says that Poise is not public.

## Decisions for the owner

1. **How far?** One friend, a small preview, or a real release. *Proposed: one friend, then decide.*
2. **What first?** The pair, or Poise alone with Waybar. *Proposed: the pair for the friend. If there
   is a preview, Poise first.*
3. **When does Poise become public?** *Proposed: after the friend's two weeks. Until then an
   invitation.*
4. **How many hours a week,** as a limit.
5. **AI:** the socket in Poise off by default, and agent fixes out of Posture for others. *Proposed:
   yes to both.*
6. **The name of the Windows 3.1 look.** *Proposed: change it before anything is public.*
7. **Pictures and test data:** generated wallpapers, made-up names. *Proposed: yes.*

## What was not checked

- Nothing was built, installed or run. What is said about the lock, the password dialog and the
  glass is read from code, not seen.
- The state of polkit on Arch and Debian is from users' reports, not from the packages. Fedora is
  not known.
- NVIDIA, AMD, aarch64 and two cards: from documents only.
- Posture's dependencies' licences, and Posture beside a sway without patches.
- What the other projects' shells do is from their own pages. I tried none.
- Poise's test pictures.
