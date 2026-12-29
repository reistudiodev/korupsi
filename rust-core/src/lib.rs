pub mod buffer;
pub mod diff;
pub mod grapheme;
pub mod manager;
pub mod plugin_manifest;
pub mod rope_edit;
pub mod save;
pub mod search;
pub mod syntax;
pub mod terminal;
pub mod undo;
mod diff_ffi;
mod ffi;
mod utf16;

pub use buffer::BufferStats;
