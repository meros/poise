//! Typed newline-delimited JSON-RPC 2.0 control protocol for `POISE_AI_SOCK`.

mod backend;
mod client;
mod dispatch;
mod dto;
#[cfg(test)]
mod tests;

pub use backend::{AiBackendError, AiControlBackend};
pub use client::{AiClient, AiClientError};
pub use dispatch::{
    dispatch_rpc, dispatch_rpc_line, dispatch_session_rpc, dispatch_session_rpc_line,
    dispatch_session_rpc_with_identity, dispatch_session_rpc_with_identity_line,
};
pub use dto::{
    AI_PROTOCOL_VERSION, AgentHudCardSummary, AgentHudResult, AgentWorkspaceResult, AnnotateResult,
    CommandFailure, ConfigExportResult, ConfigImportResult, DescribeCapabilitiesResult,
    DestroyWorkspaceResult, ERR_CAPTURE_UNAVAILABLE, ERR_INTERNAL, ERR_INVALID_PARAMS,
    ERR_INVALID_REQUEST, ERR_METHOD_NOT_FOUND, ERR_NOT_FOUND, ERR_PARSE, ERR_PERMISSION_DENIED,
    ERR_SESSION_LOCKED, HelloResult, HistoryStepResult, JSONRPC_VERSION, JsonRpcError,
    JsonRpcRequest, JsonRpcResponse, LayoutPreviewResult, ModeToggleResult, PeekWorkspaceResult,
    PreviewCancelResult, PreviewCommitResult, ProfileApplyResult, ProfileDeleteResult,
    ProfileListResult, ProfileSaveResult, RecipeApplyResult, RuleAddResult, RuleListResult,
    RuleRemoveResult, SessionRpcOutcome, SolveLayoutParams, SolveLayoutResult, TransactionResult,
    VisualChangeWaitResult, WindowCaptureDiffResult, WindowCaptureResult,
};
