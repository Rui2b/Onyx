//! Prism 的 Win32 后端：不引入任何 GUI 框架，只用 user32/gdi32 的一层薄 FFI。
//!
//! 和 X11 / Cocoa 后端一样，解析、样式、布局、光栅化都在共享的 `Session` 里；
//! 这里只负责开窗口、翻译消息、用 `StretchDIBits` 把 RGBA 画布贴到窗口上。
//! 标签页、地址栏、历史栈、滚动条、快捷键全部复用 `session.rs`。

use crate::session::{Ev, Key, Session};
use crate::{Opts, Page};
use std::ffi::c_void;
use std::mem::size_of;

type HWND = *mut c_void;
type HINSTANCE = *mut c_void;
type HICON = *mut c_void;
type HCURSOR = *mut c_void;
type HBRUSH = *mut c_void;
type HDC = *mut c_void;
type HMENU = *mut c_void;
type HGDIOBJ = *mut c_void;
type WPARAM = usize;
type LPARAM = isize;
type LRESULT = isize;
type BOOL = i32;
type UINT = u32;

const WS_OVERLAPPEDWINDOW: u32 = 0x00CF_0000;
const WS_VISIBLE: u32 = 0x1000_0000;
const CW_USEDEFAULT: i32 = 0x8000_0000u32 as i32;
const CS_HREDRAW: u32 = 0x0002;
const CS_VREDRAW: u32 = 0x0001;
const SW_SHOW: i32 = 5;
const PM_REMOVE: u32 = 0x0001;

const WM_DESTROY: u32 = 0x0002;
const WM_SIZE: u32 = 0x0005;
const WM_PAINT: u32 = 0x000F;
const WM_CLOSE: u32 = 0x0010;
const WM_KEYDOWN: u32 = 0x0100;
const WM_SYSKEYDOWN: u32 = 0x0104;
const WM_CHAR: u32 = 0x0102;
const WM_MOUSEMOVE: u32 = 0x0200;
const WM_LBUTTONDOWN: u32 = 0x0201;
const WM_LBUTTONUP: u32 = 0x0202;
const WM_MOUSEWHEEL: u32 = 0x020A;
const WM_GETOBJECT: u32 = 0x003D;

const VK_BACK: u32 = 0x08;
const VK_TAB: u32 = 0x09;
const VK_RETURN: u32 = 0x0D;
const VK_SHIFT: i32 = 0x10;
const VK_CONTROL: i32 = 0x11;
const VK_MENU: i32 = 0x12;
const VK_ESCAPE: u32 = 0x1B;
const VK_PRIOR: u32 = 0x21;
const VK_NEXT: u32 = 0x22;
const VK_END: u32 = 0x23;
const VK_HOME: u32 = 0x24;
const VK_LEFT: u32 = 0x25;
const VK_UP: u32 = 0x26;
const VK_RIGHT: u32 = 0x27;
const VK_DOWN: u32 = 0x28;
const VK_DELETE: u32 = 0x2E;
const VK_SPACE: u32 = 0x20;

const WHITE_BRUSH: i32 = 0;
const DIB_RGB_COLORS: u32 = 0;
const SRCCOPY: u32 = 0x00CC_0020;
const IDC_ARROW: usize = 32512;

#[repr(C)]
struct POINT {
    x: i32,
    y: i32,
}

#[repr(C)]
struct RECT {
    left: i32,
    top: i32,
    right: i32,
    bottom: i32,
}

#[repr(C)]
struct MSG {
    hwnd: HWND,
    message: UINT,
    wparam: WPARAM,
    lparam: LPARAM,
    time: u32,
    pt: POINT,
    lprivate: u32,
}

#[repr(C)]
struct PAINTSTRUCT {
    hdc: HDC,
    f_erase: BOOL,
    rc_paint: RECT,
    f_restore: BOOL,
    f_inc_update: BOOL,
    rgb_reserved: [u8; 32],
}

#[repr(C)]
struct BITMAPINFOHEADER {
    bi_size: u32,
    bi_width: i32,
    bi_height: i32,
    bi_planes: u16,
    bi_bit_count: u16,
    bi_compression: u32,
    bi_size_image: u32,
    bi_x_pels_per_meter: i32,
    bi_y_pels_per_meter: i32,
    bi_clr_used: u32,
    bi_clr_important: u32,
}

#[repr(C)]
struct BITMAPINFO {
    bmi_header: BITMAPINFOHEADER,
    bmi_colors: [u32; 1],
}

#[repr(C)]
struct WNDCLASSEXW {
    cb_size: u32,
    style: u32,
    lpfn_wnd_proc: Option<unsafe extern "system" fn(HWND, UINT, WPARAM, LPARAM) -> LRESULT>,
    cb_cls_extra: i32,
    cb_wnd_extra: i32,
    h_instance: HINSTANCE,
    h_icon: HICON,
    h_cursor: HCURSOR,
    hbr_background: HBRUSH,
    lpsz_menu_name: *const u16,
    lpsz_class_name: *const u16,
    h_icon_sm: HICON,
}

#[link(name = "user32")]
extern "system" {
    fn RegisterClassExW(wc: *const WNDCLASSEXW) -> u16;
    fn CreateWindowExW(
        ex_style: u32,
        class_name: *const u16,
        window_name: *const u16,
        style: u32,
        x: i32,
        y: i32,
        width: i32,
        height: i32,
        parent: HWND,
        menu: HMENU,
        instance: HINSTANCE,
        param: *mut c_void,
    ) -> HWND;
    fn DefWindowProcW(hwnd: HWND, msg: UINT, wparam: WPARAM, lparam: LPARAM) -> LRESULT;
    fn ShowWindow(hwnd: HWND, cmd: i32) -> BOOL;
    fn UpdateWindow(hwnd: HWND) -> BOOL;
    fn PeekMessageW(msg: *mut MSG, hwnd: HWND, min: UINT, max: UINT, remove: UINT) -> BOOL;
    fn TranslateMessage(msg: *const MSG) -> BOOL;
    fn DispatchMessageW(msg: *const MSG) -> LRESULT;
    fn PostQuitMessage(code: i32);
    fn DestroyWindow(hwnd: HWND) -> BOOL;
    fn InvalidateRect(hwnd: HWND, rect: *const RECT, erase: BOOL) -> BOOL;
    fn SetWindowTextW(hwnd: HWND, text: *const u16) -> BOOL;
    fn BeginPaint(hwnd: HWND, ps: *mut PAINTSTRUCT) -> HDC;
    fn EndPaint(hwnd: HWND, ps: *const PAINTSTRUCT) -> BOOL;
    fn GetClientRect(hwnd: HWND, rect: *mut RECT) -> BOOL;
    fn GetKeyState(vk: i32) -> i16;
    fn SetCapture(hwnd: HWND) -> HWND;
    fn ReleaseCapture() -> BOOL;
    fn AdjustWindowRect(rect: *mut RECT, style: u32, menu: BOOL) -> BOOL;
    fn LoadCursorW(instance: HINSTANCE, name: *const u16) -> HCURSOR;
    fn LoadIconW(instance: HINSTANCE, name: *const u16) -> HICON;
    fn SetProcessDPIAware() -> BOOL;
    fn GetConsoleWindow() -> HWND;
    fn GetDC(hwnd: HWND) -> HDC;
    fn ReleaseDC(hwnd: HWND, hdc: HDC) -> i32;
}

#[link(name = "gdi32")]
extern "system" {
    fn StretchDIBits(
        hdc: HDC,
        x_dest: i32,
        y_dest: i32,
        w_dest: i32,
        h_dest: i32,
        x_src: i32,
        y_src: i32,
        w_src: i32,
        h_src: i32,
        bits: *const c_void,
        bmi: *const BITMAPINFO,
        usage: u32,
        rop: u32,
    ) -> i32;
    fn GetStockObject(obj: i32) -> HGDIOBJ;
    fn GetDeviceCaps(hdc: HDC, index: i32) -> i32;
}

#[link(name = "kernel32")]
extern "system" {
    fn GetModuleHandleW(name: *const u16) -> HINSTANCE;
}

struct WinState {
    sess: Session,
    bgra: Vec<u8>,
    hwnd: HWND,
    title: String,
    pending_high: Option<u16>,
}

static mut STATE: *mut WinState = std::ptr::null_mut();

/// 双击启动（无参数）时把控制台子系统自带的黑窗摘掉；命令行带参数调用时保留控制台。
pub fn hide_console() {
    unsafe {
        let con = GetConsoleWindow();
        if !con.is_null() {
            ShowWindow(con, 0); // SW_HIDE：只藏黑窗，不切断 stdout/stderr 句柄
        }
    }
}

fn wide(s: &str) -> Vec<u16> {
    s.encode_utf16().chain(std::iter::once(0)).collect()
}

unsafe fn lparam_x(lparam: LPARAM) -> f32 {
    (lparam & 0xffff) as i16 as f32
}
unsafe fn lparam_y(lparam: LPARAM) -> f32 {
    ((lparam >> 16) & 0xffff) as i16 as f32
}

unsafe fn refresh_pixels(st: *mut WinState) {
    let sess = &(*st).sess;
    let Some(canvas) = sess.canvas() else {
        return;
    };
    let n = canvas.w * canvas.h;
    let bytes = n * 4;
    if (*st).bgra.len() != bytes {
        (*st).bgra.resize(bytes, 0);
    }
    let dst = &mut (*st).bgra;
    let src = &canvas.data;
    for i in 0..n {
        let s = i * 4;
        // 画布是 RGBA，GDI 的 32bpp BI_RGB 在内存里是 BGRA
        dst[s] = src[s + 2];
        dst[s + 1] = src[s + 1];
        dst[s + 2] = src[s];
        dst[s + 3] = 0xff;
    }
}

unsafe fn paint(st: *mut WinState, hdc: HDC) {
    let Some(canvas) = (*st).sess.canvas() else {
        return;
    };
    if (*st).bgra.len() != canvas.w * canvas.h * 4 || canvas.w == 0 || canvas.h == 0 {
        return;
    }
    let mut rc = RECT { left: 0, top: 0, right: 0, bottom: 0 };
    GetClientRect((*st).hwnd, &mut rc);
    let cw = (rc.right - rc.left).max(1);
    let ch = (rc.bottom - rc.top).max(1);
    let bmi = BITMAPINFO {
        bmi_header: BITMAPINFOHEADER {
            bi_size: size_of::<BITMAPINFOHEADER>() as u32,
            bi_width: canvas.w as i32,
            bi_height: -(canvas.h as i32), // 负高度 = 自上而下
            bi_planes: 1,
            bi_bit_count: 32,
            bi_compression: 0, // BI_RGB
            bi_size_image: (canvas.w * canvas.h * 4) as u32,
            bi_x_pels_per_meter: 0,
            bi_y_pels_per_meter: 0,
            bi_clr_used: 0,
            bi_clr_important: 0,
        },
        bmi_colors: [0],
    };
    StretchDIBits(
        hdc,
        0,
        0,
        cw,
        ch,
        0,
        0,
        canvas.w as i32,
        canvas.h as i32,
        (*st).bgra.as_ptr() as *const c_void,
        &bmi,
        DIB_RGB_COLORS,
        SRCCOPY,
    );
}

unsafe extern "system" fn wndproc(hwnd: HWND, msg: UINT, wparam: WPARAM, lparam: LPARAM) -> LRESULT {
    // P12：Windows 读屏桥（UI Automation / Narrator）——收到 WM_GETOBJECT 时把根元素交给 UIA Core
    if msg == WM_GETOBJECT {
        if let Some(r) = crate::a11y_uia::on_wm_getobject(hwnd, wparam, lparam) {
            return r;
        }
        return DefWindowProcW(hwnd, msg, wparam, lparam);
    }
    let st = STATE;
    if st.is_null() {
        return DefWindowProcW(hwnd, msg, wparam, lparam);
    }
    match msg {
        WM_SIZE => {
            let w = (lparam & 0xffff) as i32;
            let h = ((lparam >> 16) & 0xffff) as i32;
            let _ = (*st).sess.handle(Ev::Resize(w as f32, h as f32));
            0
        }
        WM_PAINT => {
            let mut ps: PAINTSTRUCT = std::mem::zeroed();
            let hdc = BeginPaint(hwnd, &mut ps);
            paint(st, hdc);
            EndPaint(hwnd, &ps);
            0
        }
        WM_MOUSEMOVE => {
            let _ = (*st).sess.handle(Ev::MouseMove(lparam_x(lparam), lparam_y(lparam)));
            0
        }
        WM_LBUTTONDOWN => {
            SetCapture(hwnd);
            let _ = (*st)
                .sess
                .handle(Ev::MouseDown(lparam_x(lparam), lparam_y(lparam)));
            0
        }
        WM_LBUTTONUP => {
            ReleaseCapture();
            let _ = (*st)
                .sess
                .handle(Ev::MouseUp(lparam_x(lparam), lparam_y(lparam)));
            0
        }
        WM_MOUSEWHEEL => {
            let delta = ((wparam >> 16) & 0xffff) as u16 as i16 as f32;
            let _ = (*st).sess.handle(Ev::Wheel(-(delta / 120.0) * 90.0));
            0
        }
        WM_KEYDOWN | WM_SYSKEYDOWN => {
            let vk = wparam as u32;
            let ctrl = (GetKeyState(VK_CONTROL) as u16 & 0x8000) != 0;
            let alt = (GetKeyState(VK_MENU) as u16 & 0x8000) != 0;
            let shift = (GetKeyState(VK_SHIFT) as u16 & 0x8000) != 0;
            let key = match vk {
                VK_RETURN => Some(Key::Enter),
                VK_ESCAPE => Some(Key::Esc),
                VK_BACK => Some(Key::Backspace),
                VK_TAB => Some(Key::Tab),
                VK_LEFT => Some(Key::Left),
                VK_RIGHT => Some(Key::Right),
                VK_UP => Some(Key::Up),
                VK_DOWN => Some(Key::Down),
                VK_DELETE => Some(Key::Delete),
                VK_HOME => Some(Key::Home),
                VK_END => Some(Key::End),
                VK_PRIOR => Some(Key::PageUp),
                VK_NEXT => Some(Key::PageDown),
                0x41..=0x5A if ctrl || alt => {
                    Some(Key::Char((b'a' + (vk as u8 - b'A')) as char))
                }
                VK_SPACE if ctrl || alt => Some(Key::Char(' ')),
                _ => None,
            };
            if let Some(key) = key {
                let _ = (*st).sess.handle(Ev::Key { key, ctrl, alt, shift });
            }
            0
        }
        WM_CHAR => {
            let ctrl = (GetKeyState(VK_CONTROL) as u16 & 0x8000) != 0;
            let alt = (GetKeyState(VK_MENU) as u16 & 0x8000) != 0;
            // 单独 Ctrl / Alt 是快捷键，不产生文字；Ctrl+Alt 可能是 AltGr 输入字符，放行
            if ctrl != alt {
                return 0;
            }
            let unit = wparam as u32;
            let ch = if (0xD800..=0xDBFF).contains(&unit) {
                (*st).pending_high = Some(unit as u16);
                None
            } else if (0xDC00..=0xDFFF).contains(&unit) {
                let cp = (*st).pending_high.take().map(|hi| {
                    0x10000 + (((hi as u32 - 0xD800) << 10) | (unit - 0xDC00))
                });
                cp.and_then(char::from_u32)
            } else {
                (*st).pending_high = None;
                char::from_u32(unit)
            };
            if let Some(c) = ch {
                if !c.is_control() {
                    let _ = (*st).sess.handle(Ev::Key {
                        key: Key::Char(c),
                        ctrl: false,
                        alt: false,
                        shift: false,
                    });
                }
            }
            0
        }
        WM_CLOSE => {
            let _ = (*st).sess.handle(Ev::Quit);
            DestroyWindow(hwnd);
            0
        }
        WM_DESTROY => {
            PostQuitMessage(0);
            0
        }
        _ => DefWindowProcW(hwnd, msg, wparam, lparam),
    }
}

/// Win32 后端主循环：注册窗口类 → 开窗 → 消息循环 → 会话渲染 → StretchDIBits 贴图
pub fn run_window(page: Page, target: String, o: &Opts) -> Result<(), String> {
    unsafe {
        SetProcessDPIAware();
        let mut sess = Session::new(page, target, o);
        if std::env::var("PRISM_SCALE").is_err() {
            // P2：读取系统 DPI（GetDeviceCaps(LOGPIXELSX)/96）设置初始缩放，支持 125%/150%/200% 屏
            let mut scale = 1.0f32;
            let hdc = GetDC(std::ptr::null_mut());
            if !hdc.is_null() {
                let dpi = GetDeviceCaps(hdc, 88); // LOGPIXELSX
                ReleaseDC(std::ptr::null_mut(), hdc);
                if dpi >= 96 {
                    scale = dpi as f32 / 96.0;
                }
            }
            sess.set_scale(scale);
        }

        let hinstance = GetModuleHandleW(std::ptr::null());
        let class_name = wide("PrismWin32Window");
        let wc = WNDCLASSEXW {
            cb_size: size_of::<WNDCLASSEXW>() as u32,
            style: CS_HREDRAW | CS_VREDRAW,
            lpfn_wnd_proc: Some(wndproc),
            cb_cls_extra: 0,
            cb_wnd_extra: 0,
            h_instance: hinstance,
            h_icon: LoadIconW(hinstance, 1usize as *const u16),
            h_cursor: LoadCursorW(std::ptr::null_mut(), IDC_ARROW as *const u16),
            hbr_background: GetStockObject(WHITE_BRUSH),
            lpsz_menu_name: std::ptr::null(),
            lpsz_class_name: class_name.as_ptr(),
            h_icon_sm: LoadIconW(hinstance, 1usize as *const u16),
        };
        if RegisterClassExW(&wc) == 0 {
            return Err("RegisterClassExW 失败".into());
        }

        let style = WS_OVERLAPPEDWINDOW | WS_VISIBLE;
        let mut rc = RECT {
            left: 0,
            top: 0,
            right: sess.w as i32,
            bottom: sess.h as i32,
        };
        AdjustWindowRect(&mut rc, style, 0);
        let win_w = (rc.right - rc.left).max(320);
        let win_h = (rc.bottom - rc.top).max(240);
        let title0 = wide(&sess.title());
        let hwnd = CreateWindowExW(
            0,
            class_name.as_ptr(),
            title0.as_ptr(),
            style,
            CW_USEDEFAULT,
            CW_USEDEFAULT,
            win_w,
            win_h,
            std::ptr::null_mut(),
            std::ptr::null_mut(),
            hinstance,
            std::ptr::null_mut(),
        );
        if hwnd.is_null() {
            return Err("CreateWindowExW 失败".into());
        }
        // P12：登记窗口句柄，读屏桥开始按帧发布 UIA 快照
        crate::a11y_uia::set_hwnd(hwnd);

        let mut state = WinState {
            sess,
            bgra: Vec::new(),
            hwnd,
            title: String::new(),
            pending_high: None,
        };
        let st: *mut WinState = &mut state;
        STATE = st;

        ShowWindow(hwnd, SW_SHOW);
        UpdateWindow(hwnd);

        let mut msg: MSG = std::mem::zeroed();
        loop {
            while PeekMessageW(&mut msg, std::ptr::null_mut(), 0, 0, PM_REMOVE) != 0 {
                if msg.message == 0x0012 {
                    // WM_QUIT
                    STATE = std::ptr::null_mut();
                    return Ok(());
                }
                TranslateMessage(&msg);
                DispatchMessageW(&msg);
            }

            (*st).sess.tick();
            if (*st).sess.quit() {
                break;
            }
            if (*st).sess.needs_render() {
                (*st).sess.render()?;
                refresh_pixels(st);
                let title = (*st).sess.title();
                if title != (*st).title {
                    let w = wide(&title);
                    SetWindowTextW(hwnd, w.as_ptr());
                    (*st).title = title;
                }
                InvalidateRect(hwnd, std::ptr::null(), 0);
            }
            std::thread::sleep(std::time::Duration::from_millis(8));
        }

        STATE = std::ptr::null_mut();
        DestroyWindow(hwnd);
        Ok(())
    }
}
