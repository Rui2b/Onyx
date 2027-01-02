//! Prism 的 macOS（Cocoa）窗口后端。
//!
//! 和 X11 后端一样：不引入 winit / glutin / sdl 之类框架，只对 AppKit + CoreGraphics
//! 做一层薄 FFI。分工是——
//!   * `session.rs` 负责所有浏览器行为（标签、历史、地址栏、滚动、命中测试、合成）
//!   * 这里只负责三件事：开 NSWindow、把系统事件翻译成 `Ev`、把 `Bitmap` 贴到 layer 上
//!
//! 贴图路径：RGBA 字节 → CFData → CGDataProvider → CGImage → CALayer.contents。
//! 事件路径：自己驱动 `nextEventMatchingMask:`（不走 [NSApp run]，方便和渲染循环合在一起），
//! 鼠标/键盘/滚轮都翻译成抽象事件；标题栏上的点击交还给 AppKit，这样窗口照样能拖能缩放。

use crate::session::{Ev, Key, Session};
use crate::{Opts, Page};
use std::ffi::CString;
use std::os::raw::{c_char, c_int, c_long, c_ulong, c_ushort, c_void};

// ---------- CoreGraphics 的基本类型 ----------

#[repr(C)]
#[derive(Clone, Copy, Default)]
pub struct CGPoint {
    x: f64,
    y: f64,
}

#[repr(C)]
#[derive(Clone, Copy, Default)]
pub struct CGSize {
    w: f64,
    h: f64,
}

#[repr(C)]
#[derive(Clone, Copy, Default)]
pub struct CGRect {
    origin: CGPoint,
    size: CGSize,
}

type Id = *mut c_void;
type Sel = *mut c_void;

/// NSRange（location, length）
#[repr(C)]
#[derive(Clone, Copy, Default)]
pub struct NSRange {
    pub loc: c_ulong,
    pub len: c_ulong,
}

type Imp = *const c_void;

#[link(name = "AppKit", kind = "framework")]
extern "C" {}

#[link(name = "CoreGraphics", kind = "framework")]
extern "C" {
    fn CGColorSpaceCreateDeviceRGB() -> Id;
    fn CGColorSpaceRelease(space: Id);
    fn CGDataProviderCreateWithCFData(data: Id) -> Id;
    fn CGDataProviderRelease(p: Id);
    fn CGImageCreate(
        width: usize,
        height: usize,
        bits_per_component: usize,
        bits_per_pixel: usize,
        bytes_per_row: usize,
        space: Id,
        bitmap_info: u32,
        provider: Id,
        decode: *const f64,
        should_interpolate: bool,
        intent: c_int,
    ) -> Id;
    fn CGImageRelease(img: Id);
}

#[link(name = "CoreFoundation", kind = "framework")]
extern "C" {
    fn CFDataCreate(allocator: Id, bytes: *const u8, length: isize) -> Id;
    fn CFRelease(cf: Id);
}

#[link(name = "objc")]
extern "C" {
    fn objc_getClass(name: *const c_char) -> Id;
    fn sel_registerName(name: *const c_char) -> Sel;

    // objc_msgSend 的不同签名（arm64 上只有一个符号，靠调用点的函数类型决定寄存器布局）
    #[link_name = "objc_msgSend"]
    fn msg0(recv: Id, sel: Sel) -> Id;
    #[link_name = "objc_msgSend"]
    fn msg_id(recv: Id, sel: Sel, a: Id) -> Id;
    #[link_name = "objc_msgSend"]
    fn msg_i(recv: Id, sel: Sel, a: c_long) -> Id;
    #[link_name = "objc_msgSend"]
    fn msg_b(recv: Id, sel: Sel, a: bool) -> Id;
    #[link_name = "objc_msgSend"]
    fn msg_f(recv: Id, sel: Sel, a: f64) -> Id;
    #[link_name = "objc_msgSend"]
    fn msg_id_b(recv: Id, sel: Sel, a: Id, b: bool) -> Id;
    #[link_name = "objc_msgSend"]
    fn msg_id_id(recv: Id, sel: Sel, a: Id, b: Id) -> Id;
    /// NSTimer timerWithTimeInterval:target:selector:userInfo:repeats:
    #[link_name = "objc_msgSend"]
    fn msg_timer(recv: Id, sel: Sel, ti: f64, target: Id, s: Sel, userinfo: Id, repeats: bool) -> Id;
    #[link_name = "objc_msgSend"]
    fn msg_rect_u_u_b(recv: Id, sel: Sel, r: CGRect, a: c_ulong, b: c_ulong, c: bool) -> Id;
    #[link_name = "objc_msgSend"]
    fn msg_ret_ulong(recv: Id, sel: Sel) -> c_ulong;
    #[link_name = "objc_msgSend"]
    fn msg_ret_u16(recv: Id, sel: Sel) -> u16;
    #[link_name = "objc_msgSend"]
    fn msg_ret_bool(recv: Id, sel: Sel) -> bool;
    #[link_name = "objc_msgSend"]
    fn msg_ret_double(recv: Id, sel: Sel) -> f64;
    #[link_name = "objc_msgSend"]
    fn msg_ret_point(recv: Id, sel: Sel) -> CGPoint;
    #[link_name = "objc_msgSend"]
    fn msg_ret_rect(recv: Id, sel: Sel) -> CGRect;
    /// 返回 C 双精度（backingScaleFactor 之类）
    #[link_name = "objc_msgSend"]
    fn msg_ret_f64(recv: Id, sel: Sel) -> f64;
    // 事件队列
    #[link_name = "objc_msgSend"]
    fn msg_next_ev(recv: Id, sel: Sel, mask: c_ulong, date: Id, mode: Id, dequeue: bool) -> Id;
    #[link_name = "objc_msgSend"]
    fn msg_range_range(recv: Id, sel: Sel, a: NSRange, b: NSRange) -> Id;
    #[link_name = "objc_msgSend"]
    fn msg_range(recv: Id, sel: Sel, a: NSRange) -> Id;

    // 运行期造类（NSTextInputClient 需要自定义 NSView 子类）
    fn objc_allocateClassPair(superclass: Id, name: *const c_char, extra: usize) -> Id;
    fn objc_registerClassPair(cls: Id);
    fn class_addMethod(cls: Id, name: Sel, imp: *const c_void, types: *const c_char) -> bool;
    fn sel_getName(s: Sel) -> *const c_char;

    // 消息：发一个不返回的结构体参数、返回 CGRect
    #[link_name = "objc_msgSend"]
    fn msg_cgrect_range_ptr(recv: Id, sel: Sel, a: NSRange, b: *mut NSRange) -> CGRect;
    /// 返回 bool，参数是 SEL（respondsToSelector: 之类）
    #[link_name = "objc_msgSend"]
    fn msg_b_sel(recv: Id, sel: Sel, a: Sel) -> bool;
    /// (id, NSRange, NSRange)，用于 insertText:/setMarkedText:
    #[link_name = "objc_msgSend"]
    fn msg_id_range_range(recv: Id, sel: Sel, a: Id, b: NSRange, c: NSRange) -> Id;
    /// NSEvent keyEventWithType:location:modifierFlags:timestamp:windowNumber:context:characters:charactersIgnoringModifiers:isARepeat:keyCode:
    #[link_name = "objc_msgSend"]
    fn msg_key_event(
        recv: Id,
        sel: Sel,
        etype: c_ulong,
        loc: CGPoint,
        flags: c_ulong,
        ts: f64,
        win_num: c_long,
        ctx: Id,
        chars: Id,
        chars_ignoring: Id,
        repeat: bool,
        keycode: c_ushort,
    ) -> Id;
    /// 只带一个 CGRect 参数、返回 id（initWithFrame:）
    #[link_name = "objc_msgSend"]
    fn msg_rect(recv: Id, sel: Sel, r: CGRect) -> Id;
    /// NSEvent mouseEventWithType:location:modifierFlags:timestamp:windowNumber:context:eventNumber:clickCount:pressure:
    #[link_name = "objc_msgSend"]
    fn msg_mouse_event(
        recv: Id,
        sel: Sel,
        etype: c_ulong,
        loc: CGPoint,
        flags: c_ulong,
        ts: f64,
        win_num: c_long,
        ctx: Id,
        ev_num: c_long,
        click: c_long,
        pressure: f32,
    ) -> Id;
}

fn cls(name: &str) -> Id {
    let c = CString::new(name).unwrap();
    unsafe { objc_getClass(c.as_ptr()) }
}

fn sel(name: &str) -> Sel {
    let c = CString::new(name).unwrap();
    unsafe { sel_registerName(c.as_ptr()) }
}

fn nsstring(s: &str) -> Id {
    let clean = s.replace('\0', "");
    let c = CString::new(clean).unwrap_or_else(|_| CString::new("Prism").unwrap());
    unsafe { msg_id(cls("NSString"), sel("stringWithUTF8String:"), c.as_ptr() as Id) }
}

// ---------- 事件常量（AppKit） ----------
const EV_LEFT_MOUSE_DOWN: c_ulong = 1;
const EV_LEFT_MOUSE_UP: c_ulong = 2;
const EV_MOUSE_MOVED: c_ulong = 5;
const EV_LEFT_MOUSE_DRAGGED: c_ulong = 6;
const EV_KEY_DOWN: c_ulong = 10;
const EV_SCROLL_WHEEL: c_ulong = 22;

const MOD_SHIFT: c_ulong = 1 << 17;
const MOD_CTRL: c_ulong = 1 << 18;
const MOD_ALT: c_ulong = 1 << 19;
const MOD_CMD: c_ulong = 1 << 20;

/// macOS 虚拟键码 → 抽象按键（非字符键）
fn vkey_to_key(code: c_ulong) -> Option<Key> {
    Some(match code {
        36 | 76 => Key::Enter,
        48 => Key::Tab,
        51 => Key::Backspace,
        53 => Key::Esc,
        117 => Key::Delete,
        123 => Key::Left,
        124 => Key::Right,
        125 => Key::Down,
        126 => Key::Up,
        115 => Key::Home,
        119 => Key::End,
        116 => Key::PageUp,
        121 => Key::PageDown,
        _ => return None,
    })
}

/// 把 `Bitmap`（RGBA8）变成 CGImage
unsafe fn bitmap_to_cgimage(bmp: &crate::png::Bitmap) -> Id {
    let len = (bmp.w * bmp.h * 4) as isize;
    let data = CFDataCreate(std::ptr::null_mut(), bmp.data.as_ptr(), len);
    if data.is_null() {
        return std::ptr::null_mut();
    }
    let provider = CGDataProviderCreateWithCFData(data);
    CFRelease(data);
    if provider.is_null() {
        return std::ptr::null_mut();
    }
    let space = CGColorSpaceCreateDeviceRGB();
    // kCGImageAlphaPremultipliedLast = 1
    let img = CGImageCreate(
        bmp.w,
        bmp.h,
        8,
        32,
        bmp.w * 4,
        space,
        1,
        provider,
        std::ptr::null(),
        false,
        0,
    );
    CGColorSpaceRelease(space);
    CGDataProviderRelease(provider);
    img
}

// ------------------------------------------------------------ 输入法（IME）

/// AppKit 回调写、主循环读的输入队列
enum Input {
    /// 上屏的文字
    Text(String),
    /// 组字中的文字（空串 = 取消组字）
    Marked(String),
    /// 命令键（回车、退格、方向…）
    Key { key: Key, ctrl: bool, alt: bool, shift: bool },
    MouseDown(f32, f32),
    MouseUp(f32, f32),
    MouseMove(f32, f32),
    Wheel(f32),
}

static INPUT: std::sync::Mutex<Vec<Input>> = std::sync::Mutex::new(Vec::new());
static MARKED_ON: std::sync::atomic::AtomicBool = std::sync::atomic::AtomicBool::new(false);

fn push_input(i: Input) {
    if let Ok(mut q) = INPUT.lock() {
        q.push(i);
    }
}

fn push_key(key: Key, ctrl: bool, alt: bool, shift: bool) {
    push_input(Input::Key { key, ctrl, alt, shift });
}

unsafe fn nsstr_to_rust(s: Id) -> String {
    if s.is_null() {
        return String::new();
    }
    // 传进来的可能是 NSString，也可能是 NSAttributedString：后者有 -string
    let text = if msg_b_sel(s, sel("respondsToSelector:"), sel("string")) {
        msg0(s, sel("string"))
    } else {
        s
    };
    if text.is_null() {
        return String::new();
    }
    let utf = msg0(text, sel("UTF8String")) as *const c_char;
    if utf.is_null() {
        String::new()
    } else {
        std::ffi::CStr::from_ptr(utf).to_string_lossy().into_owned()
    }
}

// ---- NSTextInputClient 的实现（函数指针直接塞进运行期创建的类） ----

/// 视图的输入上下文（单窗口，全局存一个就够）
static INPUT_CTX: std::sync::atomic::AtomicPtr<c_void> =
    std::sync::atomic::AtomicPtr::new(std::ptr::null_mut());

unsafe extern "C" fn ime_input_context(this: Id, _cmd: Sel) -> Id {
    use std::sync::atomic::Ordering;
    let mut p = INPUT_CTX.load(Ordering::Relaxed);
    if p.is_null() {
        // NSTextInputContext 必须以「实现了 NSTextInputClient 的视图」为 client 新建，
        // NSView 默认实现返回 nil，interpretKeyEvents: 就变成空转
        p = msg_id(
            msg0(cls("NSTextInputContext"), sel("alloc")),
            sel("initWithClient:"),
            this,
        );
        INPUT_CTX.store(p, Ordering::Relaxed);
    }
    p
}

unsafe extern "C" fn ime_key_down(this: Id, _cmd: Sel, ev: Id) {
    let verbose = std::env::var("PRISM_EVENTS").is_ok();
    let flags = msg_ret_ulong(ev, sel("modifierFlags"));
    let ctrl = flags & MOD_CTRL != 0 || flags & MOD_CMD != 0;
    let alt = flags & MOD_ALT != 0;
    let shift = flags & MOD_SHIFT != 0;
    let code = msg_ret_u16(ev, sel("keyCode")) as c_ulong;

    // 带 Cmd/Ctrl/Alt 的组合键（Ctrl+L、Cmd+T、Cmd+←、Cmd+Q…）不吃输入法，
    // 直接按虚拟键码/未修饰字符翻译后带修饰位送进 Session。
    if ctrl || alt {
        let mut sent = false;
        if let Some(k) = vkey_to_key(code) {
            push_key(k, ctrl, alt, shift);
            sent = true;
        } else {
            let chars = nsstr_to_rust(msg0(ev, sel("charactersIgnoringModifiers")));
            for c in chars.chars() {
                let k = match c {
                    '\r' | '\n' => Key::Enter,
                    '\u{7f}' | '\u{8}' => Key::Backspace,
                    '\u{1b}' => Key::Esc,
                    '\t' => Key::Tab,
                    c if !c.is_control() => Key::Char(c.to_ascii_lowercase()),
                    _ => continue,
                };
                push_key(k, ctrl, alt, shift);
                sent = true;
            }
        }
        if verbose {
            eprintln!("[ime] 组合键 keyCode={code} ctrl={ctrl} alt={alt} sent={sent}");
        }
        if sent {
            return;
        }
    }

    let before = INPUT.lock().map(|q| q.len()).unwrap_or(0);
    // 优先走输入法：它会回调 insertText / setMarkedText / doCommandBySelector
    if verbose {
        let ctx = msg0(this, sel("inputContext"));
        eprintln!("[ime] inputContext={:?}", ctx);
    }
    let arr = msg_id(cls("NSArray"), sel("arrayWithObject:"), ev);
    msg_id(this, sel("interpretKeyEvents:"), arr);
    let after = INPUT.lock().map(|q| q.len()).unwrap_or(0);
    if verbose {
        eprintln!("[ime] keyDown：输入法产出 {} 条", after.saturating_sub(before));
    }
    if after > before {
        return;
    }
    // 输入法没接手（未激活、无输入法、纯 ASCII 等）：先看虚拟键码，再按事件自带字符兜底
    if let Some(k) = vkey_to_key(code) {
        push_key(k, ctrl, alt, shift);
        return;
    }
    let chars = nsstr_to_rust(msg0(ev, sel("characters")));
    for c in chars.chars() {
        let k = match c {
            '\r' | '\n' => Key::Enter,
            '\u{7f}' | '\u{8}' => Key::Backspace,
            '\u{1b}' => Key::Esc,
            '\t' => Key::Tab,
            c if !c.is_control() => Key::Char(c),
            _ => continue,
        };
        push_key(k, ctrl, alt, shift);
    }
    if verbose {
        eprintln!("[ime] 兜底灌入字符 {:?}", chars);
    }
}

unsafe extern "C" fn ime_insert_text(_this: Id, _cmd: Sel, text: Id, _range: NSRange) {
    MARKED_ON.store(false, std::sync::atomic::Ordering::Relaxed);
    push_input(Input::Text(nsstr_to_rust(text)));
}

/// 旧式单参 insertText:（部分输入法/旧路径仍用它）
unsafe extern "C" fn ime_insert_text_short(_this: Id, _cmd: Sel, text: Id) {
    MARKED_ON.store(false, std::sync::atomic::Ordering::Relaxed);
    push_input(Input::Text(nsstr_to_rust(text)));
}

unsafe extern "C" fn ime_set_marked(
    _this: Id,
    _cmd: Sel,
    text: Id,
    _sel_range: NSRange,
    _rep_range: NSRange,
) {
    let t = nsstr_to_rust(text);
    MARKED_ON.store(!t.is_empty(), std::sync::atomic::Ordering::Relaxed);
    push_input(Input::Marked(t));
}

unsafe extern "C" fn ime_unmark(_this: Id, _cmd: Sel) {
    MARKED_ON.store(false, std::sync::atomic::Ordering::Relaxed);
    push_input(Input::Marked(String::new()));
}

unsafe extern "C" fn ime_has_marked(_this: Id, _cmd: Sel) -> bool {
    MARKED_ON.load(std::sync::atomic::Ordering::Relaxed)
}

unsafe extern "C" fn ime_marked_range(_this: Id, _cmd: Sel) -> NSRange {
    if MARKED_ON.load(std::sync::atomic::Ordering::Relaxed) {
        NSRange { loc: 0, len: 1 }
    } else {
        NSRange { loc: c_ulong::MAX, len: 0 }
    }
}

unsafe extern "C" fn ime_selected_range(_this: Id, _cmd: Sel) -> NSRange {
    NSRange { loc: c_ulong::MAX, len: 0 }
}

unsafe extern "C" fn ime_valid_attrs(_this: Id, _cmd: Sel) -> Id {
    msg0(cls("NSArray"), sel("array"))
}

unsafe extern "C" fn ime_attributed_sub(
    _this: Id,
    _cmd: Sel,
    _range: NSRange,
    _actual: *mut NSRange,
) -> Id {
    std::ptr::null_mut()
}

unsafe extern "C" fn ime_char_index(_this: Id, _cmd: Sel, _p: CGPoint) -> c_ulong {
    0
}

/// 候选窗锚点：地址栏位置（屏幕坐标）
unsafe extern "C" fn ime_first_rect(
    this: Id,
    _cmd: Sel,
    _range: NSRange,
    _actual: *mut NSRange,
) -> CGRect {
    let win = msg0(this, sel("window"));
    let (wx, wy, ww, wh) = if win.is_null() {
        (0.0, 0.0, 800.0, 600.0)
    } else {
        let f = msg_ret_rect(win, sel("frame"));
        (f.origin.x, f.origin.y, f.size.w, f.size.h)
    };
    // 地址栏在标题栏里：距窗口右侧约 40pt，距顶约 20pt
    CGRect {
        origin: CGPoint { x: wx + (ww - 340.0).max(10.0), y: wy + wh - 34.0 },
        size: CGSize { w: 8.0, h: 20.0 },
    }
}

unsafe extern "C" fn ime_do_command(_this: Id, _cmd: Sel, command: Sel) {
    let name = {
        let p = sel_getName(command);
        if p.is_null() {
            String::new()
        } else {
            std::ffi::CStr::from_ptr(p).to_string_lossy().into_owned()
        }
    };
    let key = match name.as_str() {
        "insertNewline:" | "insertNewlineIgnoringFieldEditor:" => Key::Enter,
        "insertTab:" | "insertTabIgnoringFieldEditor:" => Key::Tab,
        "deleteBackward:" => Key::Backspace,
        "deleteForward:" => Key::Delete,
        "cancelOperation:" => Key::Esc,
        "moveLeft:" | "moveLeftAndModifySelection:" => Key::Left,
        "moveRight:" | "moveRightAndModifySelection:" => Key::Right,
        "moveUp:" | "moveUpAndModifySelection:" => Key::Up,
        "moveDown:" | "moveDownAndModifySelection:" => Key::Down,
        "moveToBeginningOfLine:" | "moveToBeginningOfDocument:" => Key::Home,
        "moveToEndOfLine:" | "moveToEndOfDocument:" => Key::End,
        "scrollPageUp:" => Key::PageUp,
        "scrollPageDown:" => Key::PageDown,
        _ => return,
    };
    push_key(key, false, false, false);
}

/// 把 NSView 收到的鼠标/滚轮事件换算成窗口坐标（原点左上角）后入队。
/// 事件是 AppKit 在主线程正常派发进来的；真正的页面更新在主循环的 tick 里做。
unsafe fn mouse_xy(this: Id, ev: Id) -> (f32, f32) {
    let p = msg_ret_point(ev, sel("locationInWindow"));
    let fr = msg_ret_rect(this, sel("frame"));
    (p.x as f32, (fr.size.h - p.y) as f32)
}

unsafe extern "C" fn view_mouse_down(this: Id, _cmd: Sel, ev: Id) {
    let (x, y) = mouse_xy(this, ev);
    if std::env::var("PRISM_EVENTS").is_ok() { eprintln!("[ev] mouseDown ({x:.0},{y:.0})"); }
    push_input(Input::MouseDown(x, y));
}

unsafe extern "C" fn view_mouse_up(this: Id, _cmd: Sel, ev: Id) {
    let (x, y) = mouse_xy(this, ev);
    if std::env::var("PRISM_EVENTS").is_ok() { eprintln!("[ev] mouseUp ({x:.0},{y:.0})"); }
    push_input(Input::MouseUp(x, y));
}

unsafe extern "C" fn view_mouse_dragged(this: Id, _cmd: Sel, ev: Id) {
    let (x, y) = mouse_xy(this, ev);
    push_input(Input::MouseMove(x, y));
}

unsafe extern "C" fn view_mouse_moved(this: Id, _cmd: Sel, ev: Id) {
    let (x, y) = mouse_xy(this, ev);
    if std::env::var("PRISM_EVENTS").is_ok() { eprintln!("[ev] mouseMoved ({x:.0},{y:.0})"); }
    push_input(Input::MouseMove(x, y));
}

unsafe extern "C" fn view_scroll_wheel(_this: Id, _cmd: Sel, ev: Id) {
    let dy = msg_ret_double(ev, sel("scrollingDeltaY")) as f32;
    let dy = if msg_ret_bool(ev, sel("hasPreciseScrollingDeltas")) { dy * 12.0 } else { dy * 40.0 };
    if std::env::var("PRISM_EVENTS").is_ok() { eprintln!("[ev] scroll {dy:.1}"); }
    push_input(Input::Wheel(-dy));
}

/// 主线程定时器回调期间的运行上下文（单窗口应用，全局存一个）
struct GuiCtx {
    sess: Session,
    layer: Id,
    win: Id,
    view: Id,
    app: Id,
    started: std::time::Instant,
    autoclose_ms: Option<u64>,
    backing_locked: bool,
    frames: u64,
    win_num: c_long,
    sweep_left: usize,
    sweep_i: usize,
    sweep_total: usize,
}

static GUI_CTX: std::sync::atomic::AtomicPtr<GuiCtx> =
    std::sync::atomic::AtomicPtr::new(std::ptr::null_mut());

unsafe fn terminate_app(app: Id) -> ! {
    msg_id(app, sel("terminate:"), std::ptr::null_mut());
    std::process::exit(0);
}

/// 由 NSTimer 在主线程每 8ms 调一次：灌输入 → 看窗口状态 → 该重画就画一帧贴到 layer
unsafe extern "C" fn view_tick(_this: Id, _cmd: Sel, _timer: Id) {
    let p = GUI_CTX.load(std::sync::atomic::Ordering::SeqCst);
    if p.is_null() {
        return;
    }
    let ctx = &mut *p;
    drain_input(&mut ctx.sess);

    let (app, win, view, layer) = (ctx.app, ctx.win, ctx.view, ctx.layer);

    // 窗口被关掉 / 尺寸变了（不装 delegate，直接问窗口要状态）
    if !msg_ret_bool(win, sel("isVisible")) {
        let _ = ctx.sess.handle(Ev::Quit);
    }
    let b = msg_ret_rect(view, sel("frame"));
    ctx.sess.set_size(b.size.w as f32, b.size.h as f32);
    if !ctx.backing_locked {
        let bs = msg_ret_f64(win, sel("backingScaleFactor"));
        if bs >= 1.0 && bs <= 4.0 {
            ctx.sess.set_scale(bs as f32);
        }
    }

    ctx.sess.tick();
    if ctx.sess.quit() {
        terminate_app(app);
    }
    if ctx.sess.needs_render() {
        if let Err(e) = ctx.sess.render() {
            eprintln!("[gui] 渲染失败: {e}");
            terminate_app(app);
        }
        ctx.frames += 1;
        if std::env::var("PRISM_EVENTS").is_ok() {
            eprintln!("[gui] 渲染第 {} 帧", ctx.frames);
        }
        if let Some(bmp) = ctx.sess.canvas() {
            let img = bitmap_to_cgimage(bmp);
            if !img.is_null() {
                msg_id(layer, sel("setContents:"), img);
                CGImageRelease(img);
            }
            if let Ok(path) = std::env::var("PRISM_GUI_DUMP") {
                let bytes = crate::png::encode(bmp);
                let _ = std::fs::write(&path, bytes);
            }
        }
        let t = ctx.sess.title();
        msg_id(win, sel("setTitle:"), nsstring(&t));
    }

    // 合成鼠标横扫：首帧画完后再每隔一个心跳投递一个 mouseMoved，让 :hover 重绘真正跑起来
    if ctx.sweep_left > 0 && ctx.frames > 0 {
        let i = ctx.sweep_i;
        let fr = msg_ret_rect(view, sel("frame"));
        let (vw, vh) = (fr.size.w, fr.size.h);
        let fx = ((i * 37) % 100) as f64 / 100.0;
        let fy = ((i * 53) % 100) as f64 / 100.0;
        let loc = CGPoint { x: 40.0 + fx * (vw - 80.0), y: 40.0 + fy * (vh - 80.0) };
        let ev = msg_mouse_event(
            cls("NSEvent"),
            sel("mouseEventWithType:location:modifierFlags:timestamp:windowNumber:context:eventNumber:clickCount:pressure:"),
            EV_MOUSE_MOVED,
            loc,
            0,
            ctx.started.elapsed().as_secs_f64(),
            ctx.win_num,
            std::ptr::null_mut(),
            i as c_long,
            0,
            0.0,
        );
        if !ev.is_null() {
            msg_id_b(app, sel("postEvent:atStart:"), ev, false);
        }
        ctx.sweep_i += 1;
        ctx.sweep_left -= 1;
        if ctx.sweep_left == 0 && std::env::var("PRISM_EVENTS").is_ok() {
            eprintln!("[gui-sweep] 已投递 {}/{} 个合成 mouseMoved 事件", ctx.sweep_total, ctx.sweep_total);
        }
    }

    // P12：NSAccessibility 桥自测。PRISM_A11Y_MAC_SELFTEST=1 打印两棵树（按下复选框前后）后继续运行；
    // =quit 打印完退出。树是通过 objc 消息从 PrismA11yElement 对象上逐个读回来的（与 VoiceOver 同一批 getter）。
    if let Ok(mode) = std::env::var("PRISM_A11Y_MAC_SELFTEST") {
        use std::sync::atomic::Ordering as O;
        static A11Y_PHASE: std::sync::atomic::AtomicU8 = std::sync::atomic::AtomicU8::new(0);
        let phase = A11Y_PHASE.load(O::SeqCst);
        if phase == 0 && ctx.frames >= 1 {
            ctx.sess.request_repaint();
            A11Y_PHASE.store(1, O::SeqCst);
        } else if phase == 1 && ctx.frames >= 2 {
            println!("[ax] ==== tree (before) ====\n{}", crate::a11y_mac::selftest_dump());
            let _ = std::io::Write::flush(&mut std::io::stdout());
            let pressed = crate::a11y_mac::selftest_press("AXCheckBox");
            println!("[ax] accessibilityPerformPress(AXCheckBox) = {pressed}");
            println!("{}", crate::a11y_mac::ax_api_probe());
            ctx.sess.request_repaint();
            A11Y_PHASE.store(2, O::SeqCst);
        } else if phase == 2 && ctx.frames >= 3 {
            ctx.sess.request_repaint();
            A11Y_PHASE.store(3, O::SeqCst);
        } else if phase == 3 && ctx.frames >= 4 {
            println!("[ax] ==== tree (after press) ====\n{}", crate::a11y_mac::selftest_dump());
            let _ = std::io::Write::flush(&mut std::io::stdout());
            A11Y_PHASE.store(4, O::SeqCst);
            if mode == "quit" {
                terminate_app(ctx.app);
            }
        }
    }

    if let Some(ms) = ctx.autoclose_ms {
        if ctx.started.elapsed().as_millis() as u64 >= ms {
            terminate_app(app);
        }
    }
}

unsafe extern "C" fn view_accepts_first(_this: Id, _cmd: Sel) -> bool {
    true
}

/// 运行期创建 "PrismView"：NSView 子类 + NSTextInputClient
unsafe fn make_view_class() -> Id {
    let name = CString::new("PrismView").unwrap();
    let mut sub = objc_getClass(name.as_ptr());
    if sub.is_null() {
        sub = objc_allocateClassPair(cls("NSView"), name.as_ptr(), 0);
        if sub.is_null() {
            return std::ptr::null_mut();
        }
        let add = |sel_name: &str, f: Imp, types: &str| {
            let c = CString::new(sel_name).unwrap();
            let t = CString::new(types).unwrap();
            class_addMethod(sub, sel_registerName(c.as_ptr()), f, t.as_ptr());
        };
        add("keyDown:", ime_key_down as Imp, "v@:@");
        add("inputContext", ime_input_context as Imp, "@@:");
        add("insertText:replacementRange:", ime_insert_text as Imp, "v@:@{_NSRange=QQ}");
        add("insertText:", ime_insert_text_short as Imp, "v@:@");
        add(
            "setMarkedText:selectedRange:replacementRange:",
            ime_set_marked as Imp,
            "v@:@{_NSRange=QQ}{_NSRange=QQ}",
        );
        add("unmarkText", ime_unmark as Imp, "v@:");
        add("hasMarkedText", ime_has_marked as Imp, "B@:");
        add("markedRange", ime_marked_range as Imp, "{_NSRange=QQ}@:");
        add("selectedRange", ime_selected_range as Imp, "{_NSRange=QQ}@:");
        add("validAttributesForMarkedText", ime_valid_attrs as Imp, "@@:");
        add(
            "attributedSubstringForProposedRange:actualRange:",
            ime_attributed_sub as Imp,
            "@@:{_NSRange=QQ}^{_NSRange=QQ}",
        );
        add("characterIndexForPoint:", ime_char_index as Imp, "Q@:{CGPoint=dd}");
        add(
            "firstRectForCharacterRange:actualRange:",
            ime_first_rect as Imp,
            "{CGRect={CGPoint=dd}{CGSize=dd}}@:{_NSRange=QQ}^{_NSRange=QQ}",
        );
        add("doCommandBySelector:", ime_do_command as Imp, "v@::");
        add("acceptsFirstResponder", view_accepts_first as Imp, "B@:");
        add("mouseDown:", view_mouse_down as Imp, "v@:@");
        add("mouseUp:", view_mouse_up as Imp, "v@:@");
        add("mouseDragged:", view_mouse_dragged as Imp, "v@:@");
        add("mouseMoved:", view_mouse_moved as Imp, "v@:@");
        add("scrollWheel:", view_scroll_wheel as Imp, "v@:@");
        add("tick:", view_tick as Imp, "v@:@");
        objc_registerClassPair(sub);
    }
    sub
}

/// 取走输入队列里攒下的东西灌给 Session
fn drain_input(sess: &mut Session) {
    let items = match INPUT.lock() {
        Ok(mut q) => std::mem::take(&mut *q),
        Err(_) => return,
    };
    let verbose = std::env::var("PRISM_EVENTS").is_ok();
    for it in items {
        if verbose {
            match &it {
                Input::Text(t) => eprintln!("[ime] 入队 Text {t:?}"),
                Input::Marked(t) => eprintln!("[ime] 入队 Marked {t:?}"),
                Input::Key { key, ctrl, alt, shift } => {
                    eprintln!("[ime] 入队 Key {key:?} ctrl={ctrl} alt={alt} shift={shift}")
                }
                Input::MouseDown(x, y) => eprintln!("[ev] 入队 MouseDown ({x:.0},{y:.0})"),
                Input::MouseUp(x, y) => eprintln!("[ev] 入队 MouseUp ({x:.0},{y:.0})"),
                Input::MouseMove(x, y) => eprintln!("[ev] 入队 MouseMove ({x:.0},{y:.0})"),
                Input::Wheel(d) => eprintln!("[ev] 入队 Wheel {d:.1}"),
            }
        }
        match it {
            Input::Text(t) => {
                sess.set_preedit("");
                for c in t.chars() {
                    if c == '\n' || c == '\r' {
                        let _ = sess.handle(Ev::Key { key: Key::Enter, ctrl: false, alt: false, shift: false });
                    } else {
                        let _ = sess.handle(Ev::Key { key: Key::Char(c), ctrl: false, alt: false, shift: false });
                    }
                }
            }
            Input::Marked(t) => sess.set_preedit(&t),
            Input::Key { key, ctrl, alt, shift } => {
                let _ = sess.handle(Ev::Key { key, ctrl, alt, shift });
            }
            Input::MouseDown(x, y) => {
                let _ = sess.handle(Ev::MouseDown(x, y));
            }
            Input::MouseUp(x, y) => {
                let _ = sess.handle(Ev::MouseUp(x, y));
            }
            Input::MouseMove(x, y) => {
                let _ = sess.handle(Ev::MouseMove(x, y));
            }
            Input::Wheel(d) => {
                let _ = sess.handle(Ev::Wheel(d));
            }
        }
    }
}

pub fn run_window(page: Page, target: String, o: &Opts) -> Result<(), String> {
    unsafe {
        let mut sess = Session::new(page, target, o);
        // PRISM_SCALE 显式给定时以它为准，否则跟随窗口的 backingScaleFactor
        let backing_locked = std::env::var("PRISM_SCALE").is_ok();
        let started = std::time::Instant::now();
        let autoclose_ms = std::env::var("PRISM_AUTOCLOSE_MS")
            .ok()
            .and_then(|v| v.parse::<u64>().ok());

        let app = msg0(cls("NSApplication"), sel("sharedApplication"));
        if app.is_null() {
            return Err("拿不到 NSApplication（不在图形会话里？）".into());
        }
        // NSApplicationActivationPolicyRegular = 0
        msg_i(app, sel("setActivationPolicy:"), 0);
        // 走 AppKit 自己的主循环前先把启动阶段走完，窗口才会真正注册到 WindowServer
        msg0(app, sel("finishLaunching"));

        let (cw, ch) = (sess.w as f64, sess.h as f64);
        let style: c_ulong = 1 | 2 | 4 | 8; // titled | closable | miniaturizable | resizable
        let rect = CGRect {
            origin: CGPoint { x: 120.0, y: 120.0 },
            size: CGSize { w: cw, h: ch },
        };
        let win = msg_rect_u_u_b(
            msg0(cls("NSWindow"), sel("alloc")),
            sel("initWithContentRect:styleMask:backing:defer:"),
            rect,
            style,
            2, // NSBackingStoreBuffered
            false,
        );
        if win.is_null() {
            return Err("NSWindow 创建失败".into());
        }
        msg_b(win, sel("setReleasedWhenClosed:"), false);
        msg_id(win, sel("setTitle:"), nsstring(&sess.title()));
        msg_id(win, sel("makeKeyAndOrderFront:"), std::ptr::null_mut());
        msg_b(win, sel("setAcceptsMouseMovedEvents:"), true);
        msg_b(app, sel("activateIgnoringOtherApps:"), true);

        // 内容视图换成运行期创建的 PrismView（NSView 子类 + NSTextInputClient），
        // 这样中文输入法能直接把候选字送进来；画图仍然走 layer.contents。
        let view = {
            let vcls = make_view_class();
            if vcls.is_null() {
                msg0(win, sel("contentView"))
            } else {
                let fr = CGRect {
                    origin: CGPoint { x: 0.0, y: 0.0 },
                    size: CGSize { w: cw, h: ch },
                };
                let v = msg_rect(msg0(vcls, sel("alloc")), sel("initWithFrame:"), fr);
                if !v.is_null() {
                    msg_id(win, sel("setContentView:"), v);
                    msg_b(v, sel("setWantsLayer:"), true);
                    msg_id(win, sel("makeFirstResponder:"), v);
                    v
                } else {
                    msg0(win, sel("contentView"))
                }
            }
        };
        msg_b(view, sel("setWantsLayer:"), true);
        let layer = msg0(view, sel("layer"));
        if layer.is_null() {
            return Err("内容视图没有 layer".into());
        }
        // P12：把 NSAccessibility（VoiceOver）读屏桥挂到内容视图上
        crate::a11y_mac::install(view, win);

        // 输入法链路自测：不依赖真实键盘/输入法，直接调约定的两个回调
        if std::env::var("PRISM_IME_SELFTEST").is_ok() {
            // 先按 Ctrl+L 打开地址栏
            sess.handle(Ev::Key { key: Key::Char('l'), ctrl: true, alt: false, shift: false })?;
            // 组字中（拼音阶段）
            let mark = nsstring("zhongwen");
            msg_id_range_range(
                view,
                sel("setMarkedText:selectedRange:replacementRange:"),
                mark,
                NSRange { loc: 0, len: 8 },
                NSRange { loc: c_ulong::MAX, len: 0 },
            );
            drain_input(&mut sess);
            let _ = sess.render()?;
            if let Ok(path) = std::env::var("PRISM_IME_DUMP_MARKED") {
                if let Some(b) = sess.canvas() {
                    let _ = std::fs::write(&path, crate::png::encode(b));
                }
            }
            // 上屏
            let text = nsstring("中文输入");
            msg_id_range_range(
                view,
                sel("insertText:replacementRange:"),
                text,
                NSRange { loc: c_ulong::MAX, len: 0 },
                NSRange { loc: 0, len: 0 },
            );
            drain_input(&mut sess);
            if let Ok(path) = std::env::var("PRISM_IME_DUMP") {
                sess.render()?;
                if let Some(b) = sess.canvas() {
                    let _ = std::fs::write(&path, crate::png::encode(b));
                }
            }
            eprintln!("[ime] 自测完成：组字 + 上屏都已灌进 Session");
        }

        // 键盘链自测：合成一个 'a' 的 keyDown 事件投进 NSApp 队列，
        // 走完整的 keyDown: → interpretKeyEvents: → insertText: 路径
        if let Ok(spec) = std::env::var("PRISM_IME_KEYTEST") {
            let win_num = msg_i(win, sel("windowNumber"), 0) as c_long;
            // 支持 cmd-l / cmd-t / cmd-w / cmd-q / enter / tab / down / up 等小演练名
            let (sample, mods, keycode): (&str, c_ulong, c_ushort) = match spec.as_str() {
                "cmd-l" => ("l", MOD_CMD, 37),
                "cmd-t" => ("t", MOD_CMD, 17),
                "cmd-w" => ("w", MOD_CMD, 13),
                "cmd-q" => ("q", MOD_CMD, 12),
                "cmd-left" => ("", MOD_CMD, 123),
                "cmd-right" => ("", MOD_CMD, 124),
                "enter" => ("\r", 0, 36),
                "tab" => ("\t", 0, 48),
                "backspace" => ("\u{7f}", 0, 51),
                "esc" => ("\u{1b}", 0, 53),
                "down" => ("", 0, 125),
                "up" => ("", 0, 126),
                _ if spec.len() > 1 => (spec.as_str(), 0, 0),
                _ => ("a", 0, 0),
            };
            let chars = nsstring(sample);
            let ev = msg_key_event(
                cls("NSEvent"),
                sel("keyEventWithType:location:modifierFlags:timestamp:windowNumber:context:characters:charactersIgnoringModifiers:isARepeat:keyCode:"),
                EV_KEY_DOWN,
                CGPoint { x: 10.0, y: 10.0 },
                mods,
                0.0,
                win_num,
                std::ptr::null_mut(),
                chars,
                chars,
                false,
                keycode,
            );
            if ev.is_null() {
                eprintln!("[ime] 合成键盘事件失败");
            } else {
                msg_id_b(app, sel("postEvent:atStart:"), ev, false);
                eprintln!("[ime] 已投递按键事件 {sample:?}");
            }
        }

        // 自测用：PRISM_GUI_SWEEP=<n> 在首帧之后逐个投递合成 mouseMoved 事件，
        // 模拟真实鼠标在页面内容区来回移动，触发 hover 重绘（无外部辅助功能权限也能测）。
        let sweep_total: usize = std::env::var("PRISM_GUI_SWEEP")
            .ok()
            .and_then(|v| v.parse::<usize>().ok())
            .unwrap_or(0);

        // 把 Session 放进全局上下文，交给 NSTimer 在主线程上按 8ms 心跳驱动。
        // 事件循环用 AppKit 自己的 -[NSApplication run]，系统事件（窗口拖动、关闭、
        // 菜单、激活、AppleEvent 等）都由 AppKit 正常处理，主线程始终是响应的。
        let mut ctx = Box::new(GuiCtx {
            sess,
            layer,
            win,
            view,
            app,
            started,
            autoclose_ms,
            backing_locked,
            frames: 0,
            win_num: msg_i(win, sel("windowNumber"), 0) as c_long,
            sweep_left: sweep_total,
            sweep_i: 0,
            sweep_total,
        });
        GUI_CTX.store(&mut *ctx as *mut GuiCtx, std::sync::atomic::Ordering::SeqCst);

        let timer = msg_timer(
            cls("NSTimer"),
            sel("timerWithTimeInterval:target:selector:userInfo:repeats:"),
            0.008,
            view,
            sel("tick:"),
            std::ptr::null_mut(),
            true,
        );
        if timer.is_null() {
            return Err("NSTimer 创建失败".into());
        }
        let rl = msg0(cls("NSRunLoop"), sel("mainRunLoop"));
        // 挂到 common modes：拖窗口/缩放时心跳也不停
        msg_id_id(rl, sel("addTimer:forMode:"), timer, nsstring("kCFRunLoopCommonModes"));

        msg0(app, sel("run"));
        // run 正常只在 terminate: 后返回；走到这说明事件循环被系统停掉了
        let _keep = ctx;
        Ok(())
    }
}
