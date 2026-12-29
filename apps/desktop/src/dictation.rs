//! The composer's microphone: starts the system's own dictation into the
//! focused field, as the macOS app does (`startDictation:` in
//! DeclarativeUI.swift). macOS: Dictation (its microphone prompt, language
//! and shortcut are the system's). Windows: Voice typing (Win+H). Elsewhere
//! there is no system dictation to start, so the microphone isn't shown.

/// Whether this OS has a dictation to start.
pub const SUPPORTED: bool = cfg!(any(target_os = "macos", windows));

/// Starts dictation into the focused text field.
pub fn start() {
    #[cfg(target_os = "macos")]
    {
        use objc2::runtime::AnyObject;
        use objc2::{class, msg_send, sel};
        // [NSApp sendAction:@selector(startDictation:) to:nil from:nil]: the
        // first responder (the window's text input) takes it.
        // SAFETY: Objective-C messages to AppKit objects on the main thread; every returned pointer is NULL-checked before use.
        unsafe {
            let app: *mut AnyObject = msg_send![class!(NSApplication), sharedApplication];
            if !app.is_null() {
                let none: *mut AnyObject = std::ptr::null_mut();
                let _: bool = msg_send![app, sendAction: sel!(startDictation:), to: none, from: none];
            }
        }
    }
    #[cfg(windows)]
    {
        use windows_sys::Win32::UI::Input::KeyboardAndMouse::{SendInput, INPUT, INPUT_0, INPUT_KEYBOARD, KEYBDINPUT, KEYEVENTF_KEYUP, VK_LWIN};
        let key = |vk: u16, up: bool| INPUT {
            r#type: INPUT_KEYBOARD,
            Anonymous: INPUT_0 { ki: KEYBDINPUT { wVk: vk, wScan: 0, dwFlags: if up { KEYEVENTF_KEYUP } else { 0 }, time: 0, dwExtraInfo: 0 } },
        };
        // Win+H opens Voice typing over the focused field.
        let inputs = [key(VK_LWIN, false), key(b'H' as u16, false), key(b'H' as u16, true), key(VK_LWIN, true)];
        // SAFETY: `inputs` is a live array of `inputs.len()` INPUT structs.
        unsafe {
            SendInput(inputs.len() as u32, inputs.as_ptr(), std::mem::size_of::<INPUT>() as i32);
        }
    }
}
