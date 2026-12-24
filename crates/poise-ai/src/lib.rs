//! The agents' side of Poise: reading the desktop, running commands, window pictures and injected
//! input over `POISE_AI_SOCK`, and the MCP server for them. Sessions, tokens, capabilities, the
//! owner's approval, the focus guard and the audit log guard every call.
//!
//! No Smithay, Wayland, DRM or GPU dependencies.

pub mod approval;
pub mod audit;
pub mod base64;
pub mod capabilities;
pub mod events;
pub mod focus_guard;
pub mod mcp;
pub mod protocol;
pub mod removed;
pub mod session;
pub mod snapshot;
pub mod virtual_input;
pub mod vision;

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
pub use events::{
    AI_EVENT_NOTIFICATION_METHOD, AiEvent, EventFilter, EventTopic, JsonRpcNotification,
    SubscribeParams, SubscribeResult, WaitForEventParams, WaitForWindowParams, WaitResult,
    translate_wm_event,
};
pub use focus_guard::{
    DEFAULT_FOCUS_GUARD_COOLDOWN_MS, FocusGuard, FocusGuardStatus, FocusGuardVerdict,
};
pub use mcp::{
    MCP_PROTOCOL_VERSION, McpBridge, McpServer, RESOURCE_DESKTOP_APPROVALS, RESOURCE_DESKTOP_AUDIT,
    RESOURCE_DESKTOP_HISTORY, RESOURCE_DESKTOP_SNAPSHOT, SocketMcpBridge, mcp_resource_definitions,
    mcp_tool_definitions, run_mcp_stdio,
};
pub use poise_wm::{AgentAnnotation, WindowId};
pub use protocol::{
    AI_PROTOCOL_VERSION, AiBackendError, AiClient, AiClientError, AiControlBackend, AnnotateResult,
    CommandFailure, DescribeCapabilitiesResult, ERR_CAPTURE_UNAVAILABLE, ERR_INTERNAL,
    ERR_INVALID_PARAMS, ERR_INVALID_REQUEST, ERR_METHOD_NOT_FOUND, ERR_NOT_FOUND, ERR_PARSE,
    ERR_PERMISSION_DENIED, ERR_SESSION_LOCKED, HelloResult, HistoryStepResult, JSONRPC_VERSION,
    JsonRpcError, JsonRpcRequest, JsonRpcResponse, SessionRpcOutcome, TransactionResult,
    VisualChangeWaitResult, WindowCaptureDiffResult, WindowCaptureResult, dispatch_rpc,
    dispatch_rpc_line, dispatch_session_rpc, dispatch_session_rpc_line,
    dispatch_session_rpc_with_identity, dispatch_session_rpc_with_identity_line,
};
pub use removed::removed_message;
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
