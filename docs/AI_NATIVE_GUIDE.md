# AI agents in Poise

An agent can read the desktop, run commands, take pictures of windows and type in them, through a
socket (`POISE_AI_SOCK`, JSON-RPC 2.0, one message per line) or through the MCP server
`poisectl mcp`, with 24 tools and 4 resources. An agent that uses a token has only the rights you
give it, and can be made to wait for your yes.

> **A token limits only a program that uses one.** Any program that runs as you can use this socket
> without a token. It then has full control, and can approve what waits for approval. So tokens and
> approvals guide a well-behaved agent; they do not protect you from a hostile program.
>
> Apps in a sandbox such as Flatpak do not get the Wayland protocols for capture and input. They do
> not see the socket either, unless you open its folder to them.

## 1. Start

The socket is off until you turn it on. Put this in Poise's config and reload it (or `ai_socket =
true` in a TOML file):

```
poise_ai_socket on
```

Every program that you start in Poise after that has `POISE_AI_SOCK`. `off` and a reload close the
socket and cut off who is connected. See if it works, and what this connection
may do:

```bash
poisectl ai doctor
poisectl ai describe
```

Print the `mcpServers` part of the config for Claude Code, Claude Desktop, Cursor or another MCP
program, with a token for a role:

```bash
poisectl ai mcp-config --preset layout_copilot --agent claude
```

Without `--preset` or `--token` there is no token, and the agent gets full control. `poisectl mcp`
is the server itself. It reads the token from `POISE_AI_TOKEN`, or from `--token <TOKEN>` before
`mcp` or `ai`.

## 2. Roles and tokens

| Role (`--preset`) | Read, take pictures | Arrange and mark windows | Start programs | Type and click | Waits for your yes |
| --- | :---: | :---: | :---: | :---: | --- |
| `observer` | Yes | No | No | No | |
| `layout_copilot` | Yes | Yes | No | No | |
| `sandboxed_runner` | Yes | Yes | Yes | Yes | Nothing, but it must have `--workspaces` |
| `supervised_operator` | Yes | Yes | Yes | Yes | To run commands, undo, redo, focus a window, type and click; not to mark a window |
| `admin` | Yes | Yes | Yes | Yes | Nothing, and it can approve for others |

With `--workspaces` an agent sees and changes only the workspaces you name, and their windows. It
cannot undo or redo, because that could reach further.

```bash
poisectl ai token mint --agent auditor --preset observer --ttl-ms 3600000
poisectl ai token mint --agent runner --preset sandboxed_runner --workspaces 9
poisectl ai token mint --agent claude --preset supervised_operator

poisectl ai token list                 # never shows the secrets
poisectl ai token revoke tok-1         # works at once
poisectl ai audit --outcome denied --limit 20
```

`--require-approval` names the rights that wait for your yes: `arrange_windows`, `spawn`,
`inject_input` and `capture_window`. `read_tree` and `annotate` cannot wait, so a token that asks
for it is refused with an error. Leave the right out of the token instead.

Tokens, waiting requests and approved pictures are never saved. After a live switch or a restart,
old tokens no longer work: make new ones.

## 3. Say yes or no

When an agent asks for something that needs your yes, the call returns
`{ "queued": true, "approval_id": "apr-1", "status": "pending" }` and nothing happens yet. A line at
the top of the focused screen shows who asks and for what. The oldest request comes first.

Two keys answer the request on that line. They have no default; choose your own:

```
bindsym Mod4+F9 poise_approve
bindsym Mod4+F10 poise_reject
```

- A key answers only a request that was on the screen for half a second, and never the next one by
  mistake.
- A request that is too long for the line cannot be approved with the key, only rejected. Read it
  with `poisectl ai approvals`.
- The two commands work only alone in a `bindsym` or `bindcode`, and only from a real keyboard: not
  from a socket, a virtual keyboard or a gesture, and not while the screen is locked.

Or from a terminal:

```bash
poisectl ai approvals --status pending
poisectl ai approve apr-1
poisectl ai reject apr-2 --reason "wait until the build is done"
```

The window that a request is about gets a tag and a warning ring in the look `edge`.

**Pictures.** With `--require-approval capture_window`, each picture is a request of its own. The
line names the app and the window's title. Poise takes the picture when you say yes, so it shows the
window as it is then, not as it was when the agent asked. Only the agent that asked gets it, once,
within two minutes:

```bash
poisectl ai capture 12 shot.png                       # waits for your yes, and names the request
poisectl ai capture 12 shot.png --approval-id apr-3   # the same again, after your yes
```

Over JSON-RPC and MCP it is the same: the first call answers with `queued: true` and an
`approval_id`. Call again with the same `window_id` and that `approval_id`. Until you have answered,
it says `pending`. Such an agent cannot watch a window for changes: `poise_capture_window_diff` and
`poise_wait_for_visual_change` are refused.

## 4. The focus guard

Off by default. When it is on, an agent gets a refusal if it changes the window that you use while
you type or move the pointer, or for a moment after. A workspace that you protect is closed to
agents in the same way, and the rest of the time what they do there waits for your yes. Undo and
redo are refused while you type too, and wait for your yes as long as any workspace is protected.
Marking a window is always allowed.

```bash
poisectl ai focus-guard enable --cooldown-ms 2500 --protect-focused true --protect-workspace 1
poisectl ai focus-guard status
poisectl ai focus-guard disable
```

## 5. What an agent does

Commands are the sway and Poise commands of [SETTINGS.md](SETTINGS.md), run in one step that one
undo takes back, except for settings such as gaps. An agent with a token runs only those that arrange windows and workspaces, and
`exec` when its role may start programs. The others are refused, such as `for_window`, `exit`,
`reload`, `output` and `gaps`. Only a token of the role `admin` without `--workspaces` runs them
all. With `dry_run` nothing changes, and the answer says what would. The `node_id` of a window in
the snapshot is its `con_id` in a command: `[con_id=12] move container to workspace 9`.

```bash
poisectl ai snapshot                              # all screens, workspaces and windows
poisectl ai watch                                 # what happens, as it happens
poisectl ai capture 12 window.png                 # also when it is covered or on another workspace
poisectl ai wait-window --app-id firefox
poisectl ai watch-visual 12 --timeout-ms 5000     # until its picture changes
poisectl ai type 12 "hello"
poisectl ai key 12 Return
poisectl ai click 12 40 60
poisectl ai scroll 12 40 60 3
poisectl ai undo
poisectl ai redo
```

Here `12` is the window's `id` in the snapshot. Typing and clicking go to that window and do not
take your focus.

## 6. The MCP server

- **Resources:** `poise://desktop/snapshot`, `history`, `audit` and `approvals`.
- **See:** `poise_get_desktop`, `poise_list_windows`, `poise_capture_window`,
  `poise_capture_window_diff`, `poise_wait_for_window`, `poise_wait_for_visual_change`
- **Change:** `poise_run_commands`, `poise_focus_window`, `poise_annotate_window`, `poise_undo`,
  `poise_redo`
- **Type and click:** `poise_type_text`, `poise_send_key`, `poise_click_window`,
  `poise_scroll_window`
- **Rights:** `poise_describe_capabilities`, `poise_mint_token`, `poise_revoke_token`,
  `poise_list_sessions`, `poise_get_audit_log`, `poise_list_approvals`, `poise_approve_request`,
  `poise_reject_request`, `poise_set_focus_guard`

An agent with a token cannot approve requests, or make tokens, unless its role is `admin`. Tools and
methods that 0.9 removed answer "was removed in Poise 0.9", and what to use instead when there is
something.
