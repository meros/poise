//! Pure-Rust AI-native control plane, semantic desktop snapshot, capability model,
//! declarative workspace recipes, and built-in MCP (Model Context Protocol) server.
//!
//! Strict dependency quarantine: ZERO Smithay, Wayland, DRM, or GPU dependencies.

pub mod base64;
pub mod capabilities;
pub mod events;
pub mod mcp;
pub mod protocol;
pub mod recipe;
pub mod snapshot;

pub use capabilities::{AgentCapabilities, Capability};
pub use events::{
    AI_EVENT_NOTIFICATION_METHOD, AiEvent, EventFilter, EventTopic, JsonRpcNotification,
    SubscribeParams, SubscribeResult, WaitForEventParams, WaitForWindowParams, WaitResult,
    translate_wm_event,
};
pub use mcp::{
    MCP_PROTOCOL_VERSION, McpBridge, McpServer, RESOURCE_DESKTOP_HISTORY,
    RESOURCE_DESKTOP_SNAPSHOT, SocketMcpBridge, mcp_resource_definitions, mcp_tool_definitions,
    run_mcp_stdio,
};
pub use protocol::{
    AgentWorkspaceResult, AiBackendError, AiClient, AiClientError, AiControlBackend,
    AnnotateResult, DestroyWorkspaceResult, ERR_CAPTURE_UNAVAILABLE, ERR_INTERNAL,
    ERR_INVALID_PARAMS, ERR_INVALID_REQUEST, ERR_METHOD_NOT_FOUND, ERR_NOT_FOUND, ERR_PARSE,
    ERR_PERMISSION_DENIED, HelloResult, HistoryStepResult, JSONRPC_VERSION, JsonRpcError,
    JsonRpcRequest, JsonRpcResponse, LayoutPreviewResult, ModeToggleResult, PeekWorkspaceResult,
    PreviewCancelResult, PreviewCommitResult, RecipeApplyResult, SessionRpcOutcome,
    TransactionResult, WindowCaptureResult, dispatch_rpc, dispatch_rpc_line, dispatch_session_rpc,
    dispatch_session_rpc_line,
};
pub use recipe::{
    ArrangeWorkspaceSpec, RecipeError, RecipeParams, RecipePlan, WorkspaceRecipe,
    compile_arrange_workspace, compile_recipe,
};
pub use snapshot::{
    HistorySummary, RuntimeDesktopInfo, SemanticDesktopSnapshot, SemanticLayerSurface,
    SemanticOutput, SemanticWindow, SemanticWorkspace, build_history_summary,
    build_semantic_snapshot,
};
