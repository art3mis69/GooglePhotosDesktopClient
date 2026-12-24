pub mod ipc;

#[cfg(windows)]
mod win;
#[cfg(windows)]
pub use win::{
    ShmFrameReader, ShmFrameWriter, WasapiOutput, extract_thumbnail, open_in_default_app,
    pick_executable, pick_folder, pick_subtitle_file, process_alive, reveal_in_explorer,
};

#[cfg(not(windows))]
mod stub;
#[cfg(not(windows))]
pub use stub::{
    ShmFrameReader, ShmFrameWriter, WasapiOutput, extract_thumbnail, open_in_default_app,
    pick_executable, pick_folder, pick_subtitle_file, process_alive, reveal_in_explorer,
};

/// Raw BGRA or RGBA bitmap buffer returned from shell thumbnail extraction or image decoding.
#[derive(Debug, Clone)]
pub struct BitmapFrame {
    pub width: u32,
    pub height: u32,
    /// Tightly packed BGRA8 pixels (`width * height * 4` bytes).
    pub bgra: Vec<u8>,
}

