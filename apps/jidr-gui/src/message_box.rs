//! The one Win32 call of the app: a modal error box (#185).
//!
//! `unsafe` is allowed in this module only: `MessageBoxW` is a foreign
//! function, and the box must work when Slint, which draws everything else,
//! is what failed.
#![allow(unsafe_code)]

use std::ptr::null_mut;

use windows_sys::Win32::UI::WindowsAndMessaging::{
    MB_ICONERROR, MB_RIGHT, MB_RTLREADING, MB_SETFOREGROUND, MessageBoxW,
};

/// Shows the box and waits until the user closes it.
pub fn show(title: &str, text: &str, rtl: bool) {
    let (title, text) = (wide(title), wide(text));
    // One OK button is the default (`MB_OK` is 0).
    let mut style = MB_ICONERROR | MB_SETFOREGROUND;
    if rtl {
        style |= MB_RTLREADING | MB_RIGHT;
    }
    // On its own thread: the box runs a message loop, which on this thread would also deliver
    // messages to the windows of the event loop that just failed.
    let shown = std::thread::Builder::new().spawn(move || {
        // SAFETY: both strings are NUL-terminated UTF-16 buffers that this closure owns until the
        // call returns, and a null owner window is allowed.
        unsafe { MessageBoxW(null_mut(), text.as_ptr(), title.as_ptr(), style) };
    });
    if let Ok(thread) = shown {
        let _ = thread.join();
    }
}

/// `s` as NUL-terminated UTF-16.
fn wide(s: &str) -> Vec<u16> {
    s.encode_utf16().chain([0]).collect()
}
