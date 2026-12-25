#![forbid(unsafe_code)]

pub mod audio;
pub mod camera;
pub mod config;
pub mod cooling;
pub mod doctor;
pub mod error;
pub mod ipc;
pub mod lcd;
pub mod rgb;
pub mod telemetry;

/// Wire protocol version negotiated between `lud`, `luctl`, and `lu-ui`.
pub const PROTOCOL_VERSION: u32 = 1;

/// Maximum permitted length-prefixed `MessagePack` IPC payload (`4 MiB`).
pub const MAX_IPC_FRAME_BYTES: usize = 4 * 1024 * 1024;
