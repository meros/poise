# Poise documentation

New here? Start with the [README](../README.md), then [Install](INSTALL.md).

## Get going

| Page | For |
| --- | --- |
| [Install](INSTALL.md) | Installing, trying it in a window, logging in, updating and going back |
| [Try it from a USB stick](USB_IMAGE.md) | Trying Poise on another computer, such as one with Windows, without changing it |
| [Sway compatibility](SWAY_PARITY.md) | What works as in sway, and what differs |
| [Troubleshooting](TROUBLESHOOTING.md) | Ways out of a frozen screen, logs, common problems |

## Use it

| Page | For |
| --- | --- |
| [Live switch](LIVE_SWITCH.md) | Updating without logging out, and what survives a crash |
| [Overview and switchers](OVERVIEW.md) | Finding and moving windows across workspaces |
| [Noctalia](NOCTALIA.md), [Dux Shell](DUX_SHELL.md) (DankMaterialShell) | Using one of these desktop shells with Poise, in one theme |
| [Waybar, fuzzel and mako](WAYBAR.md) | A desktop from small programs, with a complete theme |
| [Pins](PINS.md) | Keeping a workspace or part of a window in sight |
| [Layouts](LAYOUTS.md) | Choosing a layout, dragging, resizing, snapping and zooming |
| [Edge](LOOK_EDGE.md) and [Retro](LOOK_RETRO.md) | The two looks and their settings |
| [Shortcuts of apps](GLOBAL_SHORTCUTS.md) | Push-to-talk and other keys that work in the background |
| [Private windows](PRIVATE_WINDOWS.md) | Keeping windows out of screen shares |
| [Screenshots and sharing](SCREEN_CAPTURE.md) | Tools, portals and protocols |
| [AI agents](AI_AGENTS.md) | The socket and MCP server, roles and approvals |

## Look it up

| Page | For |
| --- | --- |
| [Settings](SETTINGS.md) | Every setting, command, default key and environment variable |
| [Hardware](HARDWARE.md) | Support, modes, variable refresh rate, HDR, choosing the renderer |
| [Release notes](RELEASE_NOTES.md) | What changed in each version, and what to do |
| [Roadmap](ROADMAP.md) | Known gaps, and what is out of scope |

## Work on it

Start with [CONTRIBUTING.md](../CONTRIBUTING.md) and [Architecture](internals/ARCHITECTURE.md).

| Page | For |
| --- | --- |
| [Interfaces for panels](PANELS.md) | What a bar, launcher or lock screen can ask of Poise |
| [Architecture](internals/ARCHITECTURE.md) | The parts, the crates, and which file to open |
| [Engine and shell](internals/ENGINE_AND_SHELL.md) | The contracts between the parts, the event loop, motion |
| [Layout engine](internals/LAYOUT_ENGINE.md) | How windows are placed, and how to write a layout |
| [Live switch, inside](internals/LIVE_SWITCH.md) | The ledger, the replay, and why it sits at the protocol |
| [Rendering](internals/RENDERING.md) | The render graph, Vulkan and OpenGL ES, direct scanout |
| [Performance](internals/PERFORMANCE.md) | The benchmark, and the counters of a running session |
| [Quirks](internals/QUIRKS.md) | What drivers, screens and apps get wrong, and what holds each |
| [Icon](internals/ICON.md) | What it means, its grid, colours and files |
| [Testing](internals/TESTING.md) | What to run when, and running Poise without a screen |
| [fussy](internals/FUSSY.md) | A test client that acts as the awkward apps do, on any compositor |

## Writing these pages

A page describes Poise as it is, in the present tense. Dates, test results and the story behind a
change belong in the pull request; the release notes are the one dated page. A page is for users or
for developers, and `internals/` holds the second kind.
