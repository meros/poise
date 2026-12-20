# Poise Roadmap

Living tracker of shipped milestones, active branches, and queued milestones for **Poise** — a deterministic, visually refined, AI-native Wayland tiling compositor built in Rust.

## Architectural Guardrails

- **4-Plane Decoupling & Strict Dependency Quarantine:** Pure core crates (`poise-math`, `poise-types`, `poise-wm`, `poise-scene`, `poise-input`, `poise-ipc`, `poise-config`, `poise-ai`) have **zero** Smithay, Wayland, DRM, or GPU dependencies.
- **Sway Drop-in Compatibility:** `SWAYSOCK` remains 100% Sway/i3 IPC compatible; AI-native extensions live cleanly on a dedicated `POISE_AI_SOCK` JSON-RPC 2.0 control plane.
- **Verification Gate (required before landing any milestone into `main`):**
  1. `cargo fmt --all -- --check`
  2. `cargo clippy --workspace --all-targets -- -D warnings`
  3. `cargo nextest run --workspace`
  4. `nix flake check`

---

## Shipped Milestones

### `v0.1` — Alpha 4-Plane Foundation (`main` `aca8de3`)
- **Status:** Shipped
- **Highlights:**
  - Pure 4-plane workspace (`poise-math`, `poise-wm`, `poise-scene`, `poise-input`, `poise-ipc`, `poise-config`, `poise-render`, `poise-backend`, `poise-compositor`, `poisectl`, `poise-harness`).
  - Deterministic manual n-ary tiling tree (`splith`, `splitv`, `tabbed`, `stacked`), floating layer, scratchpad, marks, and pluggable `MasterStack` engine with `proptest` invariants.
  - Non-destructive `CompositionModeStack` with zero-copy `CloneNode` Exposé Overview and Picture-in-Picture preview.
  - `SWAYSOCK` binary i3/Sway IPC protocol + `poisectl` CLI.
  - Tier 3 headless Wayland integration harness with real `wayland-client` tests.

### `v0.2` — Unified Daily Driver (`main` `37db949`)
- **Status:** Shipped
- **Highlights:**
  - **Bare-Metal DRM/KMS Backend:** `udev` GPU/connector hotplug, `libinput` input & switch handling, `libseat` VT switching, multi-output fractional scaling (`wp-fractional-scale-v1`; windows get the wrong scale when two outputs differ, `fix/per-output-scale` is fixing it), and atomic KMS direct scanout + dedicated hardware cursor planes.
  - **Modern Wayland Protocols:** Zero-copy `zwp-linux-dmabuf-v1` (v3/v4 scanout feedback), `linux-drm-syncobj-v1` explicit sync, `ext-session-lock-v1`, `wp-viewporter`, `wp-single-pixel-buffer-v1`, `xdg-activation`, `idle-notify`/`idle-inhibit`, and `foreign-toplevel-list`.
  - **Linear `F16` Liquid Glass & `swaypplet` Support:** Full GLES3 Dual-Kawase frosted blur, $C^2$ squircle refraction/specular shaders, `zwlr-layer-shell-v1`, `wlrfx-background-effect-shape-v1` v2 feathered shapes, and `wp-alpha-modifier-v1`.
  - **Sway / SwayFX Drop-In Config & IPC:** Sway config parser, `for_window` rules, workspace numbers, `layer_effects`, and persistent multi-request `SWAYSOCK` clients.
  - **Hermetic Visual Regression Suite:** Offscreen Mesa `llvmpipe` EGL/GLES3 golden-frame tests running inside `nix flake check`.

---

## Active Cycle: `v0.3` — AI-Native Wayland Compositor

### `v0.3` M1 — AI-Native Control Plane, MCP Server, Transactional Undo & Per-Window Capture (`main` `9f5e4fa`)
- **Status:** Shipped
- **Scope:**
  - Bounded transactional `WmHistory` undo/redo checkpoint journal (`apply_transaction`, `undo`, `redo`) and side-effect-free `dry_run_transaction` returning structured `LayoutDiff` in `poise-wm`.
  - Typed per-window `AgentAnnotation` metadata (`badge`, `status`, `owner`, custom `tags`) on `WindowMeta` plus `poise_undo` / `poise_redo` commands.
  - New pure-Rust crate `poise-ai` (zero Wayland/Smithay/GPU deps):
    - Newline-delimited JSON-RPC 2.0 control protocol (`POISE_AI_SOCK`) with capability-scoped sessions (`AgentCapabilities`: `read_tree`, `capture_window`, `arrange_windows`, `spawn`, `annotate`).
    - `SemanticDesktopSnapshot` covering outputs, workspaces, windows (including buffer state & annotations), layer surfaces, composition mode, and undo/redo journal depth.
    - Declarative `WorkspaceRecipe` compiler (`focus-code`, `review-pr`, `side-by-side`, `pip-watch`, and custom `arrange_workspace`) compiling to atomic transactions with `dry_run` + undo checkpoints.
    - Built-in pure-Rust MCP (Model Context Protocol) stdio server (`poise_ai::mcp`) with 12 tools and 2 resources.
  - Backend integration across headless, nested, offscreen-GLES, and DRM backends serving `POISE_AI_SOCK` alongside `SWAYSOCK` (exported to spawned child processes).
  - Non-disruptive per-window visual capture (`capture_window(window_id, max_width?)`) reading live/frozen window buffers to RGBA8 → PNG with aspect-preserving downscale without switching workspaces or stealing focus.
  - `poisectl ai {snapshot, capture, undo, redo, recipe}` and `poisectl mcp` CLI subcommands.
  - End-to-end Tier 3 integration tests verifying off-workspace capture, dry-run diff accuracy, atomic undo/redo restoration, and MCP stdio protocol round-trips.

### `v0.3` M2 — Reactive Event Stream, Watch Triggers, Sandboxed Agent Workspaces & Zero-Copy Agent Peek (`main` `3634ce7`)
- **Status:** Shipped
- **Scope:**
  - Persistent streaming JSON-RPC 2.0 event subscriptions (`ai.subscribe` / `ai.unsubscribe`) pushing `method: "poise.event"` notifications over `POISE_AI_SOCK` across `window`, `workspace`, `focus`, `layout`, `annotation`, `layer`, and `mode` topics with zero polling.
  - Declarative server-side wait/trigger RPCs (`ai.wait_for_event`, `ai.wait_for_window`) with filter predicates (`app_id`, `title_contains`, `workspace`, `annotation_status`, `event_kind`), `include_existing`, and bounded `timeout_ms`.
  - First-class `WorkspaceKind::User` vs `WorkspaceKind::Agent { owner, logical_size }` offscreen workspaces in `poise-wm`, decoupled from physical outputs with independent layout geometry and non-disruptive window assignment/focus.
  - `AgentCapabilities::allowed_workspaces` workspace sandbox scoping enforced across all mutating RPCs.
  - Non-destructive zero-copy `AgentPeek` scene overrides (`pip` card & `split` right-edge mirror) rendering `CloneNode` tiles of offscreen Agent Workspace windows onto the user's active output with Oklch framing & squircle clips without mutating `poise-wm` or stealing focus.
  - MCP `resources/subscribe`, `resources/unsubscribe`, resource update notifications, and 4 new tools (`poise_wait_for_window`, `poise_create_agent_workspace`, `poise_destroy_agent_workspace`, `poise_peek_workspace` — 16 tools total).
  - `poisectl ai {watch, wait-window, workspace create/destroy, peek}` CLI subcommands + Tier 3 E2E integration tests.

### `v0.3` M3 — Visual Agent Feedback, Living Oklch Halos, Liquid Glass Badges & Ghost Layout Previews (`main` `d00b956`)
- **Status:** Shipped
- **Scope:**
  - Living perceptually uniform linear-light Oklch agent presence halos (`working` with deterministic time-phase breathing modulation, `needs_approval` warm amber/gold with high-contrast rim, `done` crisp emerald, `error` coral/crimson, `observing` violet-indigo) + frosted Liquid Glass corner status indicator pills (`SceneNodeKind::LiquidGlassRect` + `SceneNodeKind::HaloOutline`) in `poise-scene` + `poise-render`.
  - Deterministic bounded-decay Visual Provenance Pulses (`ProvenancePulse` for `capture` and `arrange`) rendering a luminous rim highlight whenever an AI agent observes (`capture_window`) or rearranges a window.
  - Non-destructive Ghost Layout Preview Mode (`LayoutPreviewMode` in `CompositionModeStack`) dimming the live desktop underneath and projecting translucent zero-copy `CloneNode` ghost tiles + Oklch target outlines + frosted Liquid Glass HUD banner before human sign-off (`Enter`/`ai.commit_preview` commits atomically with undo checkpoint; `Escape`/`ai.cancel_preview` dismisses with zero mutation).
  - JSON-RPC 2.0 `ai.preview_layout` (`commands` / `recipe` / `arrange_workspace`), `ai.commit_preview`, `ai.cancel_preview` with live `mode.changed` notifications, 3 new MCP tools (`poise_preview_layout`, `poise_commit_preview`, `poise_cancel_preview` — 19 tools total), and `poisectl ai {preview, commit-preview, cancel-preview}`.
  - Hermetic Mesa `llvmpipe` golden-frame visual regression tests (`agent_halos_and_badges.png`, `ghost_layout_preview_mode.png`) + Tier 3 E2E integration tests.

### `v0.3` M4 — Multi-Agent Spatial Sandboxes, Scoped Capability Tokens, Audit Journal & Constraint Spatial Solver (`main` `8f98541`)
- **Status:** Shipped (completes the full `v0.3` AI-Native Compositor cycle)
- **Scope:**
  - Multi-agent scoped capability tokens and live session registry (`AgentSessionRegistry` + `ScopedAgentToken` in `poise-ai/src/session.rs`): `ai.mint_token`, `ai.authenticate`, `ai.list_sessions`, and immediate live `ai.revoke_token`, preserving backward-compatible local admin connections while strictly enforcing `AgentCapabilities` and `allowed_workspaces` across mutations, `capture_window`, workspace reads, and event streams for connections that use a token. A connection without a token is full admin.
  - Bounded ring-buffer `AuditJournal` (`poise-ai/src/audit.rs`) recording every `POISE_AI_SOCK` control-plane RPC (`seq`, `timestamp_ms`, `agent_id`, `token_id`, `method`, `workspace`, `windows`, `outcome: allowed | denied | dry_run | failed`, `detail`) exposed via `ai.audit_log`, `poisectl ai audit`, MCP tool `poise_get_audit_log`, and MCP resource `poise://desktop/audit`.
  - Pure-Rust deterministic Constraint-Based Spatial Layout Solver (`poise-wm/src/solver.rs`) supporting `PaneRole::{Primary, Secondary, Reference, Utility}`, `PinnedEdge::{Left, Right, Top, Bottom}`, weights, `min_width`/`min_height`, and aspect-ratio-aware split orientation selection with `proptest`-verified non-overlapping, in-bounds, permutation-stable geometric invariants, wired into `WmState` (`apply_solved_layout`, `dry_run_solved_layout`, undo checkpoints, and Ghost Layout Preview Mode) and `ai.solve_layout`.
  - 5 new MCP tools (`poise_mint_token`, `poise_revoke_token`, `poise_list_sessions`, `poise_get_audit_log`, `poise_solve_layout` — 24 tools total) + 3rd MCP resource (`poise://desktop/audit`), plus `poisectl ai {token, audit, solve}`.
  - Multi-agent Tier 3 E2E isolation & reliability test (`tier3_m4_multi_agent_sandboxes_tokens_audit_and_spatial_solver`) booting headless Poise + real Wayland clients + concurrent scoped Agent Alpha & Agent Beta sandboxes + human workspace verifying zero cross-sandbox leakage, live revocation, audit logging, and end-to-end MCP round-trips.

---

## Active Cycle: `v0.4` — Virtual Input Injection, Daily-Driver Dogfood Integration & Vulkan/HDR

### `v0.4` M1 — Capability-Scoped Direct Virtual Input Injection & Zero-Focus-Steal Agent Automation (`main` `64ec863`)
- **Status:** Shipped
- **Scope:**
  - Explicit opt-in `AgentCapabilities::inject_input` capability gate (defaulting to `false` on minted scoped tokens via `AgentCapabilities::scoped_default()`, opt-in via `ai.mint_token` / `poisectl ai token mint --inject-input`, while preserving local-admin opt-in semantics).
  - Pure-Rust typed virtual input definitions, Linux evdev keycode mapping, US-layout ASCII/printable text keystroke encoding, and pointer button/action parsing in `poise-ai/src/virtual_input.rs` (`ai.send_key`, `ai.type_text`, `ai.click_window`, `ai.scroll_window`).
  - Zero-focus-steal, window-targeted synthetic Wayland input delivery (`poise-backend/src/virtual_input.rs`) emitting valid `wl_pointer` (`enter` → `motion` → `button`/`axis` → `frame` → `leave`) and `wl_keyboard` (`enter` → `modifiers` → `key` → `leave`) wire events directly to the target window's Wayland client — working seamlessly on offscreen `WorkspaceKind::Agent` sandboxes without moving the human cursor, switching workspaces, or modifying `Seat` focus.
  - Real-time human transparency via deterministic `ProvenanceKind::Input` `ProvenancePulse` on the target window, structured `EventTopic::Input` (`input.injected`) `AiEvent` notifications, and full `AuditJournal` recording of every allowed and denied injection call.
  - 4 new MCP tools (`poise_send_key`, `poise_type_text`, `poise_click_window`, `poise_scroll_window` — 28 tools total) + `poisectl ai {key, type, click, scroll}` CLI subcommands.
  - Tier 3 E2E isolation & delivery verification (`tier3_v04_m1_scoped_virtual_input_without_stealing_human_focus`) driving real `wl_seat` / `wl_pointer` / `wl_keyboard` Wayland clients to assert exact event delivery on offscreen Agent workspaces, zero synthetic events or focus theft on the Human workspace, capability & cross-sandbox denials in `ai.audit_log`, and end-to-end MCP tool round-trips.

### `v0.4` M2 — Declarative AI Workflow Runner, Named Desktop Context Profiles & Native Liquid Glass Agent Command Deck HUD (`main` `18ee3f8`)
- **Status:** Shipped
- **Scope:**
  - Declarative multi-step AI Workflow Runner (`poise-ai/src/workflow.rs`, `ai.run_workflow`, `poisectl ai workflow run <plan.json>`, MCP tool `poise_run_workflow`) with up-front atomic capability & workspace-sandbox pre-flight validation, automatic `WmRollbackToken` / `WmHistory` rollback on runtime error, and structured `WorkflowRunReport` (per-step `Ok | Failed | Skipped` + captured PNG references).
  - Named Desktop Context Profiles (`poise-wm/src/profile.rs`): built-in `"deep-code"`, `"pr-review"`, `"ai-swarm-watch"`, plus dynamic `save_profile`, `apply_profile` (with `dry_run`, Ghost Layout Preview Mode `preview`, and undo checkpoints), `list_profiles`, and `delete_profile` exposed via `POISE_AI_SOCK`, `poisectl ai profile {list, save, apply, delete}`, MCP tools (`poise_save_profile`, `poise_apply_profile`, `poise_list_profiles`, `poise_delete_profile`), and MCP resource `poise://desktop/profiles` (4 resources total).
  - Native linear `F16` Liquid Glass Agent Command Deck HUD (`AgentHudMode` in `poise-input/src/mode.rs`, toggled via `Mod+Shift+A`, `ai.toggle_agent_hud`, `poisectl ai hud`, MCP tool `poise_toggle_agent_hud` — 34 tools total): centered frosted `LiquidGlassRect` deck displaying live zero-copy `CloneNode` thumbnail cards for every active `WorkspaceKind::Agent` and agent-annotated window with live Oklch status halos (`working`, `needs_approval`, `done`, `error`) and interactive keyboard/pointer controls (`Left`/`Right`/`Tab`, `Enter` peek/focus, `u` undo, `Escape` dismiss).
  - Hermetic Mesa `llvmpipe` golden-frame visual showcase (`crates/poise-render/tests/goldens/agent_hud_command_deck.png`) + Tier 3 E2E integration test (`tier3_v04_m2_workflows_profiles_and_agent_hud`).

### `v0.4` M3 — Semantic Auto-Routing Rules, Compositor-Native Visual Diff / `dhash64` Triggers & Persistent AI Config (`main` `1d3ceee`)
- **Status:** Shipped
- **Scope:**
  - Pure-Rust deterministic `SemanticRuleEngine` (`poise-wm/src/rules.rs`, zero regex/Wayland/GPU deps) with `*`/`?` glob + title substring `RuleMatcher`, `FocusPolicy::{Focus, NoFocus, Peek}`, and `RuleAction` (`assign_workspace`, `auto_create_agent_workspace`, `floating`, `mark`, `annotation`) evaluated atomically on initial Wayland toplevel commit (and optionally on title/app_id updates when `!initial_only`), routing spawned agent GUI apps into sandboxed `WorkspaceKind::Agent` workspaces with zero human focus theft.
  - Pure-Rust compositor-native perceptual hashing (`compute_dhash64`, `dhash_hamming_distance`) and tile-based RGBA8 visual differ (`diff_rgba_frames` → `VisualDiff { prev_hash, next_hash, hamming_distance, changed_pixel_ratio, dirty_regions }`) in `poise-ai/src/vision.rs` with deterministic unit + `proptest` invariants.
  - Upgraded `ai.capture_window` returning `dhash64` and supporting `if_changed_since_hash` PNG short-circuiting (`unchanged: true`, omitting PNG payload and MCP image blocks to save bandwidth & Vision-LLM tokens), plus per-session `ai.capture_window_diff` and zero-polling commit-driven `ai.wait_for_visual_change`.
  - Persistent `AiStateBundle { profiles, rules }` JSON/TOML export & import (`ai.export_config`, `ai.import_config`, `poisectl ai config {export, import}`), `poisectl ai rule {add, remove, list}`, `poisectl ai watch-visual`, 5 new MCP tools (`poise_add_rule`, `poise_remove_rule`, `poise_list_rules`, `poise_capture_window_diff`, `poise_wait_for_visual_change` — 39 tools total), and 5th MCP resource (`poise://desktop/rules`).
  - Tier 3 E2E integration test (`tier3_v04_m3_semantic_rules_visual_diff_and_config_roundtrip`) verifying zero-focus-steal auto-routing on real Wayland clients, conditional `dhash64` short-circuiting, zero-polling visual-change wakeups with accurate `dirty_regions`, TOML/JSON config round-trips, and MCP tools/resources.

### `v0.4` M4 — Deterministic Time-Travel Session Timeline, Interactive Timeline Scrubbing Mode & Real-Time Compositor/AI Telemetry (`main` `d4be89b`)
- **Status:** Shipped (completes the full `v0.4` AI-Native Autonomous Desktop cycle)
- **Scope:**
  - Bounded ring-buffer `TimelineRecorder` (`poise-ai/src/timeline.rs`) capturing lightweight `TimelineKeyframe` metadata paired with restorable `WmSnapshot` checkpoints across desktop & AI transitions (window open/close, transactions, recipes, profiles, workflows, undo/redo, and explicit `ai.timeline_mark`), plus pure-Rust `timeline_diff(from, to) -> LayoutDiff` and atomic undoable `WmState::restore_snapshot_with_undo` (supporting `dry_run: true`, Ghost Layout Preview Mode `preview: true`, and live restore + `ai.undo`).
  - Pure-Rust bounded-memory `TelemetryCollector` & `DesktopTelemetrySnapshot` (`poise-ai/src/telemetry.rs`) tracking real-time compositor render metrics (total frames, last/avg/p95 frame time µs, direct-scanout vs GPU-composite counters, active outputs/windows/agent workspaces) and AI control-plane stats (total & per-method RPC counts, allowed/denied/dry-run/failed counts, `capture_window` `dhash64` cache hits, active scoped sessions, workflow runs/rollbacks, visual-diff trigger wakeups).
  - Non-destructive Interactive Timeline Scrubbing Mode (`TimelineScrubMode` in `poise-input/src/mode.rs`, toggled via `Mod+Shift+T` or `ai.scrub_timeline`) floating a linear `F16` Liquid Glass scrubber bar with keyframe pips and glowing playhead over translucent zero-copy `CloneNode` historical ghost previews with Oklch target rings (`Left`/`Right`/`h`/`l` scrub, `Enter` restore with undo checkpoint, `Escape` cancel).
  - 6 new JSON-RPC 2.0 RPCs (`ai.timeline_list`, `ai.timeline_diff`, `ai.timeline_mark`, `ai.timeline_restore`, `ai.scrub_timeline`, `ai.get_telemetry`), 6 new MCP tools (`poise_timeline_list`, `poise_timeline_diff`, `poise_timeline_mark`, `poise_timeline_restore`, `poise_scrub_timeline`, `poise_get_telemetry` — 45 tools total), 2 new MCP resources (`poise://desktop/timeline`, `poise://desktop/telemetry` — 7 resources total), and `poisectl ai timeline {list, diff, mark, restore, scrub}` + `poisectl ai telemetry`.
  - Hermetic Mesa `llvmpipe` golden-frame visual showcase (`crates/poise-render/tests/goldens/timeline_scrub_overlay.png`) + Tier 3 E2E integration test (`tier3_v04_m4_timeline_time_travel_and_telemetry`).

---

## Active Cycle: `v0.5` — Spatial Intent Intelligence, Daily-Driver Dogfood Consolidation & Vulkan/HDR

### `v0.5` M1 — Deterministic Natural-Language Spatial Intent Compiler & Native Liquid Glass Command Palette (`main` `a1fe55b`)
- **Status:** Shipped
- **Scope:**
  - Pure-Rust deterministic Natural-Language Spatial Intent Compiler (`poise-ai/src/intent.rs`, zero regex/network/Wayland/GPU deps, `proptest`-fuzzed panic-free) compiling plain-English intents against the live `SemanticDesktopSnapshot` into typed `CompiledIntent { summary, confidence, matched_windows, plan: IntentAction }`: weighted edge-pinned & tiled spatial layouts (`"put terminal left 60% and browser right"`, `"tile editor 70% logs 30%"`, `"pin notes right 25%"`), named profiles & recipes, agent workspace peek & semantic auto-routing rules, time-travel undo/redo/scrub/checkpoints, window annotations, modes, and captures.
  - Wired `ai.compile_intent { text, dry_run?, preview?, execute? }` and `ai.toggle_command_palette { enabled?, initial_query? }` on `POISE_AI_SOCK` enforcing full `AgentCapabilities`, `allowed_workspaces` sandboxing, `AuditJournal` logging, and `TelemetryCollector` intent counters, plus `poisectl ai do "<intent>" [--preview|--dry-run]`, `poisectl ai palette [query]`, and 2 new MCP tools (`poise_run_intent`, `poise_toggle_command_palette` — 47 tools total).
  - Native non-destructive linear `F16` Liquid Glass Command Palette Mode (`CommandPaletteMode` in `poise-input/src/mode.rs`, toggled via `Mod+P` or `ai.toggle_command_palette`) rendering a floating centered `LiquidGlassRect` palette with Oklch focus rim, tokenized query bar, quick suggestion chips, and simultaneous translucent zero-copy `CloneNode` ghost target layout tiles underneath when a spatial preview is attached.
  - 10th hermetic Mesa `llvmpipe` golden-frame visual showcase (`crates/poise-render/tests/goldens/command_palette_intent_preview.png`) + Tier 3 E2E integration test (`tier3_v05_m1_intent_compiler_and_command_palette`).

### `v0.5` M2 — Spatial Visual Callouts, Spotlight Focus Dimming & Guided Agent Walkthrough Overlays (`main` `b19a06d`)
- **Status:** Shipped
- **Scope:**
  - Pure-Rust spatial overlay engine (`poise-scene/src/overlay.rs`, `poise-ai/src/overlay.rs`, zero Smithay/Wayland/DRM/GPU deps) with `CalloutKind::{Highlight, BoundingBox, PointerBeacon, CalloutCard}`, perceptually uniform `CalloutAccent::{Info, Warning, Success, Urgent}`, window-local `SpatialCallout` (clamped cleanly to window bounds with deterministic `now_ms` expiration), `SpotlightConfig` (whole-window + 4-strip region cutouts), and atomic multi-step `WalkthroughGuide` / `WalkthroughStep` transitions.
  - Projected active callouts, Spotlight Focus Dimming scrims, Oklch region boxes & pulsing beacons, frosted Liquid Glass callout cards, and a bottom-center Liquid Glass walkthrough progress HUD directly inside `SceneReconciler` (`poise-scene/src/reconciler.rs`).
  - Wired 7 `POISE_AI_SOCK` RPCs (`ai.set_callouts`, `ai.clear_callouts`, `ai.list_overlays`, `ai.set_spotlight`, `ai.start_walkthrough`, `ai.step_walkthrough`, `ai.stop_walkthrough`) enforcing `AgentCapabilities::annotate` + `allowed_workspaces` sandboxing, `AuditJournal` logging, `TelemetryCollector` overlay/walkthrough counters, and `EventTopic::Overlay` structured notifications.
  - Extended `poise-ai/src/intent.rs` with natural-language spotlight/callout intents (`"spotlight focused"`, `"spotlight terminal"`, `"clear spotlight"`, `"clear callouts"`, `"highlight ..."`, `"stop walkthrough"`), exposed 6 new MCP tools (`poise_set_callouts`, `poise_clear_callouts`, `poise_set_spotlight`, `poise_start_walkthrough`, `poise_step_walkthrough`, `poise_stop_walkthrough` — 53 tools total) + 8th MCP resource (`poise://desktop/overlays`), and added `poisectl ai {callout, spotlight, walkthrough}`.
  - 11th hermetic Mesa `llvmpipe` golden-frame visual showcase (`crates/poise-render/tests/goldens/spatial_callouts_and_spotlight.png`) + Tier 3 E2E integration test (`tier3_v05_m2_spatial_callouts_spotlight_and_walkthrough`).

### `v0.5` M3 — Human-in-the-Loop Agent Approval Queue & Human-Priority Focus Guard (`main` `066216d`)
- **Status:** Shipped
- **Scope:**
  - Extended `AgentCapabilities` / `ScopedAgentToken` with optional `require_approval_for: Vec<Capability>` (default empty for backward compatibility; configurable via `ai.mint_token` and `poisectl ai token mint --require-approval ...`) and added bounded pure-Rust `ApprovalQueue` (`poise-ai/src/approval.rs`) gating mutating & input-injection RPCs into `Pending` approval requests that activate Poise's warm amber Oklch `NeedsApproval` halo, emit `approval.requested` / `approval.resolved` on `EventTopic::Approval`, record `AuditOutcome::PendingApproval` / `Denied` / `Allowed` in `AuditJournal`, and execute atomically on `ai.approve_request` (or drop with zero side effects on `ai.reject_request`).
  - Added pure-Rust Human-Priority `FocusGuard` (`poise-wm/src/focus_guard.rs`) tracking real human keyboard & pointer activity timestamps (`record_human_input(now_ms)`) and evaluating `check_agent_action` (`Allow | DeferToApproval | Block`) to shield the human's focused window during interaction cooldowns and protect configured workspaces while leaving offscreen `WorkspaceKind::Agent` sandboxes unrestricted.
  - Wired `ai.list_approvals`, `ai.approve_request`, `ai.reject_request`, `ai.set_focus_guard`, and `ai.get_focus_guard`, exposed `focus_guard` & `pending_approvals` in `SemanticDesktopSnapshot` and `DesktopTelemetrySnapshot`, extended `poise-ai/src/intent.rs` (`"enable focus guard"`, `"disable focus guard"`, `"list approvals"`, `"approve pending"`, `"reject pending"`), exposed 4 new MCP tools (`poise_list_approvals`, `poise_approve_request`, `poise_reject_request`, `poise_set_focus_guard` — 57 tools total) + 9th MCP resource (`poise://desktop/approvals`), and added `poisectl ai {approvals, approve, reject, focus-guard}`.
  - Integrated pending approval count badge, active Focus Guard indicator pill, Liquid Glass approval action bar, and `a`/`x` keyboard shortcuts into `AgentHudMode` (`poise-input/src/mode.rs`), checked in the 12th hermetic Mesa `llvmpipe` golden-frame visual showcase (`crates/poise-render/tests/goldens/approval_queue_hud_overlay.png`), and added Tier 3 E2E verification (`tier3_v05_m3_approval_queue_and_focus_guard`).

### `v0.5` M4 — Multi-Agent Handoff Protocol, Audited Role Presets, Automatic MCP Token Auth, Self-Discovery Diagnostics & AI-Native Guide (`main` `1815c69`)
- **Status:** Shipped (completes `v0.5` M1–M4 AI-Native Spatial Intelligence & Multi-Agent Collaboration cycle)
- **Scope:**
  - Pure-Rust bounded `AgentHandoffStore` & `HandoffPacket` (`poise-ai/src/handoff.rs`) with `Open | Claimed | Completed | Cancelled` lifecycle, checklist items, target-agent routing, and workspace-sandboxed RPCs (`ai.create_handoff`, `ai.list_handoffs`, `ai.claim_handoff`, `ai.complete_handoff`) wired to `AuditJournal`, `TelemetryCollector`, and live `EventTopic::Handoff` (`handoff.created`, `handoff.claimed`, `handoff.completed`, `handoff.cancelled`) notifications.
  - Audited least-privilege `AgentRolePreset::{Observer, LayoutCopilot, SandboxedRunner, SupervisedOperator, Admin}` (`poise-ai/src/session.rs`) integrated into `ai.mint_token` and `poisectl ai token mint --preset <name>`, enforcing explicit non-empty `allowed_workspaces` on `SandboxedRunner` and approval gates on `SupervisedOperator`.
  - Live self-discovery RPC `ai.describe_capabilities`, automatic `POISE_AI_TOKEN` authentication in `poisectl mcp` and `SocketMcpBridge::connect_env`, plus `poisectl ai {mcp-config, doctor, describe, handoff {create, list, claim, complete}}`.
  - Exposed 5 new MCP tools (`poise_create_handoff`, `poise_list_handoffs`, `poise_claim_handoff`, `poise_complete_handoff`, `poise_describe_capabilities` — **62 tools total**) and 10th MCP resource (`poise://desktop/handoffs`), authored [AI_NATIVE_GUIDE.md](AI_NATIVE_GUIDE.md), and added Tier 3 E2E verification (`tier3_v05_m4_agent_presets_handoff_and_self_discovery`).

---

## Active Cycle: `v0.6` — Daily-Driver Dogfood Consolidation & Vulkan/HDR

### `v0.6` M1 — Daily-Driver Dogfood Consolidation (`feat/v0.6-m1-dogfood-consolidation`)
- **Status:** Shipped
- **Scope:**
  - Integrated and stabilized all six daily-driver dogfood branches plus follow-ups onto `main`:
    - **XWayland (`main` `6c3d344`):** seamless legacy X11 app support via lazy `xwayland-satellite`, `xdg_popup` placement/rendering, and first-commit placement policy.
    - **Screencopy & Portals (`main` `795fe0c`, sandbox filter `2f17bd4`):** `wlr-screencopy-unstable-v1`, `ext-image-copy-capture-v1`, and `xdg-desktop-portal` screen-sharing/recording sessions.
    - **Output Management (`main` `b6c22a8`):** `wlr-output-management-unstable-v1`, `wlr-gamma-control-v1`, dynamic multi-monitor hotplug/mode/scale/position configuration (`kanshi`/`wdisplays`).
    - **Input & IME (`main` `5362b83`, sandbox filter `700dc72`, IME popups `feat/v0.6-m1-dogfood-consolidation`):** keyboard layouts, touchpad gestures, pointer acceleration, `text-input-v3` / `input-method-v2` IME support with composited cursor-rect `zwp_input_popup_surface_v2` candidate popups.
    - **Desktop Compat & Sway/SwayFX Parity (`main` `dd11e77`, `8364e63`, `3355ec2`, `e860aca`, `95ba8c3`, `02a6fac`, `4bbacfb`, `7e3236c`, `feat/v0.6-m1-dogfood-consolidation`):** full Sway tree commands & IPC parity, client fullscreen, SceneFX glass + window blur/shadows (including per-window `blur` and `shadows` overrides), arbitrary-command `for_window` rules, `workspace_transform`, tabbed/stacked views (`hide_lone_tab` + optional `tab-strip` frosted `LiquidGlassRect` styling), 1:1 logical surface clipping, and systemd/D-Bus session activation.
    - **Hardware Crash-Safety & Shakedown (`main` `ed9b53e`, `f595725`, `9664a80`, `4df82b3`, `a79f422`):** recovery from lost page flips (a lost GL context after a GPU reset is not recovered), panic-safe VT restoration, explicit sync acquire waits, clean child environment, login session (`poise-session`), and virtual KMS harness (`dev/run-vkms.sh`).

### `v0.6` M2 — Vulkan / HDR Linear Compositor Backend (`feat/v0.6-m2-vulkan-hdr`)
- **Status:** Shipped as a renderer with offscreen tests. The real screen is always drawn with GLES3; there Vulkan is only probed. HDR10 output goes through GLES3, assumes a 1000-nit screen and is not confirmed on hardware.
- **Scope:**
  - **Pure-Rust Color Management & HDR Domain Model (`poise-math/src/color_management.rs`, `poise-scene/src/surface.rs`, zero Smithay/Wayland/DRM/GPU deps):** CIE 1931 chromaticities, named & custom color primaries (sRGB/BT.709, Display-P3, DCI-P3, BT.2020, Adobe RGB, PAL/NTSC/XYZ), transfer functions (sRGB, Gamma 2.2/2.8, BT.1886, SMPTE ST 2084 PQ, ARIB STD-B67 HLG, ExtendedLinear/scRGB, arbitrary Power), exact RGB↔XYZ + Bradford chromatic adaptation 3×3 gamut matrices, reference-white luminance anchoring, ITU-R BT.2408 Hermite knee tone-mapping, Oklch working-space gamut conversion, and per-surface/per-output `ColorDescription` + `RenderingIntent` with deterministic unit & `proptest` invariants.
  - **Wayland `wp-color-management-v1` (version 2) Protocol (`poise-backend/src/protocols/color_management.rs`):** Advertises supported intents (including `absolute_no_adaptation`), parametric/HDR/Windows-scRGB features, non-deprecated named TFs, and named primaries; implements per-output color descriptions (`wp_color_management_output_v1`), double-buffered per-surface descriptions (`wp_color_management_surface_v1`), preferred feedback (`wp_color_management_surface_feedback_v1`), live `image_description_changed` / `preferred_changed2` notifications, and `wp-security-context-v1` Flatpak sandbox allowlist compatibility, verified by Tier 3 Wayland client E2E tests (`crates/poise-harness/tests/color_management.rs`).
  - **Stage 2 Native Vulkan 1.3 Linear `F16` / HDR10 Plane 4 Renderer (`poise-render/src/vulkan/`, `poise-render/src/pipeline.rs`, `poise-render/shaders/vulkan/*.comp`):** Dynamically loaded `libvulkan.so.1` Vulkan 1.3 compute pipeline operating on `RGBA16F` working targets across all `RenderGraph` passes (Oklch halos & $C^2$ squircles, per-surface color-managed composition, Dual-Kawase frosted blur, analytical shadows, Liquid Glass optics, glyph atlas text, and BT.2408 tone-mapped SDR / HDR10 BT.2020 PQ / HLG / scRGB / 10-bit `A2B10G10R10` output), selectable via `--renderer auto|gles|vulkan` and `config.renderer` with graceful GLES3 fallback, plus direct-scanout `ColorSpaceMismatch` protection.
  - **DRM/KMS HDR10 Connector Properties (`poise-backend/src/drm/hdr.rs`, `drm/scanout.rs`):** CTA-861-G `HDR_OUTPUT_METADATA` property blobs, `Colorspace` (`BT2020_RGB` / `Default`), `max bpc`, 10-bit `XRGB2101010`/`ABGR2101010` swapchain negotiation when `output <name> hdr on` is enabled and supported, and hermetic Mesa Lavapipe Vulkan 1.3 HDR tests inside `nix flake check` (`crates/poise-render/tests/vulkan_hdr.rs`).

---

## Active Cycle: `v0.7` — 10× Architecture, Rendering & Performance Upgrade

Three-wave architectural upgrade spanning runtime performance, strict crate quarantine, scene/rendering modernization, and layout/windowing ergonomics:

- **Wave 1 (`v0.7` M1a / M1b / M1c — Complete):** Zero-poll runtime/cursor/sync (`M1a`), Sway parity & WM perf (`M1b`), and AI quarantine, default-on `ai` feature flag & crate hygiene (`M1c`).
- **Wave 2 (`v0.7` M2):** Hierarchical `Mat4` `WindowGroup` scene graph + unified `f64` springs, GLES3 partial-damage + color management + batched `cosmic-text` typography + visual polish, followed by a live zero-copy Vulkan 1.3 hybrid (graphics + compute) backend.
- **Wave 3 (`v0.7` M3):** Stateful pluggable `LayoutEngine` + traditional floating/snap-to-edge + live dynamically scaled windows (prioritized first), followed by composable mode stack & animated Exposé/Overview.

### `v0.7` M1a — Zero-Poll Event Loop, Cursor Fast-Path, Explicit Sync & Surface Lifecycle (`main` `6cacc97`)
- **Status:** Shipped (Wave 1, Track 1)
- **Scope:**
  - **Unified Zero-Poll `calloop` Runtime (`poise-backend/src/runtime.rs`, `safety.rs`, `keys.rs`, `ipc.rs`, `ai_ipc.rs`):** Deduplicated all 4 backend event loops (`drm`, `nested`, `offscreen_gles`, `headless`) onto a single `calloop::EventLoop<'static, PoiseState>` (deleting `idle_loop`, the 4–5 ms polling timeout, and the perpetual 8 ms `tick_frame` timer). Registered `Display::backend().poll_fd()`, Wayland listeners, `SWAYSOCK` IPC, `POISE_AI_SOCK` IPC, `IdleNotifierState`, `linux-drm-syncobj-v1` acquire blockers, XWayland lazy sockets, `WinitEventLoop`, and an async-signal-safe shutdown `eventfd` directly on the single loop, arming timers only while animations, key repeats, AI wait deadlines, or in-flight KMS flip watchdogs are active. Converted `IpcClient` and `AiIpcClient` writes to permanently non-blocking per-client outbound queues with dynamic `Interest::READ`/`Interest::BOTH` registration.
  - **Real VBlank Timestamps, Per-Output Callbacks & Per-Output Damage (`drm/mod.rs`, `drm/scanout.rs`, `desktop_compat.rs`, `state.rs`):** Preserved `DrmEventMetadata` monotonic timestamps and sequences, scoped `wl_surface.frame` and `wp_presentation_feedback` strictly to surfaces visible on the CRTC that flipped (stamping `Kind::Vsync | Kind::HwCompletion | Kind::HwClock`, plus `Kind::ZeroCopy` on Direct Scanout), and gave each `KmsOutputPresenter` its own `DamageTracker` so multi-output `WaitingVBlank` never loses damage.
  - **Hardware Cursor Fast-Path, Xcursor Theme Loader & Guaranteed Software Fallback (`poise-backend/src/xcursor.rs`, `drm/scanout.rs`, `drm/mod.rs`, `drm/health.rs`):** Replaced `mark_all_outputs_dirty()` on pointer motion with per-output `cursor_dirty` tracking and cursor-plane-only atomic flips (`PresentOutcome::CursorOnly`, zero GLES3 re-composite). Added pure-Rust Xcursor theme discovery/parsing (`XCURSOR_THEME`, `XCURSOR_SIZE`, `XCURSOR_PATH`, `XDG_DATA_DIRS`, `index.theme` `Inherits=`, per-shape fallback), uploaded real cursor textures to the GLES3 software-cursor path, and re-rendered with software cursor enabled if KMS rejects the cursor plane (fixing silent cursor disappearance).
  - **Explicit Sync Release Fences & Surface/Buffer Lifecycle Fixes (`state.rs`, `nested.rs`, `drm/scanout.rs`, `protocols/screencopy.rs`):** Retained sampled `RendererBuffer`s on GLES3 composited frames until the GLES finish `SyncPoint` fence signals via a one-shot calloop watcher (eliminating the `linux-drm-syncobj-v1` release race), called `forget_surface` in `CompositorHandler::destroyed` and cleaned up detached subsurfaces (eliminating permanent VRAM/RAM/DMA-BUF fd leaks), made DMA-BUF GLES import lazy (skipped completely on Direct Scanout), replaced the 66 MB/commit 4K `wl_shm` double-copy hot path with zero-copy commit staging + `damage_buffer` partial `update_memory` + on-demand lazy `capture_window_rgba`, and converted DMA-BUF screencopy completion to async fence watchers.
  - **Verification:** Added targeted unit tests (`ipc`, `ai_ipc`, `xcursor`, `drm/health`, `runtime`) and Tier 3 integration tests (`crates/poise-harness/tests/runtime_lifecycle.rs`), passing `cargo fmt`, `cargo clippy --workspace --all-targets -- -D warnings`, `cargo nextest run --workspace`, and `nix flake check`.

### `v0.7` M1b — True Sway Drop-In Parity & WM Hot-Path Optimization (`main` `4e7a904`)
- **Status:** Shipped (Wave 1, Track 2)
- **Scope:**
  - **WM Hot-Path Optimization & Criteria Engine (`poise-wm`):**
    - Fixed `WmState::clone_without_history()` to construct cloned state directly without deep-cloning `WmHistory` (up to 128 `WmSnapshot`s).
    - Separated `dirty_layout`, `dirty_floating`, and `dirty_focus` in `PendingChanges`: `raw_focus` no longer triggers workspace relayouts unless a `Tabbed`/`Stacked` active child changes; `WmSnapshot::structural_eq` excludes monotonic `focus_seq`, paired with `WmState::layout_rev` so focus hovers never flood `TimelineRecorder`.
    - Added `begin_floating_drag` / `update_floating_drag` / `end_floating_drag` on `WmState` updating only the dragged floating subtree without tiled `arrange_workspace` or `LayoutChanged` churn on 1000 Hz pointer motion, committing a single layout/timeline checkpoint on release and enforcing `floating_minimum_size`/`floating_maximum_size`.
    - Pre-compiled regex caches on `WindowCriteria` and `WindowRule` (plus bounded cache in `pattern_matches`), and fixed split floating `[floating]`/`[tiling]` criteria to use `WmState::is_floating(c.id)`.
  - **CSD Move/Resize & Configurable `floating_modifier` (`poise-backend`, `poise-scene`):**
    - Implemented `XdgShellHandler::{move_request, resize_request}` supporting all 8 resize edges/corners with `xdg_toplevel::State::Resizing`, unified `floating_limits()`, and configurable `floating_modifier <mod|none> [normal|inverse]`.
  - **Real-World Sway Config Parity & Complete Reload Diffing (`poise-config`, `poise-wm`, `poise-backend`):**
    - Implemented `set $var <value>` (longest-name-first expansion), `\` line continuations, `include <path-or-glob>` (pure-Rust glob expansion, `~`/relative resolution, cycle guard), `assign [criteria] [→] [number] <workspace>`, `floating_modifier`, `floating_minimum_size`, `floating_maximum_size`, `workspace_auto_back_and_forth` (and `--no-auto-back-and-forth`), `smart_gaps`, `smart_borders`, `hide_edge_borders`, `default_floating_border`, `mouse_warping`, per-output `output <sel> bg ...`, `focus_follows_mouse yes|no|always`, `focus_on_window_activation smart|urgent|focus|none`, and structured `ConfigWarning` diagnostics.
    - Completed `ConfigDiff` (`layer_effects_changed`, `window_rules_changed`, `workspace_outputs_changed`, `behavior_changed`) and wired it into `reload_config()`: deleted `layer_effects` are cleanly removed and `applied_window_rules` is remapped for unchanged rules so `for_window` (e.g. `floating toggle`) never re-fires on reload.
  - **Sway IPC Parity (`poise-ipc`, `poise-wm`, `poise-backend`):**
    - Populated `"old"` workspace node in `workspace` `focus` events (including reaped empty workspaces), wired `MessageType::SendTick` to broadcast `EventType::Tick`, replaced hardcoded `Mod4`/`space` in `NopTriggered` binding events and hardcoded `current_border_width = 1` with real live values, and exposed real input/seat metadata in `GetInputs`/`GetSeats`.
  - **Verification:** Added unit, `proptest`, `swayipc-types` decode, and Tier 3 Wayland integration tests (`crates/poise-harness/tests/v07_m1b_sway_parity_wm_perf.rs`).

### `v0.7` M1c — AI Quarantine, Default-On Feature Flag & Crate Hygiene (`main` `c195700`)
- **Status:** Shipped (Wave 1, Track 3)
- **Scope:**
  - **Extracted AI-specific subsystems (~3,145 LOC) out of `poise-wm` into `poise-ai`:** Moved `solver.rs`, `profile.rs`, `rules.rs` (`SemanticRuleEngine`), and `focus_guard.rs` (`FocusGuard`) out of `poise-wm` into `poise-ai` (re-exported identically from `poise-ai`). Replaced AI-specific fields on `WmState` with lean, pure generic hooks (`LayoutTreeNode` + `WmCommand::ApplyLayoutTree`, `OpenWindowOptions` + `WmState::open_window_with_options`, `ensure_workspace`, `set_window_floating`), keeping `poise-wm` 100% pure Rust with zero Wayland/Smithay/GPU/AI dependencies.
  - **Default-on `ai` Cargo feature (`default = ["ai"]`) in `poise-backend` & `poise-compositor`:** Made `poise-ai` an optional dependency gated by `ai`, extracted all 9 AI runtime fields, queues, and handlers in `poise-backend/src/state.rs` (plus `profiles`, `semantic_rules`, `focus_guard`) into cohesive `AiRuntimeBridge` / `TelemetryBridge` (`crates/poise-backend/src/ai_bridge.rs`), and gated `ai_ipc.rs` and `virtual_input.rs` behind `#[cfg(feature = "ai")]` with zero-sized no-op stubs when compiled with `--no-default-features` (skipping `poise-ai` compilation entirely during core WM/scene/render iteration while preserving 100% of default-build behavior across all 62 MCP tools, 10 MCP resources, `POISE_AI_SOCK`, and `SWAYSOCK`).
  - **Decomposed largest monolith files (no file >1,500 LOC):**
    - Split `crates/poise-ai/src/protocol.rs` (8,519 LOC) into 14 domain submodules under `crates/poise-ai/src/protocol/` (`mod.rs`, `dto.rs`, `backend.rs`, `client.rs`, `dispatch/{mod,core,workspaces,input_workflow,rules_timeline,overlays_governance,intent}.rs`, `tests/{mod,core,advanced}.rs`).
    - Split `crates/poisectl/src/main.rs` (3,172 LOC) into clean per-command modules under `crates/poisectl/src/cli/` (`mod.rs`, `sway.rs`, `ai/{mod,core,sessions_layout,input_workflow,rules_timeline,overlays,governance}.rs`).
    - Extracted ~5,400 LOC of inline `#[cfg(test)]` tests out of `crates/poise-harness/src/lib.rs` into 6 focused integration test suites under `crates/poise-harness/tests/` (`wayland_core.rs`, `ai_v03_control_plane.rs`, `ai_v04_workflows_profiles.rs`, `ai_v04_rules_timeline.rs`, `ai_v05_intent_overlays.rs`, `ai_v05_governance_handoffs.rs`), shrinking `poise-harness/src/lib.rs` to 1,126 LOC.

### `v0.7` M2a — Hierarchical `Mat4` `WindowGroup` SceneGraph, Unified `f64` Springs, Cached Paint Order, `hit.local_pos` & World-Space Damage (`main` `577c838`)
- **Status:** Shipped (Wave 2, Track 1)
- **Scope:**
  - **Unified `f64` Analytical Springs & Transform Math (`poise-math`):** Replaced sub-stepped `f32` semi-implicit Euler springs with closed-form analytical `f64` damped-harmonic `Spring` & `SpringRect` (underdamped $\zeta < 1$, critically damped $\zeta = 1$, and overdamped $\zeta > 1$ identically `dt`-invariant), added unit-aware settle epsilon presets (`SpringUnit::{Pixels, Normalized, Angle}`), added kinetic `ScrollInertia` + asymptotic `rubber_band` / `rubber_band_clamp` overscroll helpers, and extended `Mat4` with `Affine2D` fast-path decomposition, exact 3D ray-plane `Mat4::unproject_to_z0` (supporting perspective & arbitrary 3D rotations), and `Mat4::transform_rect_aabb`.
  - **Hierarchical `WindowGroup` `SceneGraph` & Removal of `surface_scale` Hacks (`poise-scene`, `poise-backend`):** Wrapped every window's full visual hierarchy (blur, shadow, Oklch border/halo, `SurfaceInstance`/`CrossfadeSurface`, subsurfaces, and AI status badges/provenance) inside a unified `WindowGroup` (`SceneNodeKind::Group`) carrying `Mat4` transform, shared opacity, `only_output`, and shared $C^2$ `Squircle` clip; expressed `workspace_transform`, SwayFX open/show/hide/close animations, and popup/IME transforms via `Mat4` and deleted `SceneNode::surface_scale` completely.
  - **Generation-Cached `collect_paint_order()` (`poise-scene`):** Added monotonic generation tracking on `SceneGraph` and `SurfaceStore` with an interior `Arc<[ResolvedNode]>` paint-order cache so repeated per-frame queries across `poise-input::hit_test_scene`, `poise-backend`, and `RenderGraph::compile` do zero redundant traversals or `Vec` allocations when the graph hasn't changed.
  - **True Inverse-Transformed `hit.local_pos` Pointer Delivery (`poise-input`, `poise-backend`):** Upgraded `hit_test_scene` to honor ancestor `WindowGroup` transforms & squircle clips via `Mat4::unproject_to_z0` (including scaled/rotated/3D-perspective surfaces and buffer-mapped `CloneNode`s), and fixed `forward_pointer_motion_unconstrained` & `pointer_focus_geometry` to derive Smithay's virtual focus origin from `pointer_pos - hit.local_pos` so Wayland clients receive exact inverse-transformed surface coordinates.
  - **World-Space Diff-Driven Damage Tracking (`poise-scene`, `poise-backend`):** Upgraded `DamageTracker` and `SceneGraph::commit_damage_diff` to diff per-node world-space AABBs (`Mat4::transform_rect_aabb`), visual fingerprints, paint order, and same-size client `damage_buffer` sub-rects between frames, automatically emitting tight `old_world_aabb ∪ new_world_aabb` damage rects instead of coarse `mark_full()`.
  - **Verification:** Added `proptest` invariants (`spring`, `mat4`), unit tests (`damage`, `graph`, `reconciler`, `hit_test`), and Tier 3 Wayland integration tests (`crates/poise-harness/tests/v07_m2a_scene_graph_pointer.rs`), passing `cargo fmt`, `cargo clippy --workspace --all-targets -- -D warnings`, `cargo clippy -p poise-backend -p poise-compositor --no-default-features -- -D warnings`, `cargo nextest run --workspace`, and `nix flake check`.

### `v0.7` M2b — GLES3 10× Rendering Polish, Partial-Damage Pipeline, KMS Overlays, Batched HiDPI Typography & Color Management (`feat/v0.7-m2b-gles3-rendering-polish`)
- **Status:** Shipped (Wave 2, Track 2)
- **Scope:**
  - **Real `expanded_damage` Partial Rendering, Buffer-Age Tracking, `DRM_MODE_FB_DAMAGE_CLIPS` & Occlusion Culling (`poise-render/src/gles/`, `graph.rs`, `poise-backend/src/drm/scanout.rs`):** Honored `graph.expanded_damage` via `GL_SCISSOR_TEST` across main composition, backdrop blur, and Liquid Glass passes unioned with per-output swapchain buffer-age damage history (`DamageHistory`) so multi-buffered GBM/EGL surfaces never show stale pixels. Submitted `DRM_MODE_FB_DAMAGE_CLIPS` atomic property blobs on the primary plane when exposed by the kernel/driver. Added front-to-back opaque occlusion culling (`compute_occlusion_culling`) during `RenderGraph::compile` while conservatively preserving backdrop nodes read by active `XrayBlur`/`BackdropBlur`/`LiquidGlass`.
  - **Per-Output Keyed FBO Pools & `XrayBlurCache` (`poise-render/src/gles/pool.rs`):** Replaced single-output FBO/blur fields on `GlesPipeline` with per-output `OutputPoolKey`-indexed `OutputFboPool`s (linear `F16` scene + Dual-Kawase pyramid + Liquid Glass FBOs + independent `XrayBlurCache` + damage history) with clean idle/unplugged eviction, eliminating multi-monitor FBO thrashing and `XrayBlurCache` invalidation.
  - **KMS Hardware Overlay Planes (`OverlayPlanePlan`) & Live `wp_tearing_control_v1` (`poise-render/src/graph.rs`, `poise-backend/src/drm/scanout.rs`, `protocols/tearing_control.rs`, `desktop_compat.rs`):** Extended `KmsScanoutPlan` with `OverlayPlanePlan` promotion and `async_flip` negotiation; claimed hardware `PlaneType::Overlay` planes with atomic `TEST_ONLY` probing and automatic GLES3 fallback; wired `wp_tearing_control_v1` `PresentationHint::Async` into `DRM_MODE_PAGE_FLIP_ASYNC` (`AtomicCommitFlags::PAGE_FLIP_ASYNC`) with safe vsync fallback when unsupported or rejected.
  - **Batched `cosmic-text` / `swash` HiDPI Typography (`poise-render/src/font.rs`, `gles/mod.rs`, `vulkan/mod.rs`, `flake.nix`):** Replaced the 8×12 bitmap font with vector shaping & HiDPI rasterization via pure-Rust `cosmic-text`/`swash` backed by a dynamic 1024×1024 shelf-packed GPU glyph atlas (`Inter-Regular.ttf`, SIL OFL 1.1 embedded hermetically with `flake.nix` `sourceFor` `.ttf`/`.otf` filters), upgrading `GlesPipeline::draw_text` to a single batched `glDrawArrays` call per text run with dirty-rect `glTexSubImage2D` uploads while keeping the Vulkan 1.3 renderer compiling and passing `vulkan_hdr`.
  - **Real `PassKind::OffscreenGroup` & Separable Lanczos-2 `PassKind::MipmapDownscale` (`poise-render/src/gles/mod.rs`, `shaders.rs`, `graph.rs`):** Replaced the no-op stubs with pooled linear `F16` offscreen group rendering (compositing multi-subsurface windows once through their shared $C^2$ squircle clip to eliminate subsurface corner bleed) and a cached separable Lanczos-2 downscale mipmap pyramid for crisp, alias-free Overview/Peek/PiP clones.
  - **GLES3 Shader Correctness, IGN Dithering, Color Management, `mat4 u_transform` & `CustomPass` Hooks (`poise-render/src/shaders.rs`, `gles/`):** Added Interleaved Gradient Noise (IGN) triangular dithering before 8-bit/10-bit quantization, fixed `u_srgb_blend` opacity/premultiplication energy conservation, upgraded squircle/glass/shadow SDF AA to screen-space derivatives `|∇f|` (`dFdx`/`dFdy`), fixed `WINDOW_SHADOW_FRAG_SHADER` interior cutout edge accuracy, added `samplerExternalOES` DMA-BUF Liquid Glass sampling (plus Frame-1 `u_surface_tex` filter completeness), wired full `SurfaceColorTransform` & `OutputColorTransform` (BT.2408 + sRGB/PQ/HLG/Gamma22/scRGB OETFs) into GLES3 for full `wp-color-management-v1` parity, upgraded `QUAD_VERT_SHADER` & `TEXT_BATCH_VERT_SHADER` to `uniform mat4 u_transform`, and added extensible `PassKind::CustomPass` fragment shader hooks.
  - **Verification:** Added comprehensive unit and Mesa `llvmpipe` offscreen GLES3 tests covering all 8 deliverables, visually inspected and refreshed golden frames, and verified `cargo fmt`, `cargo clippy` (default & `--no-default-features`), `cargo nextest run --workspace`, `nix flake check`, and `dev/run-vkms.sh`.

---

## Active Cycle: `v0.8` — Engine and Shell

Poise becomes an engine, and i3 with the SwayFX look one shell on it. Design, contracts and exit criteria: [ENGINE_AND_SHELL.md](ENGINE_AND_SHELL.md).
Steps 1 to 4 change no behaviour. Each step starts from the branch of the step before it, and lands on `main` by itself.

| Step | Work | Needs | Status |
| --- | --- | --- | --- |
| 0 | Baselines (frame time, input latency, idle wakeups) and the dependency check | — | In progress |
| L | Lock: refuse AI capture and input while locked; confirm only when every output shows a later frame | — | In progress |
| 1 | `poise-types` | — | Shipped |
| 2 | `poise-look-fx`: the reconciler moves out of the scene | 1 | Shipped |
| 3 | `poise-desktop` and `Plan`; the look no longer reads the WM | 2 | Queued |
| 4 | Windows 3.1 look as a test fixture | 3 | Queued |
| M3 | `v0.7` M3: stateful layouts, snap-to-edge, live scaled windows, Exposé | 4 | Queued |
| 5 | `World`, and window ids from the engine | 3, live switch phase 1 | Queued |
| 6 | Bindings, config, IPC, AI and modes into `poise-shell-i3` (several branches) | 5 | Queued |
| 7 | The new loop rules, one change each | 0, L, 6 | Queued |
| 8 | `trait Shell` and a small fixture shell | 7 | Queued |

## Dogfood readiness

Gaps closed so Poise runs as the owner's daily session on real hardware (fan-out from the "dogfood readiness" review).

- **Hardware safety & diagnostics** (`feat/dogfood-hardware`, `main` `ed9b53e`): crash-safe DRM session (signal handling, panic hook with crash reports, VT restore), VT switch / suspend pause-resume logging, 500 ms lost-flip watchdog and GPU `DrmEvent::Error` handling, swapchain modifier negotiation fix for Intel Xe2 CCS, multi-GPU guard, journald + rotating `$XDG_STATE_HOME/poise` logs with `POISE_LOG`, per-output frame-time and missed-vblank counters, `poisectl debug dump`, `poise --check-config`, emergency exit chord Ctrl+Alt+Shift+Escape, `dev/run-tty.sh` with an IPC watchdog, `dev/collect-logs.sh`, a session wrapper and `.desktop` file, [HARDWARE.md](HARDWARE.md) and [DOGFOODING.md](DOGFOODING.md). Status: shipped.
- **First on-hardware shakedown** (`fix/hw-shakedown-1`, `main` `f595725`): fixed two connectors hotplugged in one scan sharing a CRTC (only one screen lit), idle outputs never redrawing after pointer motion (screen froze after the first frame), the TTY GL stack on NixOS (`run-tty.sh` uses libglvnd + `/run/opengl-driver`; the dev shell's Mesa with the system `dri_gbm` segfaulted), and test runs hijacking the running sway session (config `exec` lines re-pointed the systemd user env and the locker; `run-tty.sh` now passes the new `--no-startup` and `POISE_SYSTEMD_SESSION=0`, `RUN_TTY_SESSION=1` to run as the session). Status: shipped; hardware confirmation pending.
- **Shakedown visuals** (`fix/shakedown-visuals`, `main` `9664a80`): Chrome's see-through border (xdg window geometry was ignored; now cropped), window flicker (frames rendered from VBlank right after a commit had no uploaded texture; reproduced on vkms without the fix, gone with it, `missing_textures` in `poisectl debug dump`), and explicit sync (Poise offered `linux-drm-syncobj-v1` but never waited on acquire points). Status: shipped; hardware confirmation pending.
- **Login session** (`feat/login-session`, `main` `add21d1`): `exit` command (log-out from swaypplet), `poise-session` and its systemd target in the Nix package, system Mesa for the packaged binary, and the `login-session` VM check (greetd, flag file, log-out, crash). The greeter change is a branch in the owner's NixOS config. Status: shipped; first login on hardware pending.
- **swaypplet in Poise** (`feat/swaypplet-session`, `main` `5b4952e`, `1dc1ed2`): `dev/poise-try` starts the owner's panel, launcher, notifications and OSD in a trial Poise beside sway, on a private session bus and runtime directory (`dev/isolated-session.sh`, `dev/trial-desktop.sh`); the systemd session import includes `XDG_SESSION_ID` for the polkit agent, and Log out / Lock work in `poise-try`. Status: shipped; hardware run pending.
- **Sway shortcuts** (`fix/sway-keybindings`, `main` `8364e63`): bindings match as in sway on every layout (physical key, first-level keysym, translated keysym minus its consumed modifiers) instead of through a US table, so `Mod4+Shift+2` works on a Swedish keyboard; `bindcode`, `--to-code`, `Mod5`, keysym aliases, last-binding-wins, held bindings repeat, `--release` as in sway, and virtual keyboards (`wtype`) trigger bindings. Ctrl+Alt no longer stays held after a VT switch. New outputs take their first workspace name from the config, empty workspaces go away when left, `workspace next|prev|back_and_forth` work, and impossible workspace commands return `success: false` with sway's message. Status: shipped; hardware confirmation pending.
- **SceneFX glass material** (`fix/glass-shine-solid-bg`, `main` `38f6f31`): the `liquid_glass` shader is now a port of the owner's SceneFX patch, so every `liquid_glass_*` value means the same in sway and Poise (`shine` is an exponent, `photochromic` a tone curve, two frost levels, droplet profile). The fill key is taken out of the client's buffer, defaults are SceneFX's, and glass is drawn only where the client sent shapes. `output * bg <colour> solid_color` fills with the colour. Known difference: Poise blends in linear light, sway in sRGB, so half-transparent client fills differ slightly. Status: shipped; side-by-side comparison on hardware pending.
- **Sway tree commands & arbitrary `for_window`** (`feat/tree-ops`, `main` `3355ec2`, `feat/v0.6-m1-dogfood-consolidation`): every command of sway(5) that looks at or changes the container tree works as in sway, on windows and on whole containers, from bindings, from `SWAYSOCK`, and from `for_window [criteria] <command>` (arbitrary Sway commands with single-execution-per-window semantics; [SWAY_PARITY.md](SWAY_PARITY.md)). `dev/run-sway-parity.sh` runs the same commands in Poise and in a real headless sway and compares the trees. Status: shipped.
- **Fullscreen by the client** (`feat/client-fullscreen`, `main` `e860aca`): a browser video, F11, mpv and X11 games get fullscreen when they ask for it, also before their first frame and on an output that they name, and every client is told its fullscreen state whatever changed it. Tests use real Wayland and X11 clients. Status: shipped; hardware confirmation pending.
- **Window blur and shadows** (`feat/window-blur-shadows`, `main` `02a6fac`, `feat/v0.6-m1-dogfood-consolidation`): SwayFX's `blur*` and `shadow*` directives work from the sway config (and as `[appearance.blur]` / `[appearance.shadow]` in TOML), with SwayFX's defaults, blur kernel and colour effects, plus per-window `blur enable|disable|toggle` and `shadows enable|disable|toggle` overrides via `for_window` and runtime Sway IPC. Tiled windows share one blur of what lies below all windows, kept until that changes; only a floating translucent window blurs again, and only its own area. A window whose buffer or opaque region covers it gets no blur, a fullscreen one gets neither (even with per-window overrides) and still goes to direct scanout. Status: shipped; hardware confirmation pending.
- **Workspace switcher transform** (`fix/workspace-transform-switcher`, `main` `4bbacfb`): SwayFX's `workspace_transform <name|current> <scale> <alpha> [<dx> <dy>]` works over `SWAYSOCK` so `swaypplet`'s `Meta+Tab` workspace switcher draws workspaces in an animated row (with staged off-screen entry, peeking hidden workspaces, fullscreen workspaces dropping below Top/Overlay layers while transformed, multi-output clipping, and scaled borders/shadows/tab bars/subsurfaces/popups). Verified offscreen with live `swaypplet`. Status: shipped.
- **1:1 logical surface clipping & content configure size** (`fix/surface-clip-1to1-and-configure-size`, `main` `7e3236c`): surfaces render and clip at 1:1 logical pixels rather than stretching undersized buffers, and xdg toplevels receive exact content-rect configure sizes. Status: shipped.
- **Input protocols & IME candidate popups** (`feat/dogfood-input`, `main` `5362b83`, `700dc72`, `feat/v0.6-m1-dogfood-consolidation`): `text-input-v3` + `input-method-v2` (IME) with composited `zwp_input_popup_surface_v2` candidate popups positioned relative to the text cursor rectangle (flipping above the cursor and clamping to output bounds), `virtual-keyboard-v1`, `wlr-virtual-pointer-v1`, `relative-pointer-v1` + `pointer-constraints-v1` (lock/confine follow pointer *and* keyboard focus; a locked pointer leaves the DRM cursor plane untouched), `keyboard-shortcuts-inhibit-v1` (honors `seat * shortcuts_inhibitor`, `bindsym --inhibited`, never-inhibited `input.shortcuts_inhibit_escape` = `Mod4+Escape` toggle), `pointer-gestures-v1` with Sway `bindgesture` claiming gestures first, and live XKB/repeat/libinput re-apply on reload. Input-injection globals (virtual pointer/keyboard, input method) are hidden from `wp_security_context_v1` (Flatpak) clients. Status: shipped.
- **Screen capture & screen sharing** (`feat/dogfood-screencopy`, `main` `795fe0c`): `zwlr_screencopy_manager_v1` v3 + `ext-image-capture-source-v1` / `ext-image-copy-capture-v1` (shm + DMA-BUF, damage, cursor, output + toplevel sources, lock-screen blackout) and `xdg-desktop-portal-wlr` session setup (`poise-portals.conf`, `XDG_CURRENT_DESKTOP=poise:sway:wlroots`). See `dev/SCREEN_CAPTURE.md`. Status: shipped.
- **Fullscreen over the bar, tree commands at every level** (`fix/fullscreen-bar-and-groups`): `bottom` and `top` layer surfaces are hidden on an output that something fullscreen covers (they drew above it), except a launcher with exclusive keyboard focus and while `workspace_transform` is active. `fullscreen`, `sticky`, `mark`, `swap` and `move <direction>` work on a whole workspace, `layout` on a floating split, and window settings on every window of a container, where sway ignores or refuses them ([SWAY_PARITY.md](SWAY_PARITY.md)). A fullscreen group keeps the focus across a workspace switch. Status: shipped; hardware confirmation pending.
- **Sandbox global filter** (`fix/sandbox-capture-globals`, `main` `2f17bd4`): the capture globals and `zwlr_layer_shell_v1` are hidden from `wp_security_context_v1` (Flatpak) clients, which capture through xdg-desktop-portal instead. A Tier 3 test compares every global a sandboxed client sees with an explicit allowlist, so a new privileged global fails by default. Status: shipped.
- **Desktop ecosystem compat** (`feat/dogfood-desktop-compat`, `main` `dd11e77`, `95ba8c3`): `zwlr_foreign_toplevel_management_v1` (waybar `wlr/taskbar`, window switchers), `wp_presentation`, `wp_tearing_control_v1`, `wp_content_type_v1`, `zwlr_data_control_v1` + `ext_data_control_v1` (cliphist, `wl-paste --watch`), `xdg_wm_dialog_v1` and `wp_security_context_v1` (Flatpak; privileged globals hidden from sandboxed clients). Sway IPC parity for waybar `sway/workspaces`/`sway/window`/`sway/mode`/`sway/language` and i3ipc clients: full `container`/`current` nodes in all window and workspace events, `window title` and `shutdown` events, real XKB layout names, subscribed sockets that keep sending requests. Bare-metal sessions export `WAYLAND_DISPLAY`/`SWAYSOCK`/... to systemd and D-Bus activation and start `poise-session.target` (binds `graphical-session.target`, shipped in the package), so waybar, mako and kanshi user services start. Status: shipped; real `wayland-info`/`wl-clipboard`/`swaymsg` run in the `desktop-compat-smoke` flake check.
- **Virtual KMS harness** (`feat/vkms-harness`, `main` `4df82b3`): `dev/run-vkms.sh` runs the real `poise --drm` on a vkms card on its own udev seat (`nixosModules.vkms` or `dev/vkms-setup.sh`), using the new `--seat`, `--drm-device` and `--no-libinput`. It checks CRTC assignment, idle redraw after `seat - cursor move`, flip health and screenshots, so agents catch DRM regressions before a hand-off. Status: shipped; passes on vkms. With foot or alacritty on PATH it also runs busy clients and fails if a window is drawn before its texture is uploaded.
- **Outputs & monitors** (`feat/dogfood-outputs`, `main` `b6c22a8`): `wlr-output-management-v1` v4 (kanshi, wlr-randr, way-displays: mode/custom mode, position, fractional scale, transform via KMS plane rotation, enable/disable, adaptive sync via `VRR_ENABLED`; headless/nested accept a subset), `zxdg-output-manager-v1`, `wlr-gamma-control-v1` (gammastep/wlsunset, CRTC gamma LUT), EDID make/model/serial identifiers, Sway `output` config directives and runtime commands (applied at startup and on `reload`), lid-switch `output eDP-1 disable` end to end, Sway-style workspace homing on unplug/replug, and `get_outputs` parity (physical modes, transform, `adaptive_sync_status`, disabled outputs). Status: shipped; the vkms harness passes with it, on-hardware kanshi/gammastep shakedown pending.
- **Clean child environment** (`fix/child-env-sanitize`, `main` `a79f422`): apps launched by Poise no longer inherit its `LD_LIBRARY_PATH` / `__EGL_VENDOR_LIBRARY_FILENAMES` (crashed Xwayland, risked mismatched Mesa in browsers and games), nor the GBM/DRI paths set by `dev/run-tty.sh`. The wrapper, dev shell and launch scripts record the earlier values, `child_env::sanitize_child_env` restores them. Possible follow-up: replace the wrapper with RUNPATH. Status: shipped.
- **Tabbed & stacked views** (`feat/tabbed-mode-poc`, `main` `7c56b53`, `feat/v0.6-m1-dogfood-consolidation`): `Tabbed` and `Stacked` containers reserve configurable title-bar space (`appearance.tab_bar_height`, default `26px`) with SwayFX `hide_lone_tab` support in `poise-wm`, project interactive `TabSlot` + `TextLabel` nodes in `poise-scene` (with Oklch focused indicator, hover state, optional AI status dot, optional frosted `LiquidGlassRect` strip when `layer_effects "tab-strip"` is configured, and zero idle damage churn), render crisp proportional ASCII/Nordic titles via an embedded pure-Rust GLES3 glyph atlas in `poise-render`, support paint-order hit-testing (`hit_test_scene`, occluded cleanly by floating/layer/fullscreen surfaces) with left-click activation, middle-click leaf close, wheel cycling, `focus next|prev`, wrap-around directional navigation, and Sway IPC `deco_rect`. Covered by unit tests, `tabbed_mode_tab_bar.png` golden frame, and Tier 3 Wayland E2E test. Status: shipped.
- **XWayland** (`feat/dogfood-xwayland`, `main` `6c3d344`): X11 apps run through lazily started `xwayland-satellite` (`DISPLAY` reserved at startup, satellite spawned on the first X11 connection, re-armed after exit; `xwayland enable|disable|force`). X11 windows join the i3 tree with `shell: "xwayland"`, Sway `window_properties.class` and `[class=...]` / `for_window [class=...]` criteria; transient/dialog/fixed-size windows float by the pure `poise_wm::placement` policy; `xdg_popup`s (X11 menus/tooltips and Wayland menus) are placed and rendered; clipboard/primary bridging and HiDPI via satellite. Decision record in `docs/ARCHITECTURE.md` (XWayland). Tier 3 test drives a real x11rb client through satellite + Xwayland. Status: shipped.
- **Scale of the own output** (`fix/per-output-scale`): windows, subsurfaces, popups, layer, lock and cursor surfaces are told the scale of the output they are on. Before, every commit told them that of the focused output, so text on the laptop went blurry while the focus was on the external monitor. Hidden workspaces and the scratchpad keep the scale of their output, and the overview does not change it. Status: hardware confirmation pending.

---

## Active Branches & Coordination

| Milestone | Branch | Status |
| --- | --- | --- |
| `v0.2` Unified Daily Driver | `main` (`37db949`) | Shipped |
| `v0.3` M1 AI-Native Control Plane | `main` (`9f5e4fa`) | Shipped |
| `v0.3` M2 Reactive Events, Agent Workspaces & Peek | `main` (`3634ce7`) | Shipped |
| `v0.3` M3 Visual Agent Halos, Liquid Glass Badges & Ghost Previews | `main` (`d00b956`) | Shipped |
| `v0.3` M4 Multi-Agent Spatial Sandboxes, Tokens, Audit & Spatial Solver | `main` (`8f98541`) | Shipped |
| `v0.4` M1 Capability-Scoped Direct Virtual Input Injection | `main` (`64ec863`) | Shipped |
| `v0.4` M2 AI Workflow Runner, Desktop Profiles & Liquid Glass Agent HUD | `main` (`18ee3f8`) | Shipped |
| `v0.4` M3 Semantic Auto-Routing Rules, Visual-Diff Triggers & Config Export/Import | `main` (`1d3ceee`) | Shipped |
| `v0.4` M4 Deterministic Time-Travel Session Timeline, Scrubbing Mode & Live Telemetry | `main` (`d4be89b`) | Shipped |
| `v0.5` M1 Natural-Language Spatial Intent Compiler & Liquid Glass Command Palette | `main` (`a1fe55b`) | Shipped |
| `v0.5` M2 Spatial Visual Callouts, Spotlight Focus Dimming & Guided Walkthroughs | `main` (`b19a06d`) | Shipped |
| `v0.5` M3 Human-in-the-Loop Approval Queue & Human-Priority Focus Guard | `main` (`066216d`) | Shipped |
| `v0.5` M4 Multi-Agent Handoff Protocol, Role Presets, MCP Auto-Auth & AI-Native Guide | `main` (`1815c69`) | Shipped |
| `v0.6` M1 Daily-Driver Dogfood Consolidation | `main` (`21664ea`) | Shipped |
| `v0.6` M2 Vulkan / HDR Linear Compositor Backend | `main` (`0814c6a`) | Shipped; Vulkan not used on the real screen |
| `v0.7` M1a Zero-Poll Event Loop, Cursor Fast-Path, Explicit Sync & Surface Lifecycle | `main` (`6cacc97`) | Shipped |
| `v0.7` M1b Sway Drop-In Parity & WM Hot-Path Optimization | `main` (`4e7a904`) | Shipped |
| `v0.7` M1c AI Quarantine, Default-On Feature Flag & Crate Hygiene | `feat/v0.7-m1c-ai-quarantine-hygiene` | Shipped |
| SwayFX-parity scaling, show/hide & resize crossfade animations | `main` (`a47246e`) | Shipped |
| First on-hardware shakedown fixes | `main` (`f595725`) | Shipped; hardware confirmation pending |
| Virtual KMS DRM harness (`dev/run-vkms.sh`) | `main` (`4df82b3`) | Shipped; passes on vkms |
| Input injection hidden from sandboxed clients | `main` (`700dc72`) | Shipped |
| Outputs & monitors | `main` (`b6c22a8`) | Shipped; hardware run pending |
| Clean child environment | `main` (`a79f422`) | Shipped |
| XWayland via xwayland-satellite, xdg popups | `main` (`6c3d344`) | Shipped |
| Chrome start fix (`xdg_toplevel_icon_v1` not advertised) | `main` (`46f8142`) | Shipped |
| Capture globals hidden from sandboxed clients | `main` (`2f17bd4`) | Shipped |
| Chrome border, window flicker, hidden popup | `main` (`9664a80`) | Shipped; hidden popup to be confirmed on hardware |
| Login session (`poise-session`, `exit`) | `main` (`add21d1`) | Shipped; first hardware login pending |
| swaypplet trial session (`dev/poise-try`) | `main` (`5b4952e`, `1dc1ed2`) | Shipped; hardware run pending |
| Sway shortcuts and workspace commands | `main` (`8364e63`) | Shipped; hardware confirmation pending |
| SceneFX liquid glass & `solid_color` backgrounds | `main` (`38f6f31`) | Shipped; hardware comparison pending |
| PoC tab system for tabbed and stacked modes | `main` (`7c56b53`) | Shipped |
| Sway tree commands | `main` (`3355ec2`) | Shipped; hardware confirmation pending |
| Fullscreen by the client | `main` (`e860aca`) | Shipped; hardware confirmation pending |
| Full nodes in all Sway IPC events (swaypplet reconnects) | `main` (`95ba8c3`) | Shipped |
| SwayFX window blur and shadows | `main` (`02a6fac`) | Shipped; hardware confirmation pending |
| Workspace switcher transform (`workspace_transform`) | `main` (`4bbacfb`) | Shipped |
| 1:1 logical surface clipping & content configure size | `main` (`7e3236c`) | Shipped |
| Live switch: `poise-host` phase 1, nested and offscreen ([LIVE_SWITCH.md](LIVE_SWITCH.md)) | `feat/poise-host` | In progress; direction accepted |
