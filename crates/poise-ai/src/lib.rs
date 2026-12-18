//! Pure-Rust AI-native control plane, semantic desktop snapshot, capability model,
//! declarative workspace recipes, and built-in MCP (Model Context Protocol) server.
//!
//! Strict dependency quarantine: ZERO Smithay, Wayland, DRM, or GPU dependencies.

pub mod approval;
pub mod audit;
pub mod base64;
pub mod capabilities;
pub mod config_bundle;
pub mod events;
pub mod handoff;
pub mod intent;
pub mod mcp;
pub mod overlay;
pub mod protocol;
pub mod recipe;
pub mod session;
pub mod snapshot;
pub mod telemetry;
pub mod timeline;
pub mod virtual_input;
pub mod vision;
pub mod workflow;

pub use approval::{
    ApprovalListResult, ApprovalQueue, ApprovalQueuedResult, ApprovalRequest,
    ApprovalResolveResult, ApprovalStatus, ApproveRequestParams, DEFAULT_APPROVAL_CAPACITY,
    ListApprovalsParams, RejectRequestParams, SetFocusGuardParams,
};
pub use audit::{
    AuditEntry, AuditJournal, AuditLogResult, AuditOutcome, AuditQueryParams,
    DEFAULT_AUDIT_CAPACITY,
};
pub use capabilities::{AgentCapabilities, Capability};
pub use config_bundle::{AiStateBundle, ConfigFormat};
pub use events::{
    AI_EVENT_NOTIFICATION_METHOD, AiEvent, EventFilter, EventTopic, JsonRpcNotification,
    SubscribeParams, SubscribeResult, WaitForEventParams, WaitForWindowParams, WaitResult,
    translate_wm_event,
};
pub use handoff::{
    AgentHandoffStore, ClaimHandoffParams, CompleteHandoffParams, CreateHandoffParams,
    DEFAULT_HANDOFF_CAPACITY, HandoffError, HandoffItem, HandoffListResult, HandoffPacket,
    HandoffState, ListHandoffsParams,
};
pub use intent::{
    CommandPaletteResult, CompileIntentParams, CompileIntentResult, CompiledIntent,
    ConstraintLayoutSpec, IntentAction, IntentCompileError, compile_intent,
    compile_intent_with_profiles,
};
pub use mcp::{
    MCP_PROTOCOL_VERSION, McpBridge, McpServer, RESOURCE_DESKTOP_APPROVALS, RESOURCE_DESKTOP_AUDIT,
    RESOURCE_DESKTOP_HANDOFFS, RESOURCE_DESKTOP_HISTORY, RESOURCE_DESKTOP_OVERLAYS,
    RESOURCE_DESKTOP_PROFILES, RESOURCE_DESKTOP_RULES, RESOURCE_DESKTOP_SNAPSHOT,
    RESOURCE_DESKTOP_TELEMETRY, RESOURCE_DESKTOP_TIMELINE, SocketMcpBridge,
    mcp_resource_definitions, mcp_tool_definitions, run_mcp_stdio,
};
pub use overlay::{
    CalloutAccent, CalloutKind, ClearCalloutsParams, ClearCalloutsResult,
    DEFAULT_SPOTLIGHT_DIM_OPACITY, MAX_SPOTLIGHT_DIM_OPACITY, OverlaySnapshot, OverlayState,
    ProjectedCallout, ProjectedFocusRegion, SetCalloutsParams, SetCalloutsResult,
    SetSpotlightParams, SetSpotlightResult, SpatialCallout, SpotlightConfig,
    StartWalkthroughParams, StepWalkthroughParams, WalkthroughDirection, WalkthroughGuide,
    WalkthroughResult, WalkthroughStep, WalkthroughSummary, build_overlay_snapshot,
    clamp_local_rect, project_local_rect,
};
pub use poise_wm::{
    AgentAnnotation, DEFAULT_FOCUS_GUARD_COOLDOWN_MS, DesktopProfile, EvaluatedRuleAction,
    FocusGuard, FocusGuardStatus, FocusGuardVerdict, FocusPolicy, PaneConstraint, PaneRole,
    PinnedEdge, ProfileError, ProfilePlan, ProfileStore, RuleAction, RuleError, RuleMatcher,
    SemanticRule, SemanticRuleEngine, SolvedLayout, SolvedNode, SolvedPane, WindowId,
    WindowProfileSlot, glob_match, solve_spatial_constraints,
};
pub use protocol::{
    AI_PROTOCOL_VERSION, AgentHudCardSummary, AgentHudResult, AgentWorkspaceResult, AiBackendError,
    AiClient, AiClientError, AiControlBackend, AnnotateResult, ConfigExportResult,
    ConfigImportResult, DescribeCapabilitiesResult, DestroyWorkspaceResult,
    ERR_CAPTURE_UNAVAILABLE, ERR_INTERNAL, ERR_INVALID_PARAMS, ERR_INVALID_REQUEST,
    ERR_METHOD_NOT_FOUND, ERR_NOT_FOUND, ERR_PARSE, ERR_PERMISSION_DENIED, HelloResult,
    HistoryStepResult, JSONRPC_VERSION, JsonRpcError, JsonRpcRequest, JsonRpcResponse,
    LayoutPreviewResult, ModeToggleResult, PeekWorkspaceResult, PreviewCancelResult,
    PreviewCommitResult, ProfileApplyResult, ProfileDeleteResult, ProfileListResult,
    ProfileSaveResult, RecipeApplyResult, RuleAddResult, RuleListResult, RuleRemoveResult,
    SessionRpcOutcome, SolveLayoutParams, SolveLayoutResult, TransactionResult,
    VisualChangeWaitResult, WindowCaptureDiffResult, WindowCaptureResult, dispatch_rpc,
    dispatch_rpc_line, dispatch_session_rpc, dispatch_session_rpc_line,
    dispatch_session_rpc_with_identity, dispatch_session_rpc_with_identity_line,
};
pub use recipe::{
    ArrangeWorkspaceSpec, RecipeError, RecipeParams, RecipePlan, WorkspaceRecipe,
    compile_arrange_workspace, compile_recipe,
};
pub use session::{
    AgentRolePreset, AgentSessionRegistry, AgentTokenSummary, AuthenticateResult,
    LOCAL_ADMIN_AGENT_ID, ListSessionsResult, MintedTokenResult, RevokeTokenResult,
    RolePresetSummary, ScopedAgentToken, SessionIdentity,
};
pub use snapshot::{
    HistorySummary, RuntimeDesktopInfo, SemanticDesktopSnapshot, SemanticLayerSurface,
    SemanticOutput, SemanticWindow, SemanticWorkspace, build_history_summary,
    build_semantic_snapshot,
};
pub use telemetry::{
    AiControlPlaneTelemetry, CompositorRenderTelemetry, DEFAULT_FRAME_WINDOW,
    DesktopTelemetrySnapshot, MAX_TRACKED_METHODS, TelemetryCollector,
};
pub use timeline::{
    DEFAULT_TIMELINE_CAPACITY, TimelineDiffParams, TimelineDiffResult, TimelineEntry,
    TimelineError, TimelineKeyframe, TimelineListParams, TimelineListResult, TimelineMarkParams,
    TimelineMarkResult, TimelineRecorder, TimelineRestoreParams, TimelineRestoreResult,
    TimelineScrubParams, TimelineScrubResult, timeline_diff,
};
pub use virtual_input::{
    BTN_LEFT, BTN_MIDDLE, BTN_RIGHT, ClickWindowParams, KeyAction, KeyStroke, PointerAction,
    ScrollWindowParams, SendKeyParams, TypeTextParams, VirtualInputCommand, VirtualInputResult,
    VirtualModifiers, VirtualPointerButton, XKB_MOD_ALT, XKB_MOD_CTRL, XKB_MOD_SHIFT,
    XKB_MOD_SUPER, char_to_keystroke, encode_text_to_keystrokes, parse_key_name,
};
pub use vision::{
    DEFAULT_DIFF_TILE_SIZE, RgbaBuffer, VisualDiff, compute_dhash64, dhash_hamming_distance,
    diff_rgba_frames, format_dhash64, parse_dhash64,
};
pub use workflow::{
    WorkflowCaptureRef, WorkflowPlan, WorkflowPreflightError, WorkflowRunReport, WorkflowStep,
    WorkflowStepReport, WorkflowStepStatus, execute_workflow, validate_workflow_preflight,
};
