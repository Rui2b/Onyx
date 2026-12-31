//! Prism 的 X11 后端：直接跟 X11 说话，把会话画好的位图贴到窗口里。
//!
//! 这里没有引入任何 GUI 框架（winit/gtk/sdl 一个都不用），只对 libX11 做了一层
//! 很薄的 FFI 绑定：开显示、建窗口、建 XImage、XPutImage 贴图、XNextEvent 取事件。
//! 引擎负责的一切（解析、样式、布局、光栅化）仍在自己手里，窗口只做"显示 + 收鼠标"。
//!
//! 这一版补齐了浏览器该有的三件套：
//!   * 标签页栏（Ctrl+T 新建 / Ctrl+W 关闭 / Ctrl+Tab 切换 / Ctrl+1..9 直达 / 点标签切换）
//!   * 历史栈（Alt+← → / Backspace 后退 / 点行内链接前进后退都记历史）
//!   * 右侧滚动条（按比例画滑块，可点可拖，滚轮、PageUp/Down、j/k、Home/End 也能滚）

use crate::session::{Ev, Key, Session};
use crate::{Opts, Page};
use std::ffi::CString;
use std::os::raw::{c_char, c_int, c_long, c_uint, c_ulong, c_void};

#[repr(C)]
struct XImage {
    width: c_int,
    height: c_int,
    xoffset: c_int,
    format: c_int,
    data: *mut u8,
    byte_order: c_int,
    bitmap_unit: c_int,
    bitmap_bit_order: c_int,
    bitmap_pad: c_int,
    depth: c_int,
    bytes_per_line: c_int,
    bits_per_pixel: c_int,
    red_mask: c_ulong,
    green_mask: c_ulong,
    blue_mask: c_ulong,
}

#[repr(C)]
struct XKeyEvent {
    typ: c_int,
    serial: c_ulong,
    send_event: c_int,
    display: *mut c_void,
    window: c_ulong,
    root: c_ulong,
    subwindow: c_ulong,
    time: c_ulong,
    x: c_int,
    y: c_int,
    x_root: c_int,
    y_root: c_int,
    state: c_uint,
    keycode: c_uint,
    same_screen: c_int,
}

#[repr(C)]
struct XButtonEvent {
    typ: c_int,
    serial: c_ulong,
    send_event: c_int,
    display: *mut c_void,
    window: c_ulong,
    root: c_ulong,
    subwindow: c_ulong,
    time: c_ulong,
    x: c_int,
    y: c_int,
    x_root: c_int,
    y_root: c_int,
    state: c_uint,
    button: c_uint,
    same_screen: c_int,
}

#[repr(C)]
struct XConfigureEvent {
    typ: c_int,
    serial: c_ulong,
    send_event: c_int,
    display: *mut c_void,
    event: c_ulong,
    window: c_ulong,
    x: c_int,
    y: c_int,
    width: c_int,
    height: c_int,
    border_width: c_int,
    above: c_ulong,
    override_redirect: c_int,
}

#[link(name = "X11")]
extern "C" {
    fn XOpenDisplay(name: *const c_char) -> *mut c_void;
    fn XCloseDisplay(dpy: *mut c_void) -> c_int;
    fn XDefaultScreen(dpy: *mut c_void) -> c_int;
    fn XDefaultRootWindow(dpy: *mut c_void) -> c_ulong;
    fn XDefaultVisual(dpy: *mut c_void, screen: c_int) -> *mut c_void;
    fn XDefaultDepth(dpy: *mut c_void, screen: c_int) -> c_int;
    fn XCreateSimpleWindow(
        dpy: *mut c_void,
        parent: c_ulong,
        x: c_int,
        y: c_int,
        w: c_uint,
        h: c_uint,
        border_w: c_uint,
        border: c_ulong,
        background: c_ulong,
    ) -> c_ulong;
    fn XStoreName(dpy: *mut c_void, w: c_ulong, name: *const c_char) -> c_int;
    fn XSelectInput(dpy: *mut c_void, w: c_ulong, mask: c_long) -> c_int;
    fn XMapWindow(dpy: *mut c_void, w: c_ulong) -> c_int;
    fn XFlush(dpy: *mut c_void) -> c_int;
    fn XSync(dpy: *mut c_void, discard: c_int) -> c_int;
    fn XNextEvent(dpy: *mut c_void, ev: *mut c_void) -> c_int;
    fn XPending(dpy: *mut c_void) -> c_int;
    fn XCreateGC(dpy: *mut c_void, w: c_ulong, vmask: c_ulong, vlist: *mut c_void) -> *mut c_void;
    fn XCreateImage(
        dpy: *mut c_void,
        visual: *mut c_void,
        depth: c_uint,
        format: c_int,
        offset: c_int,
        data: *mut c_char,
        w: c_uint,
        h: c_uint,
        bitmap_pad: c_int,
        bytes_per_line: c_int,
    ) -> *mut c_void;
    fn XPutImage(
        dpy: *mut c_void,
        w: c_ulong,
        gc: *mut c_void,
        img: *mut c_void,
        sx: c_int,
        sy: c_int,
        dx: c_int,
        dy: c_int,
        sw: c_uint,
        sh: c_uint,
    ) -> c_int;
    fn XDestroyImage(img: *mut c_void) -> c_int;
    fn XDestroyWindow(dpy: *mut c_void, w: c_ulong) -> c_int;
    fn XLookupKeysym(ev: *mut c_void, index: c_int) -> c_ulong;
    fn XResizeWindow(dpy: *mut c_void, w: c_ulong, width: c_uint, height: c_uint) -> c_int;
}

const EXPOSURE_MASK: c_long = 1 << 15;
const KEY_PRESS_MASK: c_long = 1 << 0;
const BUTTON_PRESS_MASK: c_long = 1 << 2;
const STRUCTURE_NOTIFY_MASK: c_long = 1 << 17;
const BUTTON_RELEASE_MASK: c_long = 1 << 3;
const POINTER_MOTION_MASK: c_long = 1 << 6;
const Z_PIXMAP: c_int = 2;
const LSB_FIRST: c_int = 0;

/// X11 keysym → 抽象按键
fn keysym_to_key(ks: u32, shift: bool) -> Option<Key> {
    Some(match ks {
        0xff0d => Key::Enter,
        0xff1b => Key::Esc,
        0xff08 => Key::Backspace,
        0xff09 => Key::Tab,
        0xff51 => Key::Left,
        0xff53 => Key::Right,
        0xff52 => Key::Up,
        0xff54 => Key::Down,
        0xffff => Key::Delete,
        0xff50 => Key::Home,
        0xff57 => Key::End,
        0xff55 => Key::PageUp,
        0xff56 => Key::PageDown,
        c if c >= 0x20 && c < 0x7f => {
            let ch = char::from_u32(c)?;
            Key::Char(if shift { ch.to_ascii_uppercase() } else { ch })
        }
        _ => return None,
    })
}

/// X11 后端主循环：开窗 → 把事件翻译成 `Ev` → 会话渲染 → XPutImage 贴图
pub fn run_window(page: Page, target: String, o: &Opts) -> Result<(), String> {
    unsafe {
        let dpy = XOpenDisplay(std::ptr::null());
        if dpy.is_null() {
            return Err("连不上 X 显示（DISPLAY 未设置？）".into());
        }
        let screen = XDefaultScreen(dpy);
        let root_win = XDefaultRootWindow(dpy);
        let visual = XDefaultVisual(dpy, screen);
        let depth = XDefaultDepth(dpy, screen);

        let mut sess = Session::new(page, target, o);
        let win_w = sess.w;
        let win_h = sess.h;
        let win = XCreateSimpleWindow(
            dpy,
            root_win,
            40,
            40,
            win_w as c_uint,
            win_h as c_uint,
            1,
            0,
            0xffffff,
        );
        let name = CString::new(sess.title()).unwrap_or_else(|_| CString::new("Prism").unwrap());
        XStoreName(dpy, win, name.as_ptr());
        XSelectInput(
            dpy,
            win,
            EXPOSURE_MASK
                | KEY_PRESS_MASK
                | BUTTON_PRESS_MASK
                | BUTTON_RELEASE_MASK
                | POINTER_MOTION_MASK
                | STRUCTURE_NOTIFY_MASK,
        );
        XMapWindow(dpy, win);
        XFlush(dpy);
        let gc = XCreateGC(dpy, win, 0, std::ptr::null_mut());

        let mut evbuf = [0u8; 256];
        let mut image: *mut XImage = std::ptr::null_mut();

        loop {
            while XPending(dpy) > 0 {
                if XNextEvent(dpy, evbuf.as_mut_ptr() as *mut c_void) != 0 {
                    break;
                }
                let typ = *(evbuf.as_ptr() as *const c_int);
                match typ {
                    12 => sess.handle(Ev::Expose)?,
                    22 => {
                        let ce = &*(evbuf.as_ptr() as *const XConfigureEvent);
                        sess.handle(Ev::Resize(ce.width as f32, ce.height as f32))?;
                    }
                    4 => {
                        let be = &*(evbuf.as_ptr() as *const XButtonEvent);
                        let (mx, my) = (be.x as f32, be.y as f32);
                        match be.button {
                            4 => sess.handle(Ev::Wheel(-90.0))?,
                            5 => sess.handle(Ev::Wheel(90.0))?,
                            1 => sess.handle(Ev::MouseDown(mx, my))?,
                            _ => {}
                        }
                    }
                    5 => {
                        let be = &*(evbuf.as_ptr() as *const XButtonEvent);
                        if be.button == 1 {
                            sess.handle(Ev::MouseUp(be.x as f32, be.y as f32))?;
                        }
                    }
                    6 => {
                        let me = &*(evbuf.as_ptr() as *const XButtonEvent);
                        sess.handle(Ev::MouseMove(me.x as f32, me.y as f32))?;
                    }
                    2 => {
                        let ks = XLookupKeysym(evbuf.as_mut_ptr() as *mut c_void, 0) as u32;
                        let state = (*(evbuf.as_ptr() as *const XKeyEvent)).state;
                        let ctrl = state & 4 != 0;
                        let alt = state & 8 != 0;
                        let shift = state & 1 != 0;
                        // 编辑态要用「移位后」的 keysym，否则 `:` 会变成 `;`
                        let ks_shift = if shift {
                            let k1 = XLookupKeysym(evbuf.as_mut_ptr() as *mut c_void, 1) as u32;
                            if k1 != 0 { k1 } else { ks }
                        } else {
                            ks
                        };
                        if let Some(key) = keysym_to_key(ks_shift, shift) {
                            sess.handle(Ev::Key { key, ctrl, alt, shift })?;
                        }
                        let _ = ks;
                    }
                    _ => {}
                }
            }

            sess.tick();
            if sess.quit() {
                break;
            }
            if sess.needs_render() {
                sess.render()?;
                let comp = sess.canvas().ok_or("会话没有画布")?;
                let (fw, fh) = (comp.w, comp.h);
                if !image.is_null() {
                    XDestroyImage(image as *mut c_void);
                    image = std::ptr::null_mut();
                }
                let n = fw * fh * 4;
                let data = libc_malloc(n);
                if data.is_null() {
                    return Err("窗口画布内存不足".into());
                }
                let buf = std::slice::from_raw_parts_mut(data, n);
                for i in 0..fw * fh {
                    let s = i * 4;
                    let (rr, gg, bb) = (
                        comp.data[s] as u32,
                        comp.data[s + 1] as u32,
                        comp.data[s + 2] as u32,
                    );
                    // X11 的 24 位真彩在内存里是 BGRX
                    let px = (rr << 16) | (gg << 8) | bb;
                    buf[s] = (px & 0xff) as u8;
                    buf[s + 1] = ((px >> 8) & 0xff) as u8;
                    buf[s + 2] = ((px >> 16) & 0xff) as u8;
                    buf[s + 3] = 0;
                }
                let img = XCreateImage(
                    dpy,
                    visual,
                    depth as c_uint,
                    Z_PIXMAP,
                    0,
                    data as *mut c_char,
                    fw as c_uint,
                    fh as c_uint,
                    32,
                    0,
                ) as *mut XImage;
                if img.is_null() {
                    return Err("创建 XImage 失败".into());
                }
                image = img;
                XPutImage(
                    dpy,
                    win,
                    gc,
                    image as *mut c_void,
                    0,
                    0,
                    0,
                    0,
                    fw as c_uint,
                    fh as c_uint,
                );
                XSync(dpy, 0);
                let t = sess.title();
                if let Ok(cs) = CString::new(t) {
                    XStoreName(dpy, win, cs.as_ptr());
                }
            }
            std::thread::sleep(std::time::Duration::from_millis(8));
        }

        if !image.is_null() {
            XDestroyImage(image as *mut c_void);
        }
        XDestroyWindow(dpy, win);
        XCloseDisplay(dpy);
        Ok(())
    }
}

extern "C" {
    #[link_name = "malloc"]
    fn c_malloc(size: usize) -> *mut u8;
}

fn libc_malloc(n: usize) -> *mut u8 {
    unsafe { c_malloc(n) }
}

/// 让编译器别抱怨未使用的符号
#[allow(dead_code)]
fn _unused(dpy: *mut c_void, w: c_ulong) {
    unsafe {
        XResizeWindow(dpy, w, 1, 1);
    }
}
