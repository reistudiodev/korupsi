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

// ── Legacy single-buffer API ──────────────────────────────────────────────
// Older callers still link against it; new code uses the id-based API above.

use ropey::Rope;
use std::ffi::CStr;
use std::os::raw::c_char;

pub struct TextBuffer {
    rope: Rope,
}

#[no_mangle]
pub extern "C" fn buffer_new(initial_text: *const c_char) -> *mut TextBuffer {
    let text = if initial_text.is_null() {
        ""
    } else {
        unsafe { CStr::from_ptr(initial_text).to_str().unwrap_or("") }
    };
    let buffer = Box::new(TextBuffer {
        rope: Rope::from_str(text),
    });
    Box::into_raw(buffer)
}

#[no_mangle]
pub extern "C" fn buffer_free(ptr: *mut TextBuffer) {
    if !ptr.is_null() {
        unsafe {
            let _ = Box::from_raw(ptr);
        }
    }
}

#[no_mangle]
pub extern "C" fn buffer_replace_text(ptr: *mut TextBuffer, new_text: *const c_char) -> BufferStats {
    let buffer = unsafe {
        assert!(!ptr.is_null());
        &mut *ptr
    };
    let text = unsafe { CStr::from_ptr(new_text).to_str().unwrap_or("") };
    buffer.rope = Rope::from_str(text);

    BufferStats {
        lines: buffer.rope.len_lines(),
        chars: buffer.rope.len_chars(),
        bytes: buffer.rope.len_bytes(),
    }
}
