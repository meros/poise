# AI agents

An AI agent can read the desktop, arrange windows, take pictures of them and type in them, through
an MCP server or a JSON-RPC socket. The interface is off until you turn it on. This page shows how
to connect an agent, limit what it may do, and approve its actions.

> **A token limits only a program that uses one.** Any program that runs as you can use this socket
> without a token. It then has full control, and can approve what waits for approval. So tokens and
> approvals guide a well-behaved agent; they do not protect you from a hostile program.
>
> Apps in a sandbox such as Flatpak do not get the Wayland protocols for capture and input. They do
> not see the socket either, unless you open its folder to them.

- [Connect an agent](#connect-an-agent)
- [Roles and tokens](#roles-and-tokens)
- [Approve or reject](#approve-or-reject)
- [The focus guard](#the-focus-guard)
- [What an agent can do](#what-an-agent-can-do)
- [MCP server and socket](#mcp-server-and-socket)

## Connect an agent

1. Turn the socket on in Poise's config and reload it. In a TOML file the line is
   `ai_socket = true`.

   ```
   poise_ai_socket on
   ```

2. In a terminal that you open after that, check that it works and what the connection may do:

   ```bash
   poisectl ai doctor
   poisectl ai describe
   ```

3. Print the `mcpServers` entry for Claude Code, Claude Desktop, Cursor or another MCP program, with
   a token for a role:

   ```bash
   poisectl ai mcp-config --preset layout_copilot --agent claude
   ```

   Without `--preset` or `--token` there is no token, and the agent gets full control.

Programs find the socket through `POISE_AI_SOCK`, which Poise sets for what it starts while the
socket is on. Setting `poise_ai_socket off` and reloading closes the socket and disconnects
everybody.

## Roles and tokens

A token carries a role:

| Role (`--preset`) | Read, take pictures | Arrange and mark windows | Start programs | Type and click | Waits for your approval |
| --- | :---: | :---: | :---: | :---: | --- |
| `observer` | Yes | No | No | No | |
| `layout_copilot` | Yes | Yes | No | No | |
| `sandboxed_runner` | Yes | Yes | Yes | Yes | Nothing, but it must have `--workspaces` |
| `supervised_operator` | Yes | Yes | Yes | Yes | To run commands, undo, redo, focus a window, type and click; not to mark a window |
| `admin` | Yes | Yes | Yes | Yes | Nothing, and it can approve for others |

```bash
poisectl ai token mint --agent auditor --preset observer --ttl-ms 3600000
poisectl ai token mint --agent runner --preset sandboxed_runner --workspaces 9
poisectl ai token mint --agent claude --preset supervised_operator

poisectl ai token list                 # never shows the secrets
poisectl ai token revoke tok-1         # works at once
poisectl ai audit --outcome denied --limit 20
```

**`--workspaces`** limits the agent to the workspaces you name and the windows on them. Such an
agent cannot undo or redo, because that could reach further.

**`--require-approval`** names the rights that wait for you: `arrange_windows`, `spawn`,
`inject_input` and `capture_window`. `read_tree` and `annotate` cannot wait, so asking for that
gives an error. Leave the right out of the token instead.

Tokens, waiting requests and approved pictures are never saved. A live switch or a restart ends
them, and you have to make new tokens.

## Approve or reject

When an agent asks for something that needs your approval, nothing happens until you answer. A line
at the top of the focused screen says who asks and for what, oldest request first. In the look
`edge`, the window that the request is about gets a tag and a warning ring. The agent's call returns
`{ "queued": true, "approval_id": "apr-1", "status": "pending" }`.

Two commands answer the request on that line. They have no default keys, so choose your own:

```
bindsym Mod4+F9 poise_approve
bindsym Mod4+F10 poise_reject
```

- A key answers only a request that has been on the screen for half a second, so it never hits the
  next one by mistake.
- A request that is too long for the line can be rejected with the key, but not approved. Read it
  with `poisectl ai approvals`.
- The commands work only alone in a `bindsym` or `bindcode`, and only from a real keyboard. A
  socket, a virtual keyboard or a gesture cannot run them, and neither can a key while the screen is
  locked.

The same from a terminal:

```bash
poisectl ai approvals --status pending
poisectl ai approve apr-1
poisectl ai reject apr-2 --reason "wait until the build is done"
```

### Pictures that need approval

With `--require-approval capture_window`, every picture is a request of its own, and the line names
the app and the window's title. Poise takes the picture when you approve, so it shows the window as
it is at that moment and not when the agent asked. Only that agent can fetch it, once, within two
minutes:

```bash
poisectl ai capture 12 shot.png                       # waits for approval and names the request
poisectl ai capture 12 shot.png --approval-id apr-3   # the same again, after you approved
```

Over JSON-RPC and MCP, the agent calls again with the same `window_id` and the `approval_id`. Until
you answer, the reply says `pending`.

Such an agent cannot watch a window for changes: `poise_capture_window_diff` and
`poise_wait_for_visual_change` are refused.

## The focus guard

The focus guard keeps agents away from the window you are using. It is off by default.

```bash
poisectl ai focus-guard enable --cooldown-ms 2500 --protect-focused true --protect-workspace 1
poisectl ai focus-guard status
poisectl ai focus-guard disable
```

While you type or move the pointer, and for the cooldown after that, an agent that tries to change
your window is refused. On a protected workspace agents are refused in the same way, and the rest of
the time everything they do there waits for your approval.

Undo and redo are refused while you type, and wait for approval as long as any workspace is
protected. Marking a window is always allowed.

## What an agent can do

```bash
poisectl ai snapshot                              # all screens, workspaces and windows
poisectl ai watch                                 # events, as they happen
poisectl ai capture 12 window.png                 # also when covered or on another workspace
poisectl ai wait-window --app-id firefox
poisectl ai watch-visual 12 --timeout-ms 5000     # until its picture changes
poisectl ai type 12 "hello"
poisectl ai key 12 Return
poisectl ai click 12 40 60
poisectl ai scroll 12 40 60 3
poisectl ai undo
poisectl ai redo
```

`12` is the window's `id` in the snapshot. Typing and clicking go to that window and leave your
focus where it is. [Private windows](PRIVATE_WINDOWS.md) cannot be captured.

An agent arranges windows with the sway and Poise commands in [SETTINGS.md](SETTINGS.md#commands). A
list of commands runs in one step, and one undo takes it back, except for settings such as gaps.
With `dry_run` nothing changes, and the answer says what would. The `node_id` of a window in the
snapshot is its `con_id` in a command: `[con_id=12] move container to workspace 9`.

With a token, an agent can run only commands that arrange windows and workspaces, and `exec` if its
role may start programs. Commands such as `for_window`, `exit`, `reload`, `output` and `gaps` are
refused. A token of the role `admin` without `--workspaces` can run them all.

## MCP server and socket

`poisectl mcp` is the MCP server. It takes the token from `POISE_AI_TOKEN`, or from
`--token <TOKEN>` before `mcp` or `ai`. Programs can also talk to `POISE_AI_SOCK` directly, in
JSON-RPC 2.0 with one message per line.

| For | Tools |
| --- | --- |
| Seeing | `poise_get_desktop`, `poise_list_windows`, `poise_capture_window`, `poise_capture_window_diff`, `poise_wait_for_window`, `poise_wait_for_visual_change` |
| Changing | `poise_run_commands`, `poise_focus_window`, `poise_annotate_window`, `poise_undo`, `poise_redo` |
| Typing and clicking | `poise_type_text`, `poise_send_key`, `poise_click_window`, `poise_scroll_window` |
| Rights | `poise_describe_capabilities`, `poise_mint_token`, `poise_revoke_token`, `poise_list_sessions`, `poise_get_audit_log`, `poise_list_approvals`, `poise_approve_request`, `poise_reject_request`, `poise_set_focus_guard` |

The resources are `poise://desktop/snapshot`, `history`, `audit` and `approvals`.

An agent with a token cannot approve requests or make tokens, unless its role is `admin`.
