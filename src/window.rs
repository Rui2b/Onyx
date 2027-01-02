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

extern "C" {
    fn dlopen(filename: *const c_char, flags: c_int) -> *mut c_void;
    fn dlsym(handle: *mut c_void, symbol: *const c_char) -> *mut c_void;
}

const RTLD_NOW: c_int = 2;
const RTLD_GLOBAL: c_int = 0x100;

/// 运行期从 libX11.so.6 取函数指针：这样二进制不写死 libX11 链接依赖，
/// 静态 musl / ARM64 版本也能编出来，在没装 X11 的服务器上仍可只跑截图/打包命令。
struct X11 {
    open_display: unsafe extern "C" fn(*const c_char) -> *mut c_void,
    close_display: unsafe extern "C" fn(*mut c_void) -> c_int,
    default_screen: unsafe extern "C" fn(*mut c_void) -> c_int,
    default_root_window: unsafe extern "C" fn(*mut c_void) -> c_ulong,
    default_visual: unsafe extern "C" fn(*mut c_void, c_int) -> *mut c_void,
    default_depth: unsafe extern "C" fn(*mut c_void, c_int) -> c_int,
    create_simple_window: unsafe extern "C" fn(
        *mut c_void,
        c_ulong,
        c_int,
        c_int,
        c_uint,
        c_uint,
        c_uint,
        c_ulong,
        c_ulong,
    ) -> c_ulong,
    store_name: unsafe extern "C" fn(*mut c_void, c_ulong, *const c_char) -> c_int,
    select_input: unsafe extern "C" fn(*mut c_void, c_ulong, c_long) -> c_int,
    map_window: unsafe extern "C" fn(*mut c_void, c_ulong) -> c_int,
    flush: unsafe extern "C" fn(*mut c_void) -> c_int,
    sync: unsafe extern "C" fn(*mut c_void, c_int) -> c_int,
    next_event: unsafe extern "C" fn(*mut c_void, *mut c_void) -> c_int,
    pending: unsafe extern "C" fn(*mut c_void) -> c_int,
    create_gc: unsafe extern "C" fn(*mut c_void, c_ulong, c_ulong, *mut c_void) -> *mut c_void,
    create_image: unsafe extern "C" fn(
        *mut c_void,
        *mut c_void,
        c_uint,
        c_int,
        c_int,
        *mut c_char,
        c_uint,
        c_uint,
        c_int,
        c_int,
    ) -> *mut c_void,
    put_image: unsafe extern "C" fn(
        *mut c_void,
        c_ulong,
        *mut c_void,
        *mut c_void,
        c_int,
        c_int,
        c_int,
        c_int,
        c_uint,
        c_uint,
    ) -> c_int,
    destroy_image: unsafe extern "C" fn(*mut c_void) -> c_int,
    destroy_window: unsafe extern "C" fn(*mut c_void, c_ulong) -> c_int,
    lookup_keysym: unsafe extern "C" fn(*mut c_void, c_int) -> c_ulong,
    /// P2：X11 资源管理器字符串（解析 Xft.dpi）
    resource_manager_string: Option<unsafe extern "C" fn(*mut c_void) -> *const c_char>,
}

unsafe fn sym_ptr(lib: *mut c_void, name: &str) -> *mut c_void {
    let Ok(cname) = CString::new(name) else { return std::ptr::null_mut() };
    dlsym(lib, cname.as_ptr())
}

/// 解析 X11 的 `Xft.dpi: 144` 资源并换算为缩放比例（四舍五入到常见档位）。
fn x11_dpi_scale(x: &X11, dpy: *mut c_void) -> Option<f32> {
    unsafe {
        let f = x.resource_manager_string?;
        let s = f(dpy);
        if s.is_null() { return None; }
        let text = std::ffi::CStr::from_ptr(s).to_string_lossy();
        for line in text.lines() {
            let l = line.trim();
            if let Some(rest) = l.strip_prefix("Xft.dpi:") {
                if let Ok(dpi) = rest.trim().parse::<f32>() {
                    if dpi >= 72.0 && dpi <= 480.0 {
                        let raw = dpi / 96.0;
                        return Some((raw * 4.0).round() / 4.0);
                    }
                }
            }
        }
        None
    }
}

unsafe fn sym<T: Copy>(lib: *mut c_void, name: &str) -> Result<T, String> {
    let cname = CString::new(name).map_err(|_| format!("非法符号名 {name}"))?;
    let p = dlsym(lib, cname.as_ptr());
    if p.is_null() {
        return Err(format!("libX11 缺少符号 {name}"));
    }
    Ok(std::mem::transmute_copy(&p))
}

fn load_x11() -> Result<X11, String> {
    unsafe {
        let mut lib = dlopen(b"libX11.so.6\0".as_ptr() as *const c_char, RTLD_NOW | RTLD_GLOBAL);
        if lib.is_null() {
            lib = dlopen(b"libX11.so\0".as_ptr() as *const c_char, RTLD_NOW | RTLD_GLOBAL);
        }
        if lib.is_null() {
            return Err("加载 libX11 失败（请安装 X11 运行库 libX11.so.6）".into());
        }
        Ok(X11 {
            open_display: sym(lib, "XOpenDisplay")?,
            close_display: sym(lib, "XCloseDisplay")?,
            default_screen: sym(lib, "XDefaultScreen")?,
            default_root_window: sym(lib, "XDefaultRootWindow")?,
            default_visual: sym(lib, "XDefaultVisual")?,
            default_depth: sym(lib, "XDefaultDepth")?,
            create_simple_window: sym(lib, "XCreateSimpleWindow")?,
            store_name: sym(lib, "XStoreName")?,
            select_input: sym(lib, "XSelectInput")?,
            map_window: sym(lib, "XMapWindow")?,
            flush: sym(lib, "XFlush")?,
            sync: sym(lib, "XSync")?,
            next_event: sym(lib, "XNextEvent")?,
            pending: sym(lib, "XPending")?,
            create_gc: sym(lib, "XCreateGC")?,
            create_image: sym(lib, "XCreateImage")?,
            put_image: sym(lib, "XPutImage")?,
            destroy_image: sym(lib, "XDestroyImage")?,
            destroy_window: sym(lib, "XDestroyWindow")?,
            lookup_keysym: sym(lib, "XLookupKeysym")?,
            resource_manager_string: std::mem::transmute_copy(&sym_ptr(lib, "XResourceManagerString")),
        })
    }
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
    let x = load_x11()?;
    unsafe {
        let dpy = (x.open_display)(std::ptr::null());
        if dpy.is_null() {
            return Err("连不上 X 显示（DISPLAY 未设置？）".into());
        }
        let screen = (x.default_screen)(dpy);
        let root_win = (x.default_root_window)(dpy);
        let visual = (x.default_visual)(dpy, screen);
        let depth = (x.default_depth)(dpy, screen);

        let mut sess = Session::new(page, target, o);
        // P2：Linux DPI 细节：PRISM_SCALE 优先；否则看 GDK_SCALE / QT_SCALE_FACTOR，再否则解析 Xft.dpi
        if std::env::var("PRISM_SCALE").is_err() && std::env::var("GDK_SCALE").is_err() && std::env::var("QT_SCALE_FACTOR").is_err() {
            if let Some(s) = x11_dpi_scale(&x, dpy) {
                sess.set_scale(s);
            }
        }
        let win_w = sess.w;
        let win_h = sess.h;
        let win = (x.create_simple_window)(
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
        (x.store_name)(dpy, win, name.as_ptr());
        (x.select_input)(
            dpy,
            win,
            EXPOSURE_MASK
                | KEY_PRESS_MASK
                | BUTTON_PRESS_MASK
                | BUTTON_RELEASE_MASK
                | POINTER_MOTION_MASK
                | STRUCTURE_NOTIFY_MASK,
        );
        (x.map_window)(dpy, win);
        (x.flush)(dpy);
        let gc = (x.create_gc)(dpy, win, 0, std::ptr::null_mut());

        let mut evbuf = [0u8; 256];
        let mut image: *mut XImage = std::ptr::null_mut();

        loop {
            while (x.pending)(dpy) > 0 {
                if (x.next_event)(dpy, evbuf.as_mut_ptr() as *mut c_void) != 0 {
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
                        let ks = (x.lookup_keysym)(evbuf.as_mut_ptr() as *mut c_void, 0) as u32;
                        let state = (*(evbuf.as_ptr() as *const XKeyEvent)).state;
                        let ctrl = state & 4 != 0;
                        let alt = state & 8 != 0;
                        let shift = state & 1 != 0;
                        // 编辑态要用「移位后」的 keysym，否则 `:` 会变成 `;`
                        let ks_shift = if shift {
                            let k1 = (x.lookup_keysym)(evbuf.as_mut_ptr() as *mut c_void, 1) as u32;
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
                    (x.destroy_image)(image as *mut c_void);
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
                let img = (x.create_image)(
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
                (x.put_image)(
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
                (x.sync)(dpy, 0);
                let t = sess.title();
                if let Ok(cs) = CString::new(t) {
                    (x.store_name)(dpy, win, cs.as_ptr());
                }
            }
            std::thread::sleep(std::time::Duration::from_millis(8));
        }

        if !image.is_null() {
            (x.destroy_image)(image as *mut c_void);
        }
        (x.destroy_window)(dpy, win);
        (x.close_display)(dpy);
        Ok(())
    }
}

extern "C" {
    #[link_name = "malloc"]
    fn c_malloc(size: usize) -> *mut c_void;
}

fn libc_malloc(n: usize) -> *mut u8 {
    unsafe { c_malloc(n) as *mut u8 }
}
