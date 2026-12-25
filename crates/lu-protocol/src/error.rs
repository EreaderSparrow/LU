use serde::{Deserialize, Serialize};
use thiserror::Error;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub enum LuErrorCode {
    ProtocolMismatch,
    UnauthorizedPeer,
    FrameTooLarge,
    InvalidRequest,
    ConfigIo,
    SchemaMismatch,
    HardwareAccess,
    NotFound,
    Internal,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, Error)]
#[error("[{code:?}] {message}")]
pub struct LuError {
    pub code: LuErrorCode,
    pub message: String,
    pub hint: Option<String>,
}

impl LuError {
    pub fn new(code: LuErrorCode, message: impl Into<String>) -> Self {
        Self {
            code,
            message: message.into(),
            hint: None,
        }
    }

    pub fn with_hint(
        code: LuErrorCode,
        message: impl Into<String>,
        hint: impl Into<String>,
    ) -> Self {
        Self {
            code,
            message: message.into(),
            hint: Some(hint.into()),
        }
    }
}
