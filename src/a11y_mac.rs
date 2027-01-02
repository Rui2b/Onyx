//! macOS 读屏桥：NSAccessibility（VoiceOver）。
//!
//! 不引入任何 crate：与 window_mac.rs 一样，只对 AppKit / objc runtime 做一层薄 FFI。
//! 运行期用 `objc_allocateClassPair` 造一个 `PrismA11yElement`（NSObject 子类，带一个
//! `nodeId` 实例变量），每个无障碍节点对应一个元素对象，实现 NSAccessibility 协议里
//! VoiceOver 真正会问的那些方法：
//!   AXRole / AXLabel / AXTitle / AXValue / AXChildren / AXParent / AXWindow /
//!   AXFrame（屏幕坐标，左下原点）/ AXEnabled / AXFocused / AXActions（AXPress）/
//!   accessibilityPerformPress / AXSelectedTextRange（读写）/ AXNumberOfCharacters /
//!   AXSelectedText / setAccessibilityValue:（打字、替换内容）。
//! 内容来自 Onyx 的无障碍树（a11y::tree）+ 布局盒（屏幕矩形）+ 当前聚焦输入框（光标/选区）。
//! 读屏器的操作（按下按钮、改写文本、移动光标）进队列，由 Session 在下一帧写回 DOM；
//! 快照变化时用 NSAccessibilityPostNotification 发 AXValueChanged / AXTitleChanged /
//! AXLayoutChanged / AXFocusedUIElementChanged。
//!
//! 自测：window_mac 里 PRISM_A11Y_MAC_SELFTEST=1 时会在首帧后把元素的
//! accessibilityRole / accessibilityLabel / accessibilityValue / accessibilityFrame /
//! accessibilityChildren 逐个用 objc 消息读回来打印，并真的调一次 accessibilityPerformPress。

#![allow(non_snake_case)]

use crate::a11y::{self, A11yNode, EditOp};
use crate::dom::Doc;
use std::ffi::CString;
use std::os::raw::{c_char, c_long, c_ulong, c_void};
use std::sync::atomic::{AtomicBool, AtomicU8, AtomicUsize, Ordering};
use std::sync::{Mutex, OnceLock};

type Id = *mut c_void;
type Sel = *mut c_void;
type Imp = *const c_void;

#[repr(C)]
#[derive(Clone, Copy, Default)]
pub struct CGPoint {
    pub x: f64,
    pub y: f64,
}
#[repr(C)]
#[derive(Clone, Copy, Default)]
pub struct CGSize {
    pub w: f64,
    pub h: f64,
}
#[repr(C)]
#[derive(Clone, Copy, Default)]
pub struct CGRect {
    pub origin: CGPoint,
    pub size: CGSize,
}
#[repr(C)]
#[derive(Clone, Copy, Default)]
pub struct NSRange {
    pub loc: c_ulong,
    pub len: c_ulong,
}

#[link(name = "AppKit", kind = "framework")]
extern "C" {
    fn NSAccessibilityPostNotification(element: Id, notification: Id);
    static NSAccessibilityValueChangedNotification: Id;
    static NSAccessibilityTitleChangedNotification: Id;
    static NSAccessibilityLayoutChangedNotification: Id;
    static NSAccessibilityFocusedUIElementChangedNotification: Id;
}

#[link(name = "ApplicationServices", kind = "framework")]
extern "C" {
    fn AXIsProcessTrusted() -> bool;
    fn AXUIElementCreateApplication(pid: i32) -> Id;
    fn AXUIElementCopyAttributeValue(el: Id, attr: Id, out: *mut Id) -> i32;
    fn CFRelease(cf: Id);
}

#[link(name = "objc")]
extern "C" {
    fn objc_getClass(name: *const c_char) -> Id;
    fn sel_registerName(name: *const c_char) -> Sel;
    fn objc_allocateClassPair(superclass: Id, name: *const c_char, extra: usize) -> Id;
    fn objc_registerClassPair(cls: Id);
    fn class_addMethod(cls: Id, name: Sel, imp: *const c_void, types: *const c_char) -> bool;
    fn class_addIvar(cls: Id, name: *const c_char, size: usize, alignment: u8, types: *const c_char) -> bool;
    fn class_getInstanceVariable(cls: Id, name: *const c_char) -> *mut c_void;
    fn ivar_getOffset(ivar: *mut c_void) -> isize;

    #[link_name = "objc_msgSend"]
    fn msg0(recv: Id, sel: Sel) -> Id;
    #[link_name = "objc_msgSend"]
    fn msg_id(recv: Id, sel: Sel, a: Id) -> Id;
    #[link_name = "objc_msgSend"]
    fn msg_id_id(recv: Id, sel: Sel, a: Id, b: Id) -> Id;
    #[link_name = "objc_msgSend"]
    fn msg_void_id(recv: Id, sel: Sel, a: Id);
    #[link_name = "objc_msgSend"]
    fn msg_void(recv: Id, sel: Sel);
    #[link_name = "objc_msgSend"]
    fn msg_void_bool(recv: Id, sel: Sel, a: bool);
    #[link_name = "objc_msgSend"]
    fn msg_void_range(recv: Id, sel: Sel, r: NSRange);
    #[link_name = "objc_msgSend"]
    fn msg_ret_bool(recv: Id, sel: Sel) -> bool;
    #[link_name = "objc_msgSend"]
    fn msg_b_sel(recv: Id, sel: Sel, a: Sel) -> bool;
    #[link_name = "objc_msgSend"]
    fn msg_bool_id_id(recv: Id, sel: Sel, a: Id, b: Id) -> bool;
    #[link_name = "objc_msgSend"]
    fn msg_ret_cgrect(recv: Id, sel: Sel) -> CGRect;
    #[link_name = "objc_msgSend"]
    fn msg_cgrect_id(recv: Id, sel: Sel, r: CGRect, a: Id) -> CGRect;
    #[link_name = "objc_msgSend"]
    fn msg_cgrect(recv: Id, sel: Sel, r: CGRect) -> CGRect;
    #[link_name = "objc_msgSend"]
    fn msg_ret_long(recv: Id, sel: Sel) -> c_long;
    #[link_name = "objc_msgSend"]
    fn msg_ret_range(recv: Id, sel: Sel) -> NSRange;
    #[link_name = "objc_msgSend"]
    fn msg_id_bool(recv: Id, sel: Sel, a: bool) -> Id;
    #[link_name = "objc_msgSend"]
    fn msg_id_ulong(recv: Id, sel: Sel, a: c_ulong) -> Id;
    #[link_name = "objc_msgSend"]
    fn msg_id_range(recv: Id, sel: Sel, r: NSRange) -> Id;
    #[link_name = "objc_msgSend"]
    fn msg_id_long(recv: Id, sel: Sel, a: c_long) -> Id;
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
    let c = CString::new(clean).unwrap_or_else(|_| CString::new("").unwrap());
    unsafe { msg_id(cls("NSString"), sel("stringWithUTF8String:"), c.as_ptr() as Id) }
}

fn nsstr_to_rust(obj: Id) -> String {
    if obj.is_null() {
        return String::new();
    }
    unsafe {
        if !msg_b_sel(obj, sel("respondsToSelector:"), sel("UTF8String")) {
            return String::new();
        }
        let utf = msg0(obj, sel("UTF8String")) as *const c_char;
        if utf.is_null() {
            String::new()
        } else {
            std::ffi::CStr::from_ptr(utf).to_string_lossy().into_owned()
        }
    }
}

/// getter 返回的是自动释放对象，必须交给调用方（AppKit 主线程 runloop）的自动释放池，
/// 不能在自己的池里 drain 掉再返回——那样返回的就是已释放对象。
unsafe fn pool_open() -> Id {
    std::ptr::null_mut()
}
unsafe fn pool_close(pool: Id) {
    if !pool.is_null() {
        msg0(pool, sel("drain"));
    }
}
unsafe fn pool_new() -> Id {
    msg0(msg0(cls("NSAutoreleasePool"), sel("alloc")), sel("init"))
}

// ------------------------------------------------------------------ snapshot

#[derive(Clone, Debug, PartialEq)]
enum Val {
    None,
    Str(String),
    Bool(bool),
}

#[derive(Clone)]
struct MacNode {
    role: &'static str,
    label: String,
    value: Val,
    title: String,
    children: Vec<usize>,
    parent: Option<usize>,
    extents: [i32; 4],
    press: bool,
    enabled: bool,
    editable: bool,
    checked: Option<bool>,
    focused: bool,
    caret: i32,
    anchor: Option<i32>,
    len: usize,
    is_doc: bool,
    dom: Option<usize>,
}

fn snap() -> &'static Mutex<Vec<MacNode>> {
    static S: OnceLock<Mutex<Vec<MacNode>>> = OnceLock::new();
    S.get_or_init(|| Mutex::new(Vec::new()))
}

fn snap_node(i: usize) -> Option<MacNode> {
    snap().lock().ok().and_then(|g| g.get(i).cloned())
}

fn snap_len() -> usize {
    snap().lock().map(|g| g.len()).unwrap_or(0)
}

fn elems() -> &'static Mutex<Vec<usize>> {
    static E: OnceLock<Mutex<Vec<usize>>> = OnceLock::new();
    E.get_or_init(|| Mutex::new(Vec::new()))
}

static INSTALLED: AtomicBool = AtomicBool::new(false);
static VIEW: AtomicUsize = AtomicUsize::new(0);
static WIN: AtomicUsize = AtomicUsize::new(0);
static VIEW_H: OnceLock<Mutex<f64>> = OnceLock::new();
static PENDING_ACTS: OnceLock<Mutex<Vec<usize>>> = OnceLock::new();
static PENDING_EDITS: OnceLock<Mutex<Vec<(usize, EditOp)>>> = OnceLock::new();

fn pending_acts() -> &'static Mutex<Vec<usize>> {
    PENDING_ACTS.get_or_init(|| Mutex::new(Vec::new()))
}
fn pending_edits() -> &'static Mutex<Vec<(usize, EditOp)>> {
    PENDING_EDITS.get_or_init(|| Mutex::new(Vec::new()))
}

/// VoiceOver 按下控件（AXPress）排队，Session 下一帧激活对应 DOM 节点。
pub fn drain_actions() -> Vec<usize> {
    pending_acts().lock().map(|mut g| std::mem::take(&mut *g)).unwrap_or_default()
}

/// VoiceOver 改写文本 / 移动光标 / 聚焦排队，Session 下一帧写回 DOM。
pub fn drain_edits() -> Vec<(usize, EditOp)> {
    pending_edits().lock().map(|mut g| std::mem::take(&mut *g)).unwrap_or_default()
}

pub fn has_pending() -> bool {
    if pending_acts().lock().map(|g| !g.is_empty()).unwrap_or(false) {
        return true;
    }
    pending_edits().lock().map(|g| !g.is_empty()).unwrap_or(false)
}

/// 发布快照时附带的界面上下文（与 Linux 桥一致）。
#[derive(Default)]
pub struct Extras<'a> {
    pub root: Option<&'a crate::layout::LayoutBox>,
    pub scroll: f32,
    pub view: (f32, f32),
    pub field: Option<(usize, i32, Option<i32>)>,
}

fn ax_role(role: &str) -> (&'static str, bool) {
    match role {
        "heading" => ("AXHeading", false),
        "paragraph" => ("AXStaticText", false),
        "link" => ("AXLink", true),
        "button" => ("AXButton", true),
        "textbox" => ("AXTextField", true),
        "searchbox" => ("AXSearchField", true),
        "checkbox" => ("AXCheckBox", true),
        "radio" => ("AXRadioButton", true),
        "slider" => ("AXSlider", true),
        "combobox" => ("AXPopUpButton", true),
        "spinbutton" => ("AXIncrementor", true),
        "listbox" => ("AXList", true),
        "menu" => ("AXMenu", false),
        "menuitem" => ("AXMenuItem", true),
        "menubar" => ("AXMenuBar", false),
        "tab" => ("AXRadioButton", true),
        "tablist" => ("AXTabGroup", false),
        "toolbar" => ("AXToolbar", false),
        "status" => ("AXStaticText", false),
        "separator" => ("AXSplitter", false),
        "progressbar" => ("AXProgressIndicator", false),
        "list" => ("AXList", false),
        "listitem" => ("AXGroup", false),
        "table" => ("AXTable", false),
        "row" => ("AXRow", false),
        "cell" => ("AXCell", false),
        "columnheader" | "rowheader" => ("AXCell", false),
        "img" | "image" | "canvas" | "video" => ("AXImage", false),
        "dialog" | "alertdialog" | "alert" => ("AXGroup", false),
        "document" => ("AXWebArea", false),
        _ => ("AXGroup", false),
    }
}

fn collect_rects(
    b: &crate::layout::LayoutBox,
    map: &mut std::collections::HashMap<usize, [i32; 4]>,
    off_y: f32,
    scroll: f32,
) {
    if let Some(n) = b.node {
        let r = b.border_box();
        map.entry(n).or_insert([
            r.x.round() as i32,
            (off_y + r.y - scroll).round() as i32,
            r.w.round().max(0.0) as i32,
            r.h.round().max(0.0) as i32,
        ]);
    }
    for f in &b.children {
        match f {
            crate::layout::Flow::Box(c) => collect_rects(c, map, off_y, scroll),
            crate::layout::Flow::Line(l) => {
                for run in &l.runs {
                    if let crate::layout::RunKind::Atomic(a) = &run.kind {
                        collect_rects(&a.borrow(), map, off_y, scroll);
                    }
                }
            }
            _ => {}
        }
    }
}

fn node_value(n: &A11yNode, role: &str) -> Val {
    match role {
        "textbox" | "searchbox" | "spinbutton" | "slider" | "combobox" => Val::Str(n.value.clone()),
        "checkbox" | "radio" => Val::Bool(n.checked.unwrap_or(false)),
        "heading" | "paragraph" | "listitem" | "cell" | "columnheader" | "rowheader" | "static" => {
            Val::Str(if n.value.is_empty() { n.name.clone() } else { n.value.clone() })
        }
        "link" | "button" => Val::Str(n.name.clone()),
        _ => Val::None,
    }
}

fn flatten(
    n: &A11yNode,
    parent: Option<usize>,
    out: &mut Vec<MacNode>,
    ex: &Extras,
    rects: &std::collections::HashMap<usize, [i32; 4]>,
) -> usize {
    let id = out.len();
    let (role, press) = ax_role(&n.role);
    let editable = matches!(n.role.as_str(), "textbox" | "searchbox" | "spinbutton") && !n.disabled;
    let text = if !n.value.is_empty() { n.value.clone() } else { n.name.clone() };
    // 可编辑控件：字符数按值算（空输入框就是 0，不能把标签名当内容）
    let len = if editable { n.value.chars().count() } else { text.chars().count() };
    let mut focused = false;
    let mut caret = 0i32;
    let mut anchor = None;
    if let Some((fd, c, a)) = ex.field {
        if fd == n.node {
            focused = true;
            caret = c.clamp(0, len as i32);
            anchor = a.map(|x| x.clamp(0, len as i32));
        }
    }
    out.push(MacNode {
        role,
        label: n.name.clone(),
        value: node_value(n, &n.role),
        title: String::new(),
        children: Vec::new(),
        parent,
        extents: rects.get(&n.node).copied().unwrap_or([0, 0, 0, 0]),
        press,
        enabled: !n.disabled,
        editable,
        checked: n.checked,
        focused,
        caret,
        anchor,
        len,
        is_doc: false,
        dom: Some(n.node),
    });
    let mut kids = Vec::new();
    for c in &n.children {
        kids.push(flatten(c, Some(id), out, ex, rects));
    }
    out[id].children = kids;
    id
}

fn build(doc: &Doc, ex: &Extras) -> Vec<MacNode> {
    let mut out: Vec<MacNode> = Vec::new();
    let mut rects: std::collections::HashMap<usize, [i32; 4]> = std::collections::HashMap::new();
    if let Some(root) = ex.root {
        collect_rects(root, &mut rects, crate::session::TAB_H, ex.scroll);
    }
    let (vw, vh) = if ex.view.0 > 0.0 && ex.view.1 > 0.0 {
        (ex.view.0 as i32, ex.view.1 as i32)
    } else {
        (0, 0)
    };
    let tab_h = crate::session::TAB_H as i32;
    // 0 = 应用根（不对 VoiceOver 暴露，窗口视图直接挂 1）
    out.push(MacNode {
        role: "AXGroup",
        label: "Prism".into(),
        value: Val::None,
        title: String::new(),
        children: vec![1],
        parent: None,
        extents: [0, 0, vw, vh],
        press: false,
        enabled: true,
        editable: false,
        checked: None,
        focused: false,
        caret: 0,
        anchor: None,
        len: 0,
        is_doc: false,
        dom: None,
    });
    let title = doc.find_tag("title").map(|t| a11y::deep_text(doc, t)).unwrap_or_default();
    // 1 = 页面（AXWebArea）
    out.push(MacNode {
        role: "AXWebArea",
        label: title.clone(),
        value: Val::None,
        title: title.clone(),
        children: Vec::new(),
        parent: Some(0),
        extents: [0, tab_h, vw, (vh - tab_h).max(0)],
        press: false,
        enabled: true,
        editable: false,
        checked: None,
        focused: false,
        caret: 0,
        anchor: None,
        len: 0,
        is_doc: true,
        dom: None,
    });
    let tree = a11y::tree(doc);
    let mut kids = Vec::new();
    for c in &tree.children {
        kids.push(flatten(c, Some(1), &mut out, ex, &rects));
    }
    out[1].children = kids;
    out
}

// ------------------------------------------------------------------ ObjC class

static IVAR_OFF: AtomicUsize = AtomicUsize::new(usize::MAX);

unsafe fn elem_class() -> Id {
    let name = CString::new("PrismA11yElement").unwrap();
    let existing = objc_getClass(name.as_ptr());
    if !existing.is_null() {
        return existing;
    }
    let sub = objc_allocateClassPair(cls("NSObject"), name.as_ptr(), 0);
    if sub.is_null() {
        return std::ptr::null_mut();
    }
    let iv = CString::new("nodeId").unwrap();
    class_addIvar(sub, iv.as_ptr(), std::mem::size_of::<usize>(), 3, b"Q\0".as_ptr() as *const c_char);
    let ivar = class_getInstanceVariable(sub, iv.as_ptr());
    if !ivar.is_null() {
        IVAR_OFF.store(ivar_getOffset(ivar) as usize, Ordering::SeqCst);
    }
    let add = |sel_name: &str, f: Imp, types: &str| {
        let c = CString::new(sel_name).unwrap();
        let t = CString::new(types).unwrap();
        class_addMethod(sub, sel_registerName(c.as_ptr()), f, t.as_ptr());
    };
    add("isAccessibilityElement", el_is_element as Imp, "B@:");
    add("accessibilityRole", el_role as Imp, "@@:");
    add("accessibilityLabel", el_label as Imp, "@@:");
    add("accessibilityTitle", el_title as Imp, "@@:");
    add("accessibilityValue", el_value as Imp, "@@:");
    add("accessibilityChildren", el_children as Imp, "@@:");
    add("accessibilityParent", el_parent as Imp, "@@:");
    add("accessibilityWindow", el_window as Imp, "@@:");
    add("accessibilityFrame", el_frame as Imp, "{CGRect={CGPoint=dd}{CGSize=dd}}@:");
    add("accessibilityActionNames", el_action_names as Imp, "@@:");
    add("accessibilityPerformPress", el_perform_press as Imp, "B@:");
    add("accessibilityEnabled", el_enabled as Imp, "@@:");
    add("accessibilityFocused", el_focused as Imp, "@@:");
    add("setAccessibilityFocused:", el_set_focused as Imp, "v@:B");
    add("accessibilitySelectedTextRange", el_sel_range as Imp, "{_NSRange=QQ}@:");
    add("setAccessibilitySelectedTextRange:", el_set_sel_range as Imp, "v@:{_NSRange=QQ}");
    add("accessibilityNumberOfCharacters", el_num_chars as Imp, "q@:");
    add("accessibilitySelectedText", el_selected_text as Imp, "@@:");
    add("setAccessibilityValue:", el_set_value as Imp, "v@:@");
    objc_registerClassPair(sub);
    sub
}

unsafe fn elem_id(this: Id) -> Option<usize> {
    let off = IVAR_OFF.load(Ordering::SeqCst);
    if off == usize::MAX || this.is_null() {
        return None;
    }
    let p = (this as *const u8).add(off) as *const usize;
    Some(*p)
}

fn elem(i: usize) -> Id {
    let mut g = match elems().lock() {
        Ok(g) => g,
        Err(_) => return std::ptr::null_mut(),
    };
    if i < g.len() && g[i] != 0 {
        return g[i] as Id;
    }
    unsafe {
        let c = elem_class();
        if c.is_null() {
            return std::ptr::null_mut();
        }
        let e = msg0(msg0(c, sel("alloc")), sel("init"));
        if e.is_null() {
            return std::ptr::null_mut();
        }
        let off = IVAR_OFF.load(Ordering::SeqCst);
        if off != usize::MAX {
            let p = (e as *mut u8).add(off) as *mut usize;
            p.write(i);
        }
        if g.len() <= i {
            g.resize(i + 1, 0);
        }
        g[i] = e as usize;
        e
    }
}

fn view_ptr() -> Id {
    VIEW.load(Ordering::SeqCst) as Id
}

fn win_ptr() -> Id {
    WIN.load(Ordering::SeqCst) as Id
}

/// 窗口内坐标（top-left）→ Cocoa 屏幕坐标（bottom-left）
fn to_screen(e: [i32; 4]) -> CGRect {
    let vh = VIEW_H.get_or_init(|| Mutex::new(0.0)).lock().map(|g| *g).unwrap_or(0.0);
    let x = e[0] as f64;
    let y_top = e[1] as f64;
    let w = e[2] as f64;
    let h = e[3] as f64;
    let in_view = CGRect {
        origin: CGPoint { x, y: vh - (y_top + h) },
        size: CGSize { w, h },
    };
    unsafe {
        let win = win_ptr();
        let view = view_ptr();
        if win.is_null() || view.is_null() {
            return in_view;
        }
        let in_win = msg_cgrect_id(view, sel("convertRect:toView:"), in_view, std::ptr::null_mut());
        msg_cgrect(win, sel("convertRectToScreen:"), in_win)
    }
}

// ---- 属性 getter ----

unsafe extern "C" fn el_is_element(this: Id, _c: Sel) -> bool {
    elem_id(this).map(|i| i < snap_len()).unwrap_or(false)
}

unsafe extern "C" fn el_role(this: Id, _c: Sel) -> Id {
    let pool = pool_open();
    let r = match elem_id(this).and_then(snap_node) {
        Some(n) => nsstring(n.role),
        None => std::ptr::null_mut(),
    };
    pool_close(pool);
    r
}

unsafe extern "C" fn el_label(this: Id, _c: Sel) -> Id {
    let pool = pool_open();
    let r = match elem_id(this).and_then(snap_node) {
        Some(n) if !n.label.is_empty() => nsstring(&n.label),
        _ => std::ptr::null_mut(),
    };
    pool_close(pool);
    r
}

unsafe extern "C" fn el_title(this: Id, _c: Sel) -> Id {
    let pool = pool_open();
    let r = match elem_id(this).and_then(snap_node) {
        Some(n) if n.is_doc && !n.title.is_empty() => nsstring(&n.title),
        _ => std::ptr::null_mut(),
    };
    pool_close(pool);
    r
}

unsafe extern "C" fn el_value(this: Id, _c: Sel) -> Id {
    let pool = pool_open();
    let r = match elem_id(this).and_then(snap_node).map(|n| n.value) {
        Some(Val::Str(s)) => nsstring(&s),
        Some(Val::Bool(b)) => msg_id_bool(cls("NSNumber"), sel("numberWithBool:"), b),
        _ => std::ptr::null_mut(),
    };
    pool_close(pool);
    r
}

unsafe extern "C" fn el_children(this: Id, _c: Sel) -> Id {
    let pool = pool_open();
    let arr = msg0(cls("NSMutableArray"), sel("array"));
    if let Some(n) = elem_id(this).and_then(snap_node) {
        for c in &n.children {
            let e = elem(*c);
            if !e.is_null() {
                msg_void_id(arr, sel("addObject:"), e);
            }
        }
    }
    pool_close(pool);
    arr
}

unsafe extern "C" fn el_parent(this: Id, _c: Sel) -> Id {
    match elem_id(this).and_then(snap_node) {
        Some(n) => match n.parent {
            Some(0) | None => std::ptr::null_mut(),
            Some(p) => elem(p),
        },
        None => std::ptr::null_mut(),
    }
}

unsafe extern "C" fn el_window(_this: Id, _c: Sel) -> Id {
    win_ptr()
}

unsafe extern "C" fn el_frame(this: Id, _c: Sel) -> CGRect {
    match elem_id(this).and_then(snap_node) {
        Some(n) => to_screen(n.extents),
        None => CGRect::default(),
    }
}

unsafe extern "C" fn el_action_names(this: Id, _c: Sel) -> Id {
    let pool = pool_open();
    let r = match elem_id(this).and_then(snap_node) {
        Some(n) if n.press => msg_id(cls("NSArray"), sel("arrayWithObject:"), nsstring("AXPress")),
        _ => msg0(cls("NSArray"), sel("array")),
    };
    pool_close(pool);
    r
}

unsafe extern "C" fn el_enabled(this: Id, _c: Sel) -> Id {
    let pool = pool_open();
    let on = elem_id(this).and_then(snap_node).map(|n| n.enabled).unwrap_or(false);
    let r = msg_id_bool(cls("NSNumber"), sel("numberWithBool:"), on);
    pool_close(pool);
    r
}

unsafe extern "C" fn el_focused(this: Id, _c: Sel) -> Id {
    let pool = pool_open();
    let on = elem_id(this).and_then(snap_node).map(|n| n.focused).unwrap_or(false);
    let r = msg_id_bool(cls("NSNumber"), sel("numberWithBool:"), on);
    pool_close(pool);
    r
}

unsafe extern "C" fn el_num_chars(this: Id, _c: Sel) -> c_long {
    elem_id(this).and_then(snap_node).map(|n| n.len as c_long).unwrap_or(0)
}

fn sel_bounds(n: &MacNode) -> (usize, usize) {
    let caret = n.caret.max(0) as usize;
    match n.anchor {
        Some(a) => {
            let a = a.max(0) as usize;
            (a.min(caret), a.max(caret))
        }
        None => (caret, caret),
    }
}

unsafe extern "C" fn el_sel_range(this: Id, _c: Sel) -> NSRange {
    match elem_id(this).and_then(snap_node) {
        Some(n) if n.editable => {
            let (s, e) = sel_bounds(&n);
            NSRange { loc: s as c_ulong, len: (e - s) as c_ulong }
        }
        _ => NSRange { loc: 0, len: 0 },
    }
}

unsafe extern "C" fn el_selected_text(this: Id, _c: Sel) -> Id {
    let pool = pool_open();
    let r = match elem_id(this).and_then(snap_node) {
        Some(n) if n.editable => {
            let txt = match &n.value {
                Val::Str(s) => s.clone(),
                _ => String::new(),
            };
            let (s, e) = sel_bounds(&n);
            let part: String = txt.chars().skip(s).take(e.saturating_sub(s)).collect();
            nsstring(&part)
        }
        _ => std::ptr::null_mut(),
    };
    pool_close(pool);
    r
}

// ---- 动作 / 写属性 ----

unsafe extern "C" fn el_perform_press(this: Id, _c: Sel) -> bool {
    match elem_id(this).and_then(snap_node) {
        Some(n) if n.press => {
            if let Some(d) = n.dom {
                if let Ok(mut q) = pending_acts().lock() {
                    q.push(d);
                }
                return true;
            }
            false
        }
        _ => false,
    }
}

unsafe extern "C" fn el_set_focused(this: Id, _c: Sel, on: bool) {
    if !on {
        return;
    }
    if let Some(n) = elem_id(this).and_then(snap_node) {
        if let Some(d) = n.dom {
            if let Ok(mut q) = pending_edits().lock() {
                q.push((d, EditOp::GrabFocus));
            }
        }
    }
}

unsafe extern "C" fn el_set_sel_range(this: Id, _c: Sel, r: NSRange) {
    if let Some(n) = elem_id(this).and_then(snap_node) {
        if !n.editable {
            return;
        }
        if let Some(d) = n.dom {
            let start = r.loc as usize;
            let end = start.saturating_add(r.len as usize);
            let op = if r.len == 0 { EditOp::SetCaret(start) } else { EditOp::SetSelection(start, end) };
            if let Ok(mut q) = pending_edits().lock() {
                q.push((d, op));
            }
        }
    }
}

unsafe extern "C" fn el_set_value(this: Id, _c: Sel, value: Id) {
    let Some(n) = elem_id(this).and_then(snap_node) else { return };
    if !n.editable {
        return;
    }
    let Some(d) = n.dom else { return };
    let s = nsstr_to_rust(value);
    if let Ok(mut q) = pending_edits().lock() {
        q.push((d, EditOp::SetText(s)));
    }
}

// ------------------------------------------------------------------ install / publish / events

/// 把无障碍树挂到窗口内容视图上。只能在主线程（AppKit 主线程）调用。
pub fn install(view: Id, win: Id) {
    if INSTALLED.swap(true, Ordering::SeqCst) {
        return;
    }
    VIEW.store(view as usize, Ordering::SeqCst);
    WIN.store(win as usize, Ordering::SeqCst);
    unsafe {
        if elem_class().is_null() {
            return;
        }
        msg_void_bool(view, sel("setAccessibilityElement:"), true);
        msg_void_id(view, sel("setAccessibilityRole:"), nsstring("AXGroup"));
        msg_void_id(view, sel("setAccessibilityLabel:"), nsstring("Prism"));
    }
}

pub fn is_installed() -> bool {
    INSTALLED.load(Ordering::SeqCst)
}

/// 每帧渲染开头调用（主线程）：更新快照，给视图重设子元素，并发出变化通知。
pub fn publish_with(doc: &Doc, ex: &Extras) {
    if !INSTALLED.load(Ordering::SeqCst) {
        return;
    }
    if let Ok(mut h) = VIEW_H.get_or_init(|| Mutex::new(0.0)).lock() {
        *h = ex.view.1 as f64;
    }
    let new = build(doc, ex);
    let old: Vec<MacNode> = match snap().lock() {
        Ok(mut g) => std::mem::replace(&mut *g, new.clone()),
        Err(_) => return,
    };
    unsafe {
        let view = view_ptr();
        if !view.is_null() {
            let arr = msg_id(cls("NSArray"), sel("arrayWithObject:"), elem(1));
            msg_void_id(view, sel("setAccessibilityChildren:"), arr);
        }
        emit_notifications(&old, &new);
    }
}

unsafe fn post(i: usize, notif: Id) {
    let e = elem(i);
    if !e.is_null() && !notif.is_null() {
        NSAccessibilityPostNotification(e, notif);
    }
}

unsafe fn emit_notifications(old: &[MacNode], new: &[MacNode]) {
    if old.is_empty() {
        return;
    }
    let n = old.len().min(new.len());
    for i in 0..n {
        let (o, w) = (&old[i], &new[i]);
        if o.value != w.value {
            post(i, NSAccessibilityValueChangedNotification);
        }
        if o.label != w.label || (w.is_doc && o.title != w.title) {
            post(i, NSAccessibilityTitleChangedNotification);
        }
        if o.children.len() != w.children.len() {
            post(i, NSAccessibilityLayoutChangedNotification);
        }
        if !o.focused && w.focused {
            post(i, NSAccessibilityFocusedUIElementChangedNotification);
        }
    }
    if new.len() != old.len() {
        post(1, NSAccessibilityLayoutChangedNotification);
    }
}

// ------------------------------------------------------------------ selftest

/// 用 objc 消息把整棵无障碍树从元素对象里读回来（走 VoiceOver 会走的同一批 getter）。
pub fn selftest_dump() -> String {
    let mut out = String::new();
    unsafe {
        if elem_class().is_null() || snap_len() == 0 {
            return "[ax] 快照为空（还没有渲染过？）".into();
        }
        dump_node(1, 0, &mut out);
    }
    out
}

unsafe fn dump_node(i: usize, depth: usize, out: &mut String) {
    let e = elem(i);
    if e.is_null() {
        return;
    }
    let pool = pool_new();
    let role = nsstr_to_rust(msg0(e, sel("accessibilityRole")));
    let label = nsstr_to_rust(msg0(e, sel("accessibilityLabel")));
    let mut value = String::new();
    let v = msg0(e, sel("accessibilityValue"));
    if !v.is_null() {
        if msg_b_sel(v, sel("respondsToSelector:"), sel("UTF8String")) {
            value = format!("{:?}", nsstr_to_rust(v));
        } else {
            value = format!("{}(bool)", msg_ret_bool(v, sel("boolValue")));
        }
    }
    let f = msg_ret_cgrect(e, sel("accessibilityFrame"));
    let actions = msg0(e, sel("accessibilityActionNames"));
    let na = if actions.is_null() { 0 } else { msg_ret_long(actions, sel("count")) };
    let kids = msg0(e, sel("accessibilityChildren"));
    let nk = if kids.is_null() { 0 } else { msg_ret_long(kids, sel("count")) };
    let is_el = msg_ret_bool(e, sel("isAccessibilityElement"));
    let enabled = msg_ret_bool(msg0(e, sel("accessibilityEnabled")), sel("boolValue"));
    out.push_str(&format!(
        "[ax] {}{} \"{}\" value={} frame=({:.0},{:.0},{:.0},{:.0}) element={} enabled={} actions={} kids={}\n",
        "  ".repeat(depth),
        role,
        label,
        if value.is_empty() { "-".into() } else { value },
        f.origin.x,
        f.origin.y,
        f.size.w,
        f.size.h,
        is_el,
        enabled,
        if na > 0 { "AXPress" } else { "-" },
        nk
    ));
    // 记录带选区的输入框状态
    if role == "AXTextField" || role == "AXSearchField" || role == "AXTextArea" {
        let r = msg_ret_range(e, sel("accessibilitySelectedTextRange"));
        let n = msg_ret_long(e, sel("accessibilityNumberOfCharacters"));
        out.push_str(&format!(
            "{}  [edit] chars={} selected=({},{})\n",
            "  ".repeat(depth),
            n,
            r.loc,
            r.len
        ));
    }
    // 递归：按快照的 children 下标走（与 accessibilityChildren 返回的是同一批对象）
    let kids_snapshot: Vec<usize> = snap_node(i).map(|n| n.children).unwrap_or_default();
    pool_close(pool);
    for c in kids_snapshot {
        dump_node(c, depth + 1, out);
    }
}

/// 找第一个指定 AX 角色的元素，调用它的 accessibilityPerformPress，返回结果。
pub fn selftest_press(role_name: &str) -> bool {
    let nodes = snap().lock().map(|g| g.clone()).unwrap_or_default();
    for (i, n) in nodes.iter().enumerate() {
        if n.role == role_name && n.press {
            unsafe {
                let e = elem(i);
                if e.is_null() {
                    return false;
                }
                return msg_ret_bool(e, sel("accessibilityPerformPress"));
            }
        }
    }
    false
}

/// 探测系统 AXUIElement 通道：本进程是否被授予「辅助功能」权限、能否通过 AXAPI 读到自己窗口。
pub fn ax_api_probe() -> String {
    unsafe {
        let trusted = AXIsProcessTrusted();
        if !trusted {
            return "[ax] AXIsProcessTrusted=false（终端没被授予辅助功能权限，AXAPI 客户端通道跳过；元素方法由自测直接调用）".into();
        }
        let app = AXUIElementCreateApplication(std::process::id() as i32);
        if app.is_null() {
            return "[ax] AXUIElementCreateApplication=null".into();
        }
        let attr = nsstring("AXWindows");
        let mut val: Id = std::ptr::null_mut();
        let err = AXUIElementCopyAttributeValue(app, attr, &mut val);
        let mut desc = format!("[ax] AXIsProcessTrusted=true AXWindows err={err}");
        if err == 0 && !val.is_null() {
            let n = msg_ret_long(val, sel("count"));
            desc.push_str(&format!(" count={n}"));
            CFRelease(val);
        }
        CFRelease(app);
        desc
    }
}

static _PHASE: AtomicU8 = AtomicU8::new(0);

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn mac_ax_roles_and_selection() {
        assert_eq!(ax_role("heading"), ("AXHeading", false));
        assert_eq!(ax_role("button"), ("AXButton", true));
        assert_eq!(ax_role("link"), ("AXLink", true));
        assert_eq!(ax_role("textbox").0, "AXTextField");
        assert!(ax_role("textbox").1);
        assert_eq!(ax_role("checkbox").0, "AXCheckBox");
        assert_eq!(ax_role("no-such-role").0, "AXGroup");
        let n = MacNode {
            role: "AXTextField",
            label: "Q".into(),
            value: Val::Str(String::new()),
            title: String::new(),
            children: vec![],
            parent: None,
            extents: [0; 4],
            press: true,
            enabled: true,
            editable: true,
            checked: None,
            focused: true,
            caret: 3,
            anchor: Some(1),
            len: 0,
            is_doc: false,
            dom: Some(1),
        };
        assert_eq!(sel_bounds(&n), (1, 3));
        let mut n2 = n.clone();
        n2.anchor = None;
        assert_eq!(sel_bounds(&n2), (3, 3));
        assert_eq!(Val::Bool(false), Val::Bool(false));
        assert!(Val::Bool(true) != Val::Bool(false));
    }
}
