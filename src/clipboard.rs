//! Minimal OS clipboard reader for pasting into modal text inputs (`oauth_token`, search URLs, etc.).

/// Reads plain Unicode text from the system clipboard if available.
#[cfg(windows)]
pub fn read_text() -> Option<String> {
    use std::ffi::c_void;

    const CF_UNICODETEXT: u32 = 13;
    const MAX_CLIPBOARD_U16: usize = 1_048_576;

    #[link(name = "user32")]
    unsafe extern "system" {
        fn OpenClipboard(hwnd_new_owner: *mut c_void) -> i32;
        fn CloseClipboard() -> i32;
        fn GetClipboardData(format: u32) -> *mut c_void;
    }

    #[link(name = "kernel32")]
    unsafe extern "system" {
        fn GlobalLock(hmem: *mut c_void) -> *const u16;
        fn GlobalUnlock(hmem: *mut c_void) -> i32;
        fn GlobalSize(hmem: *const c_void) -> usize;
    }

    struct ClipboardGuard;
    impl Drop for ClipboardGuard {
        fn drop(&mut self) {
            // SAFETY: Constructed only immediately after `OpenClipboard` returned non-zero.
            unsafe {
                CloseClipboard();
            }
        }
    }

    struct LockGuard(*mut c_void);
    impl Drop for LockGuard {
        fn drop(&mut self) {
            // SAFETY: Constructed only after `GlobalLock` returned non-null for this handle.
            unsafe {
                GlobalUnlock(self.0);
            }
        }
    }

    let mut opened = false;
    for _ in 0..5 {
        // SAFETY: Passing null checks/opens the global clipboard safely; `ClipboardGuard` ensures
        // `CloseClipboard` always runs before returning.
        if unsafe { OpenClipboard(std::ptr::null_mut()) } != 0 {
            opened = true;
            break;
        }
        std::thread::sleep(std::time::Duration::from_millis(10));
    }
    if !opened {
        return None;
    }
    let _clipboard = ClipboardGuard;

    // SAFETY: Clipboard is open on the current thread; returns null or a handle valid until close.
    let handle = unsafe { GetClipboardData(CF_UNICODETEXT) };
    if handle.is_null() {
        return None;
    }

    // SAFETY: `handle` is non-null from `GetClipboardData(CF_UNICODETEXT)`.
    let byte_size = unsafe { GlobalSize(handle) };
    let max_u16s = (byte_size / 2).min(MAX_CLIPBOARD_U16);
    if max_u16s == 0 {
        return Some(String::new());
    }

    // SAFETY: `handle` is non-null; `LockGuard` guarantees matching `GlobalUnlock`.
    let ptr = unsafe { GlobalLock(handle) };
    if ptr.is_null() {
        return None;
    }
    let _lock = LockGuard(handle);

    // SAFETY: `ptr` points to `max_u16s` valid `u16` elements while `GlobalLock` is held.
    let raw = unsafe { std::slice::from_raw_parts(ptr, max_u16s) };
    let len = raw.iter().position(|&u| u == 0).unwrap_or(raw.len());
    Some(String::from_utf16_lossy(&raw[..len]))
}

/// Reads plain Unicode text from common Unix/macOS clipboard utilities when available.
#[cfg(not(windows))]
pub fn read_text() -> Option<String> {
    let candidates: &[(&str, &[&str])] = &[
        ("pbpaste", &[]),
        ("wl-paste", &["--no-newline"]),
        ("xclip", &["-o", "-selection", "clipboard"]),
        ("xsel", &["--clipboard", "--output"]),
    ];
    for (cmd, args) in candidates {
        if let Ok(out) = std::process::Command::new(cmd).args(*args).output()
            && out.status.success()
        {
            return Some(String::from_utf8_lossy(&out.stdout).into_owned());
        }
    }
    None
}

#[cfg(test)]
mod tests {
    #[test]
    fn read_text_executes_without_panicking() {
        let _ = super::read_text();
    }
}
