use serde::{Deserialize, Serialize};

/// Commands sent from `lv-app` to `lv-video` over stdin (one JSON object per line).
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(tag = "cmd", rename_all = "snake_case")]
pub enum VideoCommand {
    Play,
    Pause,
    Seek { position_ms: u64 },
    Volume { level: f32 },
    Quit,
}

/// Events sent from `lv-video` to `lv-app` over stdout (one JSON object per line).
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(tag = "event", rename_all = "snake_case")]
pub enum VideoEvent {
    Ready {
        width: u32,
        height: u32,
        duration_ms: u64,
        shm_name: String,
    },
    Frame {
        width: u32,
        height: u32,
        position_ms: u64,
        seq: u64,
    },
    State {
        playing: bool,
        position_ms: u64,
    },
    /// Acknowledgement that a seek to `position_ms` was applied. Frames and
    /// state updates emitted before this event belong to the old position.
    Seeked {
        position_ms: u64,
    },
    Ended,
    Error {
        message: String,
    },
}

/// Header at the start of the shared memory region holding decoded BGRA frames.
pub const SHM_HEADER_SIZE: usize = 32;
pub const MAX_FRAME_WIDTH: u32 = 3840;
pub const MAX_FRAME_HEIGHT: u32 = 2160;
pub const MAX_FRAME_BYTES: usize = (MAX_FRAME_WIDTH as usize) * (MAX_FRAME_HEIGHT as usize) * 4;
pub const SHM_TOTAL_BYTES: usize = SHM_HEADER_SIZE + MAX_FRAME_BYTES;
