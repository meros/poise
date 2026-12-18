# Poise AI-Native Guide

Poise ships a dedicated, deterministic, capability-scoped AI control plane on `POISE_AI_SOCK` (newline-delimited JSON-RPC 2.0) alongside 100% Sway-compatible `SWAYSOCK` IPC, plus a built-in pure-Rust **Model Context Protocol (MCP)** server (`poisectl mcp`) exposing **62 tools** and **10 live resources**.

---

## 1. Quickstart & Diagnostics

Every Poise session exports `POISE_AI_SOCK` automatically to spawned terminals and child processes.

### Verify live connectivity & capabilities
```bash
poisectl ai doctor
```
`poisectl ai doctor` checks live `POISE_AI_SOCK` connectivity, active session capabilities & role preset, Focus Guard status, pending approvals, open/claimed multi-agent handoffs, offscreen agent workspaces, and real-time compositor/AI telemetry.

For compact self-discovery of the active session (also available to agents via MCP tool `poise_describe_capabilities`):
```bash
poisectl ai describe
```

### Generate an MCP client config snippet
Print a ready-to-paste `mcpServers` JSON config for Claude Desktop, Claude Code, Cursor, or any stdio MCP host:

```bash
# Local admin session (uses POISE_AI_SOCK from the environment)
poisectl ai mcp-config

# Mint & embed an audited least-privilege preset token automatically
poisectl ai mcp-config --preset layout_copilot --agent claude-copilot
poisectl ai mcp-config --preset sandboxed_runner --agent runner-1 --workspaces agent:runner-1
```

### Run the built-in MCP stdio server
```bash
# Automatically authenticates with ai.authenticate if POISE_AI_TOKEN is set!
POISE_AI_TOKEN="poise_tok_..." poisectl mcp
```
You can also pass `--ai-socket <PATH>` and `--token <TOKEN>` before `mcp` or `ai`. When `--token` is omitted, `poisectl` reads `POISE_AI_TOKEN` from the environment automatically.

---

## 2. Audited Role Presets & Scoped Capability Tokens

Unauthenticated local Unix socket peers default to `local-admin`. For external or multi-agent orchestrators, mint least-privilege bearer tokens with `--preset`:

| Preset | `read_tree` & `capture_window` | `arrange_windows` & `annotate` | `spawn` | `inject_input` | Approval Gate | Workspace Sandbox |
| --- | :---: | :---: | :---: | :---: | --- | --- |
| `observer` | Yes | No | No | No | None | Optional |
| `layout_copilot` | Yes | Yes | No | No | None | Optional |
| `sandboxed_runner` | Yes | Yes | Yes | Yes | None | **Required** (`--workspaces`) |
| `supervised_operator` | Yes | Yes | Yes | Yes | `inject_input`, `arrange_windows` | Optional |
| `admin` | Yes | Yes | Yes | Yes | None | Optional |

```bash
# Read + capture only
poisectl ai token mint --agent auditor --preset observer --ttl-ms 3600000

# Sandboxed browser/test runner with virtual input strictly confined to agent:runner
poisectl ai workspace create agent:runner --owner runner --width 1280 --height 800
poisectl ai token mint --agent runner --preset sandboxed_runner --workspaces agent:runner

# Supervised operator whose layout & input actions pause for human approval
poisectl ai token mint --agent copilot --preset supervised_operator

# Inspect active sessions/tokens (secrets are never exposed) and revoke live
poisectl ai token list
poisectl ai token revoke tok-1

# Query the bounded structured AuditJournal
poisectl ai audit --outcome denied --limit 20
```

---

## 3. Human-Priority Focus Guard & Approval Queue

Poise protects human flow with two compositor-native safety layers:

### Human-Priority Focus Guard
Focus Guard tracks real human keyboard & pointer timestamps and blocks or defers autonomous AI mutations targeting the human's focused window during cooldowns (and on protected workspaces), while keeping offscreen `WorkspaceKind::Agent` sandboxes unrestricted.

```bash
poisectl ai focus-guard enable --cooldown-ms 2500 --protect-focused true --protect-workspace 1
poisectl ai focus-guard status
poisectl ai focus-guard disable
```

### Human-in-the-Loop Approval Queue
When a token's `require_approval_for` (e.g. `supervised_operator`) or Focus Guard defers an RPC:
1. The RPC returns `{ "queued": true, "approval_id": "apr-1", "status": "pending" }` without executing.
2. Target windows light up with Poise's warm amber linear-light Oklch **`NeedsApproval`** halo and emit `approval.requested`.
3. Resolve from the CLI, natural language, MCP, or directly inside the **Agent HUD (`Mod+Shift+A`)** by pressing **`a`** (approve) or **`x`** (reject):

```bash
poisectl ai approvals --status pending
poisectl ai approve apr-1
poisectl ai reject apr-2 --reason "wait until build finishes"
```

---

## 4. Natural-Language Spatial Intents & Command Palette (`Mod+P`)

Poise includes a deterministic, offline natural-language spatial intent compiler (`poise-ai/src/intent.rs`) that resolves plain English against live window titles/app IDs into atomic transactions, Ghost Layout Previews, profiles, rules, overlays, approvals, and time-travel actions:

```bash
poisectl ai do "put terminal left 60% and browser right"
poisectl ai do "tile editor 70% logs 30%" --preview
poisectl ai do "spotlight terminal"
poisectl ai do "enable focus guard 3000ms"
poisectl ai do "approve pending"
poisectl ai undo
poisectl ai redo
```

Press **`Mod+P`** (or run `poisectl ai palette "put editor left 65%"`) to open the native linear `F16` **Liquid Glass Command Palette** with live zero-copy Ghost Layout Preview tiles underneath:
- Type an intent → see live translucent target layout ghost tiles.
- **`Enter`** commits atomically with an undo checkpoint.
- **`Escape`** dismisses with zero WM mutation.

---

## 5. Agent Command Deck HUD (`Mod+Shift+A`) & Offscreen Workspaces

Agents can run GUI apps on offscreen `WorkspaceKind::Agent` workspaces (routed automatically with zero focus theft via `poisectl ai rule add ... --auto-create-agent-workspace --focus-policy no_focus`) and drive them via zero-focus-steal virtual input (`ai.click_window`, `ai.type_text`, `ai.send_key`, `ai.scroll_window`).

- Press **`Mod+Shift+A`** (or `poisectl ai hud`) to open the **Liquid Glass Agent Command Deck HUD**:
  - Live zero-copy `CloneNode` thumbnail cards with Oklch status halos (`working`, `needs_approval`, `done`, `error`), pending approval count badge, and Focus Guard indicator pill.
  - **`Left`/`Right`/`Tab`** select card · **`Enter`** peek/focus · **`a`** approve pending · **`x`** reject pending · **`u`** undo · **`Escape`** dismiss.
- Mirror an offscreen agent workspace onto your output without stealing focus:
  ```bash
  poisectl ai peek agent:runner --style split
  poisectl ai peek off
  ```

---

## 6. Time-Travel Session Timeline (`Mod+Shift+T`) & Telemetry

Every layout transaction, recipe, profile, workflow, and explicit checkpoint is captured in Poise's bounded deterministic `TimelineRecorder`:

```bash
poisectl ai timeline mark "before refactor"
poisectl ai timeline list --limit 10
poisectl ai timeline diff 2 5
poisectl ai timeline restore 2 --preview
poisectl ai telemetry
```

Press **`Mod+Shift+T`** (or `poisectl ai timeline scrub on`) to enter **Interactive Timeline Scrubbing Mode**: scrub backward/forward across historical keyframes (`Left`/`Right` or `h`/`l`) over translucent zero-copy ghost previews, press **`Enter`** to restore atomically (undoable via `ai.undo`), or **`Escape`** to cancel.

---

## 7. Spatial Visual Callouts, Spotlight Dimming & Guided Walkthroughs

Agents can visually guide humans directly on top of live windows using Poise's pure-Rust spatial overlay engine:

```bash
# Highlight a window-local region with a pulsing beacon or frosted callout card
poisectl ai callout set 12 40 60 320 90 --kind callout_card --accent info --label "Check failing assertion"
poisectl ai callout list
poisectl ai callout clear --window 12

# Dim everything outside specific windows or window-local regions
poisectl ai spotlight on --window 12 --dim 0.65
poisectl ai spotlight off

# Multi-step guided walkthrough
poisectl ai walkthrough start guide.json
poisectl ai walkthrough next
poisectl ai walkthrough prev
poisectl ai walkthrough stop
```

---

## 8. Multi-Agent Handoff Protocol

Collaborating agents transfer workspace context, target windows, summaries, and checklists cleanly through Poise's bounded `AgentHandoffStore` — enforcing `AgentCapabilities` (`annotate` to mutate, `read_tree` to list) and `allowed_workspaces` sandboxing, recording full `AuditJournal` & telemetry entries, and streaming `handoff.created` / `handoff.claimed` / `handoff.completed` notifications on topic `handoff`:

```bash
# Agent Alpha creates a structured handoff for Agent Beta
poisectl --token "$ALPHA_TOKEN" ai handoff create \
  --workspace agent:shared \
  --to agent-beta \
  --windows 12,15 \
  --summary "Unit tests fail in parser; logs open in window 15" \
  --item "Inspect stack trace in terminal #15" \
  --item "Patch tokenizer and re-run cargo nextest"

# List open handoffs (or read MCP resource poise://desktop/handoffs)
poisectl --token "$BETA_TOKEN" ai handoff list --to agent-beta --state open

# Agent Beta claims and completes the handoff
poisectl --token "$BETA_TOKEN" ai handoff claim hof-1
poisectl --token "$BETA_TOKEN" ai handoff complete hof-1 --resolution "Fixed off-by-one and verified green tests"
```

---

## 9. MCP Catalog Summary

`poisectl mcp` exposes **62 tools** and **10 subscribable JSON resources** over stdio:

- **Resources (`resources/list`, `resources/read`, `resources/subscribe`):**
  - `poise://desktop/snapshot` · `poise://desktop/history` · `poise://desktop/audit`
  - `poise://desktop/profiles` · `poise://desktop/rules` · `poise://desktop/timeline`
  - `poise://desktop/telemetry` · `poise://desktop/overlays` · `poise://desktop/approvals`
  - `poise://desktop/handoffs`
- **Key Tool Groups:**
  - *Self-Discovery & Sessions:* `poise_describe_capabilities`, `poise_mint_token` (with `preset`), `poise_revoke_token`, `poise_list_sessions`, `poise_get_audit_log`, `poise_get_telemetry`
  - *Multi-Agent Handoffs:* `poise_create_handoff`, `poise_list_handoffs`, `poise_claim_handoff`, `poise_complete_handoff`
  - *Safety & Approvals:* `poise_list_approvals`, `poise_approve_request`, `poise_reject_request`, `poise_set_focus_guard`
  - *Spatial Layout & Intents:* `poise_run_intent`, `poise_toggle_command_palette`, `poise_solve_layout`, `poise_arrange_workspace`, `poise_apply_recipe`, `poise_preview_layout`, `poise_commit_preview`, `poise_cancel_preview`, `poise_undo`, `poise_redo`
  - *Observation & Vision:* `poise_get_desktop`, `poise_list_windows`, `poise_capture_window` (`dhash64` short-circuit), `poise_capture_window_diff`, `poise_wait_for_window`, `poise_wait_for_visual_change`
  - *Sandboxed Automation:* `poise_create_agent_workspace`, `poise_destroy_agent_workspace`, `poise_peek_workspace`, `poise_send_key`, `poise_type_text`, `poise_click_window`, `poise_scroll_window`, `poise_run_workflow`
  - *Profiles, Rules, Overlays & Time-Travel:* `poise_{save,apply,list,delete}_profile`, `poise_{add,remove,list}_rule`, `poise_{set,clear}_callouts`, `poise_set_spotlight`, `poise_{start,step,stop}_walkthrough`, `poise_timeline_{list,diff,mark,restore}`, `poise_scrub_timeline`, `poise_toggle_agent_hud`
