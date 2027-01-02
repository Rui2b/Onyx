//! 跨平台系统剪贴板（页面文本选区复制/剪切与表单粘贴用）。
//! macOS: NSPasteboard；Windows: Win32 Clipboard；Linux/X11: xclip/xsel/wl-clipboard，失败时退化为进程内缓冲。

#[cfg(not(any(target_os = "macos", target_os = "windows")))]
mod fallback {
    static BUF: std::sync::Mutex<String> = std::sync::Mutex::new(String::new());
    pub fn set(s: &str) {
        if let Ok(mut b) = BUF.lock() { *b = s.to_string(); }
    }
    pub fn get() -> Option<String> {
        if let Ok(b) = BUF.lock() { if !b.is_empty() { return Some(b.clone()); } }
        None
    }
}

#[cfg(target_os = "linux")]
pub fn set(s: &str) {
    use std::process::{Command, Stdio};
    use std::io::Write;
    for (cmd, args) in [
        ("wl-copy", vec![]),
        ("xclip", vec!["-selection", "clipboard"]),
        ("xsel", vec!["--clipboard", "--input"]),
    ] {
        if let Ok(mut child) = Command::new(cmd).args(&args).stdin(Stdio::piped()).stdout(Stdio::null()).stderr(Stdio::null()).spawn() {
            if let Some(mut stdin) = child.stdin.take() {
                let _ = stdin.write_all(s.as_bytes());
            }
            if child.wait().map(|st| st.success()).unwrap_or(false) {
                fallback::set(s);
                return;
            }
        }
    }
    fallback::set(s);
}

#[cfg(target_os = "linux")]
pub fn get() -> Option<String> {
    use std::process::{Command, Stdio};
    for (cmd, args) in [
        ("wl-paste", vec!["--no-newline"]),
        ("xclip", vec!["-selection", "clipboard", "-o"]),
        ("xsel", vec!["--clipboard", "--output"]),
    ] {
        if let Ok(out) = Command::new(cmd).args(&args).stderr(Stdio::null()).stdout(Stdio::piped()).output() {
            if out.status.success() {
                let s = String::from_utf8_lossy(&out.stdout).to_string();
                if !s.is_empty() { return Some(s); }
            }
        }
    }
    fallback::get()
}

#[cfg(target_os = "macos")]
mod mac {
    use std::ffi::CString;
    use std::os::raw::{c_char, c_void};
    type Id = *mut c_void;
    type Sel = *mut c_void;
    #[link(name = "AppKit", kind = "framework")]
    extern "C" {}
    #[link(name = "objc")]
    extern "C" {
        fn objc_getClass(name: *const c_char) -> Id;
        fn sel_registerName(name: *const c_char) -> Sel;
        #[link_name = "objc_msgSend"]
        fn msg0(recv: Id, sel: Sel) -> Id;
        #[link_name = "objc_msgSend"]
        fn msg_id(recv: Id, sel: Sel, a: Id) -> Id;
        #[link_name = "objc_msgSend"]
        fn msg_id_id(recv: Id, sel: Sel, a: Id, b: Id) -> Id;
        #[link_name = "objc_msgSend"]
        fn msg_bool_sel(recv: Id, sel: Sel, a: Sel) -> bool;
    }
    fn cls(name: &str) -> Id { let c = CString::new(name).unwrap(); unsafe { objc_getClass(c.as_ptr()) } }
    fn sel(name: &str) -> Sel { let c = CString::new(name).unwrap(); unsafe { sel_registerName(c.as_ptr()) } }
    fn nsstr(s: &str) -> Id {
        let c = CString::new(s.replace('\0', "")).unwrap_or_else(|_| CString::new("").unwrap());
        unsafe { msg_id(cls("NSString"), sel("stringWithUTF8String:"), c.as_ptr() as Id) }
    }
    unsafe fn to_rust(id: Id) -> String {
        if id.is_null() { return String::new(); }
        let text = if msg_bool_sel(id, sel("respondsToSelector:"), sel("string")) { msg0(id, sel("string")) } else { id };
        let utf = msg0(text, sel("UTF8String")) as *const c_char;
        if utf.is_null() { String::new() } else { std::ffi::CStr::from_ptr(utf).to_string_lossy().into_owned() }
    }
    pub fn get() -> Option<String> {
        unsafe {
            let pb = msg0(cls("NSPasteboard"), sel("generalPasteboard"));
            let ty = nsstr("public.utf8-plain-text");
            let s = msg_id(pb, sel("stringForType:"), ty);
            let r = to_rust(s);
            if r.is_empty() { None } else { Some(r) }
        }
    }
    pub fn set(s: &str) {
        unsafe {
            let pb = msg0(cls("NSPasteboard"), sel("generalPasteboard"));
            let _ = msg0(pb, sel("clearContents"));
            let _ = msg_id_id(pb, sel("setString:forType:"), nsstr(s), nsstr("public.utf8-plain-text"));
        }
    }
}
#[cfg(target_os = "macos")]
pub use mac::{get, set};

#[cfg(target_os = "windows")]
mod win {
    use std::ffi::c_void;
    #[link(name = "user32")]
    extern "system" {
        fn OpenClipboard(hwnd: *mut c_void) -> i32;
        fn EmptyClipboard() -> i32;
        fn CloseClipboard() -> i32;
        fn GetClipboardData(fmt: u32) -> *mut c_void;
        fn SetClipboardData(fmt: u32, mem: *mut c_void) -> *mut c_void;
    }
    #[link(name = "kernel32")]
    extern "system" {
        fn GlobalAlloc(flags: u32, bytes: usize) -> *mut c_void;
        fn GlobalLock(h: *mut c_void) -> *mut c_void;
        fn GlobalUnlock(h: *mut c_void) -> i32;
        fn GlobalSize(h: *mut c_void) -> usize;
    }
    const CF_UNICODETEXT: u32 = 13;
    const GMEM_MOVEABLE: u32 = 0x0002;
    pub fn get() -> Option<String> {
        unsafe {
            if OpenClipboard(std::ptr::null_mut()) == 0 { return None; }
            let h = GetClipboardData(CF_UNICODETEXT);
            let mut out = None;
            if !h.is_null() {
                let p = GlobalLock(h) as *const u16;
                if !p.is_null() {
                    let max = GlobalSize(h) / 2;
                    let mut len = 0usize;
                    while len < max && *p.add(len) != 0 { len += 1; }
                    let units = std::slice::from_raw_parts(p, len);
                    out = Some(String::from_utf16_lossy(units));
                }
                GlobalUnlock(h);
            }
            CloseClipboard();
            if out.as_deref() == Some("") { None } else { out }
        }
    }
    pub fn set(s: &str) {
        unsafe {
            if OpenClipboard(std::ptr::null_mut()) == 0 { return; }
            EmptyClipboard();
            let wide: Vec<u16> = s.encode_utf16().chain(std::iter::once(0)).collect();
            let bytes = wide.len() * 2;
            let h = GlobalAlloc(GMEM_MOVEABLE, bytes);
            if !h.is_null() {
                let p = GlobalLock(h) as *mut u16;
                if !p.is_null() {
                    std::ptr::copy_nonoverlapping(wide.as_ptr(), p, wide.len());
                    GlobalUnlock(h);
                    SetClipboardData(CF_UNICODETEXT, h);
                }
            }
            CloseClipboard();
        }
    }
}
#[cfg(target_os = "windows")]
pub use win::{get, set};
