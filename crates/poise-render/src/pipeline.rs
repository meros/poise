//! What a choice of renderer came to.

use crate::backend::{ActiveRendererKind, RendererPreference};

/// Summary of the active renderer backend and its capabilities.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RendererSelectionReport {
    pub requested: RendererPreference,
    pub active: ActiveRendererKind,
    pub device_name: String,
    /// It draws on the processor.
    pub software: bool,
    pub fallback_reason: Option<String>,
    pub supports_hdr10: bool,
}
