//! Linux 平台无障碍桥：AT-SPI2（org.a11y.atspi.Accessible + Properties + Introspectable）。
//!
//! 通过运行时 dlopen("libdbus-1.so.3") 调用系统 libdbus，不引入任何编译期依赖；
//! 连接无障碍总线（AT_SPI_BUS_ADDRESS，或向会话总线上的 org.a11y.Bus 询问
//! GetAddress，最后退回 DBUS_SESSION_BUS_ADDRESS），把 Onyx 的无障碍树发布为
//! /org/a11y/atspi/accessible/root 与 /org/a11y/atspi/accessible/<id>，
//! 并向 org.a11y.atspi.Registry 的 /org/a11y/atspi/accessible/root 调用
//! org.a11y.atspi.Socket.Embed 注册自己。
//!
//! 已实现：子节点枚举（GetChildAtIndex / GetChildren / Children 属性）、父节点、
//! 名称、描述、角色（GetRole / GetRoleName / GetLocalizedRoleName）、状态位
//! （GetState：enabled/visible/showing/focusable/selectable/checked/expanded/editable）、
//! Interfaces、GetAttributes、Properties.Get/GetAll/Set、Introspect；
//! Action（DoAction 激活控件）；Component（布局盒换算的屏幕矩形、Contains /
//! GetAccessibleAtPoint 命中测试、GrabFocus）；Text（只读文本 + 选区/光标，
//! GetSelection/SetSelection/AddSelection/RemoveSelection/GetRangeExtents）；
//! EditableText（SetTextContents/InsertText/DeleteText，经会话层写回 DOM 并触发 input 事件）；
//! 事件信号（Name/Description/State/Children/Text/TextCaretMoved/TextSelectionChanged，
//! 发布新快照时与上一份比对后发到无障碍总线）。
//! 未实现（如实说明）：CopyText/CutText/PasteText（不接管系统剪贴板）；表格/多选等更细的接口。

use std::ffi::{CStr, CString, c_char, c_int, c_void};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex, OnceLock};

use crate::a11y::{self, A11yNode};
use crate::dom::Doc;

const DBUS_TYPE_ARRAY: c_int = b'a' as c_int;
const DBUS_TYPE_STRUCT: c_int = b'r' as c_int;
const DBUS_TYPE_STRING: c_int = b's' as c_int;
const DBUS_TYPE_OBJECT_PATH: c_int = b'o' as c_int;
const DBUS_TYPE_UINT32: c_int = b'u' as c_int;
const DBUS_TYPE_VARIANT: c_int = b'v' as c_int;
const DBUS_TYPE_INT32: c_int = b'i' as c_int;

const DBUS_BUS_SESSION: c_int = 0;
const DBUS_HANDLER_RESULT_HANDLED: c_int = 0;

#[repr(C)]
struct DbError {
    _pad: [u64; 8],
}

impl DbError {
    fn new() -> Self {
        DbError { _pad: [0; 8] }
    }
}

#[repr(C)]
struct MessageIter {
    _pad: [u64; 12],
}

impl MessageIter {
    fn new() -> Self {
        MessageIter { _pad: [0; 12] }
    }
}

#[repr(C)]
struct ObjectPathVTable {
    unregister_function: Option<extern "C" fn(*mut c_void, *mut c_void)>,
    message_function: Option<extern "C" fn(*mut c_void, *mut c_void, *mut c_void) -> c_int>,
    pad: [*mut c_void; 4],
}

struct Lib {
    open_private: unsafe extern "C" fn(*const c_char, *mut DbError) -> *mut c_void,
    get_private: unsafe extern "C" fn(c_int, *mut DbError) -> *mut c_void,
    close: unsafe extern "C" fn(*mut c_void) -> c_int,
    unref: unsafe extern "C" fn(*mut c_void),
    set_exit_on_disconnect: unsafe extern "C" fn(*mut c_void, c_int),
    bus_register: unsafe extern "C" fn(*mut c_void, *mut DbError) -> c_int,
    unique_name: unsafe extern "C" fn(*mut c_void) -> *const c_char,
    register_path: unsafe extern "C" fn(*mut c_void, *const c_char, *const ObjectPathVTable, *mut c_void) -> c_int,
    read_write_dispatch: unsafe extern "C" fn(*mut c_void, c_int) -> c_int,
    err_is_set: unsafe extern "C" fn(*mut DbError) -> c_int,
    err_free: unsafe extern "C" fn(*mut DbError),
    new_method_call: unsafe extern "C" fn(*const c_char, *const c_char, *const c_char, *const c_char) -> *mut c_void,
    new_signal: unsafe extern "C" fn(*const c_char, *const c_char, *const c_char) -> *mut c_void,
    new_method_return: unsafe extern "C" fn(*mut c_void) -> *mut c_void,
    new_error: unsafe extern "C" fn(*mut c_void, *const c_char, *const c_char) -> *mut c_void,
    send_with_reply_block: unsafe extern "C" fn(*mut c_void, *mut c_void, c_int, *mut DbError) -> *mut c_void,
    send: unsafe extern "C" fn(*mut c_void, *mut c_void, *mut u32) -> c_int,
    msg_unref: unsafe extern "C" fn(*mut c_void),
    msg_get_member: unsafe extern "C" fn(*mut c_void) -> *const c_char,
    msg_get_interface: unsafe extern "C" fn(*mut c_void) -> *const c_char,
    msg_get_path: unsafe extern "C" fn(*mut c_void) -> *const c_char,
    iter_init: unsafe extern "C" fn(*mut c_void, *mut MessageIter) -> c_int,
    iter_init_append: unsafe extern "C" fn(*mut c_void, *mut MessageIter),
    iter_next: unsafe extern "C" fn(*mut MessageIter) -> c_int,
    iter_arg_type: unsafe extern "C" fn(*mut MessageIter) -> c_int,
    iter_get_basic: unsafe extern "C" fn(*mut MessageIter, *mut c_void),
    iter_recurse: unsafe extern "C" fn(*mut MessageIter, *mut MessageIter),
    iter_append_basic: unsafe extern "C" fn(*mut MessageIter, c_int, *const c_void) -> c_int,
    iter_open: unsafe extern "C" fn(*mut MessageIter, c_int, *const c_char, *mut MessageIter) -> c_int,
    iter_close: unsafe extern "C" fn(*mut MessageIter, *mut MessageIter) -> c_int,
    iter_append_fixed: unsafe extern "C" fn(*mut MessageIter, c_int, *const c_void, c_int) -> c_int,
}

static LIB: OnceLock<Result<Lib, String>> = OnceLock::new();

fn cstr(s: &str) -> CString {
    CString::new(s.replace('\0', "")).unwrap_or_else(|_| CString::new("").unwrap())
}

fn load_lib() -> Result<&'static Lib, String> {
    LIB.get_or_init(|| unsafe {
        extern "C" {
            fn dlopen(filename: *const c_char, flag: c_int) -> *mut c_void;
            fn dlsym(handle: *mut c_void, symbol: *const c_char) -> *mut c_void;
        }
        let mut handle = std::ptr::null_mut();
        for name in ["libdbus-1.so.3", "libdbus-1.so", "/usr/lib/libdbus-1.so.3"] {
            handle = dlopen(cstr(name).as_ptr(), 1);
            if !handle.is_null() {
                break;
            }
        }
        if handle.is_null() {
            return Err("无法加载 libdbus-1.so.3".to_string());
        }
        macro_rules! sym {
            ($name:literal : $ty:ty) => {{
                let p = dlsym(handle, cstr($name).as_ptr());
                if p.is_null() {
                    return Err(format!("libdbus 缺少符号 {}", $name));
                }
                std::mem::transmute::<*mut c_void, $ty>(p)
            }};
        }
        Ok(Lib {
            open_private: sym!("dbus_connection_open_private": unsafe extern "C" fn(*const c_char, *mut DbError) -> *mut c_void),
            get_private: sym!("dbus_bus_get_private": unsafe extern "C" fn(c_int, *mut DbError) -> *mut c_void),
            close: sym!("dbus_connection_close": unsafe extern "C" fn(*mut c_void) -> c_int),
            unref: sym!("dbus_connection_unref": unsafe extern "C" fn(*mut c_void)),
            set_exit_on_disconnect: sym!("dbus_connection_set_exit_on_disconnect": unsafe extern "C" fn(*mut c_void, c_int)),
            bus_register: sym!("dbus_bus_register": unsafe extern "C" fn(*mut c_void, *mut DbError) -> c_int),
            unique_name: sym!("dbus_bus_get_unique_name": unsafe extern "C" fn(*mut c_void) -> *const c_char),
            register_path: sym!("dbus_connection_register_object_path": unsafe extern "C" fn(*mut c_void, *const c_char, *const ObjectPathVTable, *mut c_void) -> c_int),
            read_write_dispatch: sym!("dbus_connection_read_write_dispatch": unsafe extern "C" fn(*mut c_void, c_int) -> c_int),
            err_is_set: sym!("dbus_error_is_set": unsafe extern "C" fn(*mut DbError) -> c_int),
            err_free: sym!("dbus_error_free": unsafe extern "C" fn(*mut DbError)),
            new_method_call: sym!("dbus_message_new_method_call": unsafe extern "C" fn(*const c_char, *const c_char, *const c_char, *const c_char) -> *mut c_void),
            new_signal: sym!("dbus_message_new_signal": unsafe extern "C" fn(*const c_char, *const c_char, *const c_char) -> *mut c_void),
            new_method_return: sym!("dbus_message_new_method_return": unsafe extern "C" fn(*mut c_void) -> *mut c_void),
            new_error: sym!("dbus_message_new_error": unsafe extern "C" fn(*mut c_void, *const c_char, *const c_char) -> *mut c_void),
            send_with_reply_block: sym!("dbus_connection_send_with_reply_and_block": unsafe extern "C" fn(*mut c_void, *mut c_void, c_int, *mut DbError) -> *mut c_void),
            send: sym!("dbus_connection_send": unsafe extern "C" fn(*mut c_void, *mut c_void, *mut u32) -> c_int),
            msg_unref: sym!("dbus_message_unref": unsafe extern "C" fn(*mut c_void)),
            msg_get_member: sym!("dbus_message_get_member": unsafe extern "C" fn(*mut c_void) -> *const c_char),
            msg_get_interface: sym!("dbus_message_get_interface": unsafe extern "C" fn(*mut c_void) -> *const c_char),
            msg_get_path: sym!("dbus_message_get_path": unsafe extern "C" fn(*mut c_void) -> *const c_char),
            iter_init: sym!("dbus_message_iter_init": unsafe extern "C" fn(*mut c_void, *mut MessageIter) -> c_int),
            iter_init_append: sym!("dbus_message_iter_init_append": unsafe extern "C" fn(*mut c_void, *mut MessageIter)),
            iter_next: sym!("dbus_message_iter_next": unsafe extern "C" fn(*mut MessageIter) -> c_int),
            iter_arg_type: sym!("dbus_message_iter_get_arg_type": unsafe extern "C" fn(*mut MessageIter) -> c_int),
            iter_get_basic: sym!("dbus_message_iter_get_basic": unsafe extern "C" fn(*mut MessageIter, *mut c_void)),
            iter_recurse: sym!("dbus_message_iter_recurse": unsafe extern "C" fn(*mut MessageIter, *mut MessageIter)),
            iter_append_basic: sym!("dbus_message_iter_append_basic": unsafe extern "C" fn(*mut MessageIter, c_int, *const c_void) -> c_int),
            iter_open: sym!("dbus_message_iter_open_container": unsafe extern "C" fn(*mut MessageIter, c_int, *const c_char, *mut MessageIter) -> c_int),
            iter_close: sym!("dbus_message_iter_close_container": unsafe extern "C" fn(*mut MessageIter, *mut MessageIter) -> c_int),
            iter_append_fixed: sym!("dbus_message_iter_append_fixed_array": unsafe extern "C" fn(*mut MessageIter, c_int, *const c_void, c_int) -> c_int),
        })
    })
    .as_ref()
    .map_err(|e| e.clone())
}

// ------------------------------------------------------------------ snapshot

#[derive(Clone)]
struct Node {
    role: u32,
    role_name: &'static str,
    name: String,
    desc: String,
    parent: Option<usize>,
    children: Vec<usize>,
    states: [u32; 2],
    dom_id: Option<usize>,
    interactive: bool,
    has_text: bool,
    /// P12：EditableText 可写（未禁用的输入框/文本域）
    editable: bool,
    /// P12：Component 矩形（窗口坐标，左上原点）：x, y, w, h
    extents: [i32; 4],
    /// P12：文本光标与选区（窗口坐标下的字符偏移；仅当前聚焦的可编辑控件非零）
    caret: i32,
    sel: [i32; 2],
}

struct Shared {
    nodes: Mutex<Vec<Node>>,
    bus_name: Mutex<String>,
    registry: Mutex<(String, String)>,
}

static SHARED: OnceLock<Arc<Shared>> = OnceLock::new();
static REGISTERED: Mutex<usize> = Mutex::new(0);
static PENDING_ACTIONS: Mutex<Vec<usize>> = Mutex::new(Vec::new());

/// GUI 会话每帧调用：取出读屏器通过 AT-SPI DoAction 触发的 DOM 节点 id。
pub fn drain_actions() -> Vec<usize> {
    PENDING_ACTIONS.lock().map(|mut g| std::mem::take(&mut *g)).unwrap_or_default()
}

/// P12：读屏器对可编辑文本发起的修改（由 GUI 会话在下一帧写回 DOM）。
pub use crate::a11y::EditOp;

static PENDING_EDITS: Mutex<Vec<(usize, EditOp)>> = Mutex::new(Vec::new());

fn queue_edit(dom: usize, op: EditOp) {
    if let Ok(mut q) = PENDING_EDITS.lock() {
        q.push((dom, op));
    }
}

/// GUI 会话每帧调用：取出读屏器排队的编辑/聚焦操作（dom 节点 id, 操作）。
pub fn drain_edits() -> Vec<(usize, EditOp)> {
    PENDING_EDITS.lock().map(|mut g| std::mem::take(&mut *g)).unwrap_or_default()
}

/// 还有没有读屏器排队的操作（GUI 主循环据此决定是否立刻再渲染一帧）。
pub fn has_pending() -> bool {
    let a = PENDING_ACTIONS.lock().map(|g| !g.is_empty()).unwrap_or(false);
    if a {
        return true;
    }
    PENDING_EDITS.lock().map(|g| !g.is_empty()).unwrap_or(false)
}

static STARTED: AtomicBool = AtomicBool::new(false);
struct VtWrap(ObjectPathVTable);
unsafe impl Send for VtWrap {}
unsafe impl Sync for VtWrap {}
static VTABLE: OnceLock<VtWrap> = OnceLock::new();

const ROOT_PATH: &str = "/org/a11y/atspi/accessible/root";

fn node_path(id: usize) -> String {
    if id == 0 {
        ROOT_PATH.to_string()
    } else {
        format!("/org/a11y/atspi/accessible/{id}")
    }
}

fn path_to_id(path: &str) -> Option<usize> {
    if path == ROOT_PATH {
        return Some(0);
    }
    path.strip_prefix("/org/a11y/atspi/accessible/")?.parse::<usize>().ok()
}

fn role_number(role: &str) -> (u32, &'static str) {
    match role {
        "application" => (75, "application"),
        "document" => (82, "document frame"),
        "window" => (23, "frame"),
        "dialog" | "alertdialog" => (16, "dialog"),
        "alert" => (2, "alert"),
        "button" => (43, "push button"),
        "link" => (88, "link"),
        "heading" => (83, "heading"),
        "paragraph" => (73, "paragraph"),
        "img" | "image" => (27, "image"),
        "list" => (31, "list"),
        "listitem" => (32, "list item"),
        "table" => (55, "table"),
        "row" => (67, "table row"),
        "cell" => (56, "table cell"),
        "columnheader" => (57, "table column header"),
        "rowheader" => (58, "table row header"),
        "textbox" | "searchbox" => (79, "entry"),
        "checkbox" => (7, "check box"),
        "radio" => (44, "radio button"),
        "slider" => (51, "slider"),
        "combobox" => (11, "combo box"),
        "spinbutton" => (52, "spin button"),
        "listbox" => (31, "list"),
        "menu" => (33, "menu"),
        "menuitem" => (35, "menu item"),
        "menubar" => (34, "menu bar"),
        "tab" => (37, "page tab"),
        "tablist" => (38, "page tab list"),
        "toolbar" => (63, "tool bar"),
        "tooltip" => (64, "tool tip"),
        "status" => (54, "status bar"),
        "separator" => (50, "separator"),
        "progressbar" => (42, "progress bar"),
        "navigation" | "main" | "banner" | "contentinfo" | "complementary" | "region"
        | "article" | "form" | "section" | "group" | "generic" => (85, "section"),
        "canvas" | "video" => (18, "drawing area"),
        _ => (67, "unknown"),
    }
}

fn is_interactive(role: &str) -> bool {
    matches!(
        role,
        "button" | "link" | "textbox" | "searchbox" | "checkbox" | "radio" | "slider"
            | "combobox" | "spinbutton" | "listbox" | "menuitem" | "tab" | "menuitemcheckbox"
            | "menuitemradio" | "switch"
    )
}

/// 把布局树里的盒子换算成 DOM 节点矩形（窗口坐标，左上原点，已叠加标签栏高度与滚动）。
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

/// 发布快照时附带的界面上下文：布局树（算屏幕矩形）、滚动量、视口大小、当前聚焦输入框。
#[derive(Default)]
pub struct Extras<'a> {
    pub root: Option<&'a crate::layout::LayoutBox>,
    pub scroll: f32,
    pub view: (f32, f32),
    /// (DOM 节点 id, 光标字符偏移, 选区锚点)
    pub field: Option<(usize, i32, Option<i32>)>,
}

fn flatten(n: &A11yNode, parent: Option<usize>, out: &mut Vec<Node>, ex: &Extras, rects: &std::collections::HashMap<usize, [i32; 4]>) -> usize {
    let id = out.len();
    let (role, role_name) = role_number(&n.role);
    let mut states = [0u32; 2];
    let set = |st: &mut [u32; 2], bit: u32, on: bool| {
        if on {
            st[(bit / 32) as usize] |= 1u32 << (bit % 32);
        }
    };
    set(&mut states, 8, !n.disabled); // enabled
    set(&mut states, 24, !n.disabled); // sensitive
    set(&mut states, 30, true); // visible
    set(&mut states, 25, true); // showing
    set(&mut states, 11, is_interactive(&n.role)); // focusable
    set(&mut states, 22, is_interactive(&n.role)); // selectable
    set(&mut states, 4, n.checked == Some(true)); // checked
    set(&mut states, 39, n.checked.is_some()); // checkable
    set(&mut states, 7, matches!(n.role.as_str(), "textbox" | "searchbox")); // editable
    set(&mut states, 12, ex.field.map(|f| f.0 == n.node).unwrap_or(false)); // focused
    set(&mut states, 26, matches!(n.role.as_str(), "textbox" | "searchbox")); // single line
    if let Some(e) = n.expanded {
        set(&mut states, 9, true); // expandable
        set(&mut states, 10, e); // expanded
    }
    let editable = matches!(n.role.as_str(), "textbox" | "searchbox" | "spinbutton") && !n.disabled;
    let mut caret = 0i32;
    let mut sel = [0i32; 2];
    if let Some((fd, c, a)) = ex.field {
        if fd == n.node {
            let len = node_text_raw(n).chars().count() as i32;
            let c = c.clamp(0, len);
            caret = c;
            if let Some(an) = a {
                let an = an.clamp(0, len);
                sel = [an.min(c), an.max(c)];
            } else {
                sel = [c, c];
            }
        }
    }
    out.push(Node {
        role,
        role_name,
        name: if n.name.is_empty() { String::new() } else { n.name.clone() },
        desc: n.value.clone(),
        parent,
        children: Vec::new(),
        states,
        dom_id: Some(n.node),
        interactive: is_interactive(&n.role),
        has_text: matches!(
            n.role.as_str(),
            "heading" | "paragraph" | "link" | "button" | "textbox" | "searchbox" | "label" | "cell"
                | "columnheader" | "rowheader" | "listitem" | "static" | "note" | "caption"
        ),
        editable,
        extents: rects.get(&n.node).copied().unwrap_or([0, 0, 0, 0]),
        caret,
        sel,
    });
    let mut kids = Vec::new();
    for c in &n.children {
        kids.push(flatten(c, Some(id), out, ex, rects));
    }
    out[id].children = kids;
    id
}

/// 无障碍节点自身的文本（不依赖快照）：可编辑控件用值，其余用名称兜底。
fn node_text_raw(n: &A11yNode) -> String {
    if !n.value.is_empty() {
        n.value.clone()
    } else if matches!(n.role.as_str(), "textbox" | "searchbox" | "spinbutton") {
        String::new()
    } else {
        n.name.clone()
    }
}

fn build_nodes(doc: &Doc, ex: &Extras) -> Vec<Node> {
    let mut out = Vec::new();
    let mut rects: std::collections::HashMap<usize, [i32; 4]> = std::collections::HashMap::new();
    if let Some(root) = ex.root {
        collect_rects(root, &mut rects, crate::session::TAB_H, ex.scroll);
    }
    let (vw, vh) = if ex.view.0 > 0.0 && ex.view.1 > 0.0 { (ex.view.0 as i32, ex.view.1 as i32) } else { (0, 0) };
    // 0 = 应用根；1 = 文档窗口（页面）；其余为无障碍树节点
    out.push(Node {
        role: 75,
        role_name: "application",
        name: "Prism".into(),
        desc: String::new(),
        parent: None,
        children: vec![1],
        states: [0; 2],
        dom_id: None,
        interactive: false,
        has_text: false,
        editable: false,
        extents: [0, 0, vw, vh],
        caret: 0,
        sel: [0, 0],
    });
    out[0].states[0] |= 1 << (8 % 32); // enabled
    out[0].states[0] |= 1 << (24 % 32); // sensitive
    out[0].states[0] |= 1 << (30 % 32); // visible
    out[0].states[0] |= 1 << (25 % 32); // showing
    let title = doc.find_tag("title").map(|t| a11y::deep_text(doc, t)).unwrap_or_default();
    out.push(Node {
        role: 82,
        role_name: "document frame",
        name: title,
        desc: String::new(),
        parent: Some(0),
        children: Vec::new(),
        states: [0; 2],
        dom_id: None,
        interactive: false,
        has_text: false,
        editable: false,
        extents: [0, crate::session::TAB_H as i32, vw, (vh - crate::session::TAB_H as i32).max(0)],
        caret: 0,
        sel: [0, 0],
    });
    out[1].states[0] |= 1 << 8;
    out[1].states[0] |= 1 << 30;
    out[1].states[0] |= 1 << 25;
    let tree = a11y::tree(doc);
    let mut kids = Vec::new();
    for c in &tree.children {
        kids.push(flatten(c, Some(1), &mut out, ex, &rects));
    }
    out[1].children = kids;
    out
}

/// 释放上一份快照（给分配的新节点注册 D-Bus 路径），并把当前页面的无障碍树发布给读屏器。
pub fn publish(doc: &Doc) {
    publish_with(doc, &Extras::default());
}

/// 同 `publish`，额外带布局/焦点信息（P12：Component 矩形、Text 光标选区）。
pub fn publish_with(doc: &Doc, ex: &Extras) {
    if std::env::var("PRISM_A11Y_BRIDGE").is_err() {
        return;
    }
    start();
    let nodes = build_nodes(doc, ex);
    let n = nodes.len();
    let mut old: Vec<Node> = Vec::new();
    if let Some(sh) = SHARED.get() {
        if let Ok(mut g) = sh.nodes.lock() {
            old = std::mem::replace(&mut *g, nodes.clone());
        }
    }
    // 为新出现的节点 id 注册对象路径（已经注册过的重复注册会失败，忽略）
    if let Ok(mut maxid) = REGISTERED.lock() {
        if n > *maxid {
            let conn_h = CONN.load(Ordering::SeqCst);
            if conn_h != 0 {
                if let Ok(lib) = load_lib() {
                    for id in *maxid..n {
                        let p = cstr(&node_path(id));
                        unsafe {
                            let vt = vtable();
                            (lib.register_path)(conn_h as *mut c_void, p.as_ptr(), vt as *const ObjectPathVTable, sh_ptr());
                        }
                    }
                }
            }
            *maxid = n;
        }
    }
    // P12：内容变化时向无障碍总线发事件信号
    emit_changes(&old, &nodes);
}

// ------------------------------------------------------------------ events

/// 发一个 AT-SPI 事件信号：`(siiv(so))` = (detail, detail1, detail2, variant data, 源对象引用)。
/// 信号路径就是发出事件的无障碍对象路径；监听方按 org.a11y.atspi.Event.* 的匹配规则接收。
fn emit_event(iface: &str, member: &str, id: usize, detail: &str, d1: i32, d2: i32, data: SignalData) {
    let Ok(lib) = load_lib() else { return };
    let conn = CONN.load(Ordering::SeqCst) as *mut c_void;
    if conn.is_null() {
        return;
    }
    let Some(sh) = SHARED.get() else { return };
    let bus = sh.bus_name.lock().map(|g| g.clone()).unwrap_or_default();
    if bus.is_empty() {
        return;
    }
    unsafe {
        let path = cstr(&node_path(id));
        let msg = (lib.new_signal)(path.as_ptr(), cstr(iface).as_ptr(), cstr(member).as_ptr());
        if msg.is_null() {
            return;
        }
        let mut it = MessageIter::new();
        (lib.iter_init_append)(msg, &mut it);
        put_str(&mut it, DBUS_TYPE_STRING, detail);
        put_basic(&mut it, DBUS_TYPE_INT32, &d1 as *const _ as *const c_void);
        put_basic(&mut it, DBUS_TYPE_INT32, &d2 as *const _ as *const c_void);
        match data {
            SignalData::Str(s) => put_variant_str(&lib, &mut it, &s),
            SignalData::Int(x) => {
                let mut v = open_cont(&lib, &mut it, DBUS_TYPE_VARIANT, Some("i"));
                put_basic(&mut v, DBUS_TYPE_INT32, &x as *const _ as *const c_void);
                close_cont(&lib, &mut it, &mut v);
            }
            SignalData::Empty => {
                let mut v = open_cont(&lib, &mut it, DBUS_TYPE_VARIANT, Some("s"));
                put_str(&mut v, DBUS_TYPE_STRING, "");
                close_cont(&lib, &mut it, &mut v);
            }
        }
        put_ref(&lib, &mut it, &bus, &node_path(id));
        let mut serial: u32 = 0;
        (lib.send)(conn, msg, &mut serial);
        (lib.msg_unref)(msg);
    }
}

#[derive(Clone)]
enum SignalData {
    Str(String),
    Int(i32),
    Empty,
}

fn state_bit(node: &Node, bit: u32) -> bool {
    node.states[(bit / 32) as usize] & (1u32 << (bit % 32)) != 0
}

fn child_index(nodes: &[Node], id: usize) -> i32 {
    nodes
        .get(id)
        .and_then(|n| n.parent)
        .and_then(|p| nodes.get(p))
        .and_then(|p| p.children.iter().position(|&c| c == id))
        .map(|i| i as i32)
        .unwrap_or(-1)
}

/// 比对上一份与当前快照，把变化翻译成 AT-SPI 事件。
/// 状态位序号见 `flatten`：4 checked、8 enabled、9 expandable、10 expanded、22 selectable。
fn emit_changes(old: &[Node], new: &[Node]) {
    if old.is_empty() || CONN.load(Ordering::SeqCst) == 0 {
        return;
    }
    let n = old.len().min(new.len());
    for i in 0..n {
        let (o, w) = (&old[i], &new[i]);
        if o.name != w.name {
            emit_event(
                "org.a11y.atspi.Event.Object",
                "PropertyChange",
                i,
                "accessible-name",
                0,
                0,
                SignalData::Str(w.name.clone()),
            );
        }
        if o.desc != w.desc {
            emit_event(
                "org.a11y.atspi.Event.Object",
                "PropertyChange",
                i,
                "accessible-description",
                0,
                0,
                SignalData::Str(w.desc.clone()),
            );
        }
        for (bit, name) in [(4u32, "checked"), (8, "enabled"), (9, "expandable"), (10, "expanded"), (22, "selectable")] {
            let (a, b) = (state_bit(o, bit), state_bit(w, bit));
            if a != b {
                emit_event(
                    "org.a11y.atspi.Event.Object",
                    "StateChanged",
                    i,
                    name,
                    bit as i32,
                    if b { 1 } else { 0 },
                    SignalData::Empty,
                );
            }
        }
        let ot = node_text(o);
        let nt = node_text(w);
        if ot != nt {
            let oc: Vec<char> = ot.chars().collect();
            let nc: Vec<char> = nt.chars().collect();
            let mut pre = 0usize;
            while pre < oc.len() && pre < nc.len() && oc[pre] == nc[pre] {
                pre += 1;
            }
            let mut suf = 0usize;
            while suf < oc.len() - pre && suf < nc.len() - pre && oc[oc.len() - 1 - suf] == nc[nc.len() - 1 - suf] {
                suf += 1;
            }
            let removed = oc.len() - pre - suf;
            let inserted = nc.len() - pre - suf;
            if removed > 0 {
                emit_event("org.a11y.atspi.Event.Object", "TextChanged", i, "delete", pre as i32, removed as i32, SignalData::Str(nt.clone()));
            }
            if inserted > 0 {
                emit_event("org.a11y.atspi.Event.Object", "TextChanged", i, "insert", pre as i32, inserted as i32, SignalData::Str(nt.clone()));
            }
            // 值也变了（输入框内容）
            if w.role == 79 {
                emit_event("org.a11y.atspi.Event.Object", "ValueChanged", i, "", 0, 0, SignalData::Str(nt.clone()));
            }
        }
        if o.caret != w.caret {
            emit_event("org.a11y.atspi.Event.Object", "TextCaretMoved", i, "", w.caret, 0, SignalData::Empty);
        }
        if o.sel != w.sel {
            emit_event("org.a11y.atspi.Event.Object", "TextSelectionChanged", i, "", 0, 0, SignalData::Empty);
        }
        if o.children.len() != w.children.len() {
            let (detail, d1) = if w.children.len() > o.children.len() {
                ("add", w.children.len() as i32 - 1)
            } else {
                ("remove", w.children.len() as i32)
            };
            emit_event("org.a11y.atspi.Event.Object", "ChildrenChanged", i, detail, d1, 0, SignalData::Empty);
        }
        if o.extents != w.extents {
            emit_event("org.a11y.atspi.Event.Object", "BoundsChanged", i, "", 0, 0, SignalData::Empty);
        }
    }
    if new.len() > old.len() {
        // 新出现的节点：给它的父节点发 ChildrenChanged("add", 索引)
        for i in old.len()..new.len() {
            if new[i].dom_id.is_none() && new[i].role != 82 {
                continue;
            }
            if let Some(p) = new[i].parent {
                let idx = child_index(new, i);
                emit_event("org.a11y.atspi.Event.Object", "ChildrenChanged", p, "add", idx, 0, SignalData::Empty);
            }
        }
    } else if new.len() < old.len() {
        emit_event(
            "org.a11y.atspi.Event.Object",
            "ChildrenChanged",
            1,
            "remove",
            new.len() as i32,
            0,
            SignalData::Empty,
        );
    }
}

static CONN: std::sync::atomic::AtomicUsize = std::sync::atomic::AtomicUsize::new(0);

fn sh_ptr() -> *mut c_void {
    SHARED.get().map(|a| Arc::as_ptr(a) as *mut c_void).unwrap_or(std::ptr::null_mut())
}

fn vtable() -> &'static ObjectPathVTable {
    &VTABLE
        .get_or_init(|| {
            VtWrap(ObjectPathVTable {
                unregister_function: None,
                message_function: Some(on_message),
                pad: [std::ptr::null_mut(); 4],
            })
        })
        .0
}

/// 启动后台 D-Bus 线程（幂等）。环境变量 PRISM_A11Y_BRIDGE 未设置时不做任何事。
pub fn start() {
    if STARTED.swap(true, Ordering::SeqCst) {
        return;
    }
    let _ = SHARED.set(Arc::new(Shared {
        nodes: Mutex::new(Vec::new()),
        bus_name: Mutex::new(String::new()),
        registry: Mutex::new(("org.a11y.atspi.Registry".into(), ROOT_PATH.into())),
    }));
    std::thread::Builder::new()
        .name("atspi-bridge".into())
        .spawn(|| {
            if let Err(e) = run_bus() {
                if std::env::var("PRISM_A11Y_DEBUG").is_ok() {
                    eprintln!("[atspi] {e}");
                }
            }
        })
        .ok();
}

fn bus_address(lib: &Lib) -> Result<String, String> {
    if let Ok(a) = std::env::var("AT_SPI_BUS_ADDRESS") {
        if !a.trim().is_empty() {
            return Ok(a);
        }
    }
    // 向会话总线上的 org.a11y.Bus 询问无障碍总线地址
    unsafe {
        let mut err = DbError::new();
        let sess = (lib.get_private)(DBUS_BUS_SESSION, &mut err);
        if !sess.is_null() {
            (lib.set_exit_on_disconnect)(sess, 0);
            let msg = (lib.new_method_call)(
                cstr("org.a11y.Bus").as_ptr(),
                cstr("/org/a11y/bus").as_ptr(),
                cstr("org.a11y.Bus").as_ptr(),
                cstr("GetAddress").as_ptr(),
            );
            let mut addr = String::new();
            if !msg.is_null() {
                let mut err2 = DbError::new();
                let reply = (lib.send_with_reply_block)(sess, msg, 3000, &mut err2);
                if !reply.is_null() {
                    let mut it = MessageIter::new();
                    if (lib.iter_init)(reply, &mut it) != 0 && (lib.iter_arg_type)(&mut it) == DBUS_TYPE_STRING {
                        let mut p: *const c_char = std::ptr::null();
                        (lib.iter_get_basic)(&mut it, &mut p as *mut _ as *mut c_void);
                        if !p.is_null() {
                            addr = CStr::from_ptr(p).to_string_lossy().into_owned();
                        }
                    }
                    (lib.msg_unref)(reply);
                } else if (lib.err_is_set)(&mut err2) != 0 {
                    (lib.err_free)(&mut err2);
                }
                (lib.msg_unref)(msg);
            }
            (lib.close)(sess);
            (lib.unref)(sess);
            if !addr.is_empty() {
                return Ok(addr);
            }
        } else if (lib.err_is_set)(&mut err) != 0 {
            (lib.err_free)(&mut err);
        }
    }
    if let Ok(a) = std::env::var("DBUS_SESSION_BUS_ADDRESS") {
        if !a.trim().is_empty() {
            return Ok(a);
        }
    }
    Err("找不到无障碍总线（AT_SPI_BUS_ADDRESS 未设置且无法连接会话总线）".into())
}

fn run_bus() -> Result<(), String> {
    let lib = load_lib()?;
    let addr = bus_address(lib)?;
    let conn = unsafe {
        let mut err = DbError::new();
        let c = (lib.open_private)(cstr(&addr).as_ptr(), &mut err);
        if c.is_null() {
            let e = if (lib.err_is_set)(&mut err) != 0 {
                (lib.err_free)(&mut err);
                "dbus_connection_open_private 失败".to_string()
            } else {
                "dbus_connection_open_private 失败".to_string()
            };
            return Err(e);
        }
        (lib.set_exit_on_disconnect)(c, 0);
        let mut err2 = DbError::new();
        if (lib.bus_register)(c, &mut err2) == 0 {
            if (lib.err_is_set)(&mut err2) != 0 {
                (lib.err_free)(&mut err2);
            }
            (lib.close)(c);
            (lib.unref)(c);
            return Err("dbus_bus_register 失败".into());
        }
        c
    };
    CONN.store(conn as usize, Ordering::SeqCst);
    let unique = unsafe {
        let p = (lib.unique_name)(conn);
        if p.is_null() { ":1.0".into() } else { CStr::from_ptr(p).to_string_lossy().into_owned() }
    };
    if let Some(sh) = SHARED.get() {
        if let Ok(mut b) = sh.bus_name.lock() {
            *b = unique.clone();
        }
    }
    unsafe {
        let vt = vtable();
        let p = cstr(ROOT_PATH);
        (lib.register_path)(conn, p.as_ptr(), vt as *const ObjectPathVTable, sh_ptr());
        // 根路径 + 当前快照里已有的所有节点路径
        let n = SHARED.get().and_then(|sh| sh.nodes.lock().ok().map(|g| g.len())).unwrap_or(0);
        for id in 1..n {
            let p = cstr(&node_path(id));
            (lib.register_path)(conn, p.as_ptr(), vt as *const ObjectPathVTable, sh_ptr());
        }
        if let Ok(mut r) = REGISTERED.lock() {
            *r = n;
        }
    }
    // 在无障碍总线根对象上 Embed 自己，拿到注册表的 (总线名, 路径)
    unsafe {
        let msg = (lib.new_method_call)(
            cstr("org.a11y.atspi.Registry").as_ptr(),
            cstr(ROOT_PATH).as_ptr(),
            cstr("org.a11y.atspi.Socket").as_ptr(),
            cstr("Embed").as_ptr(),
        );
        if !msg.is_null() {
            let mut it = MessageIter::new();
            (lib.iter_init_append)(msg, &mut it);
            let mut sub = MessageIter::new();
            let sig = cstr("(so)");
            if (lib.iter_open)(&mut it, DBUS_TYPE_STRUCT, std::ptr::null(), &mut sub) != 0 {
                let b = cstr(&unique);
                let bp = b.as_ptr();
                (lib.iter_append_basic)(&mut sub, DBUS_TYPE_STRING, &bp as *const _ as *const c_void);
                let rp = cstr(ROOT_PATH);
                let rpp = rp.as_ptr();
                (lib.iter_append_basic)(&mut sub, DBUS_TYPE_OBJECT_PATH, &rpp as *const _ as *const c_void);
                (lib.iter_close)(&mut it, &mut sub);
                let _ = sig;
            }
            let mut err = DbError::new();
            let reply = (lib.send_with_reply_block)(conn, msg, 5000, &mut err);
            if !reply.is_null() {
                let mut rit = MessageIter::new();
                if (lib.iter_init)(reply, &mut rit) != 0 && (lib.iter_arg_type)(&mut rit) == DBUS_TYPE_STRUCT {
                    let mut st = MessageIter::new();
                    (lib.iter_recurse)(&mut rit, &mut st);
                    let mut bname = String::new();
                    if (lib.iter_arg_type)(&mut st) == DBUS_TYPE_STRING {
                        let mut p: *const c_char = std::ptr::null();
                        (lib.iter_get_basic)(&mut st, &mut p as *mut _ as *mut c_void);
                        if !p.is_null() {
                            bname = CStr::from_ptr(p).to_string_lossy().into_owned();
                        }
                    }
                    if (lib.iter_next)(&mut st) != 0 && (lib.iter_arg_type)(&mut st) == DBUS_TYPE_OBJECT_PATH {
                        let mut p: *const c_char = std::ptr::null();
                        (lib.iter_get_basic)(&mut st, &mut p as *mut _ as *mut c_void);
                        if !p.is_null() {
                            let path = CStr::from_ptr(p).to_string_lossy().into_owned();
                            if let Some(sh) = SHARED.get() {
                                if let Ok(mut r) = sh.registry.lock() {
                                    *r = (bname, path);
                                }
                            }
                        }
                    }
                }
                (lib.msg_unref)(reply);
            } else if (lib.err_is_set)(&mut err) != 0 {
                (lib.err_free)(&mut err);
            }
            (lib.msg_unref)(msg);
        }
    }
    unsafe {
        while (lib.read_write_dispatch)(conn, 200) != 0 {}
    }
    Ok(())
}

// ------------------------------------------------------------------ marshaling helpers

unsafe fn put_basic(iter: *mut MessageIter, ty: c_int, v: *const c_void) {
    if let Ok(lib) = load_lib() {
        (lib.iter_append_basic)(iter, ty, v);
    }
}

unsafe fn put_str(iter: *mut MessageIter, ty: c_int, s: &str) {
    let c = cstr(s);
    let p = c.as_ptr();
    put_basic(iter, ty, &p as *const _ as *const c_void);
}

unsafe fn put_u32(iter: *mut MessageIter, v: u32) {
    let x = v;
    put_basic(iter, DBUS_TYPE_UINT32, &x as *const _ as *const c_void);
}

unsafe fn open_cont(lib: &Lib, iter: *mut MessageIter, ty: c_int, sig: Option<&str>) -> MessageIter {
    let mut sub = MessageIter::new();
    let cs = sig.map(cstr);
    let p = cs.as_ref().map(|c| c.as_ptr()).unwrap_or(std::ptr::null());
    (lib.iter_open)(iter, ty, p, &mut sub);
    sub
}

unsafe fn close_cont(lib: &Lib, iter: *mut MessageIter, sub: *mut MessageIter) {
    (lib.iter_close)(iter, sub);
}

unsafe fn put_ref(lib: &Lib, iter: *mut MessageIter, bus: &str, path: &str) {
    let mut sub = open_cont(lib, iter, DBUS_TYPE_STRUCT, None);
    put_str(&mut sub, DBUS_TYPE_STRING, bus);
    put_str(&mut sub, DBUS_TYPE_OBJECT_PATH, path);
    close_cont(lib, iter, &mut sub);
}

unsafe fn put_variant_str(lib: &Lib, iter: *mut MessageIter, s: &str) {
    let mut v = open_cont(lib, iter, DBUS_TYPE_VARIANT, Some("s"));
    put_str(&mut v, DBUS_TYPE_STRING, s);
    close_cont(lib, iter, &mut v);
}

unsafe fn put_variant_u32(lib: &Lib, iter: *mut MessageIter, x: u32) {
    let mut v = open_cont(lib, iter, DBUS_TYPE_VARIANT, Some("u"));
    put_u32(&mut v, x);
    close_cont(lib, iter, &mut v);
}

unsafe fn put_variant_ref(lib: &Lib, iter: *mut MessageIter, bus: &str, path: &str) {
    let mut v = open_cont(lib, iter, DBUS_TYPE_VARIANT, Some("(so)"));
    put_ref(lib, &mut v, bus, path);
    close_cont(lib, iter, &mut v);
}

unsafe fn put_children_array(lib: &Lib, iter: *mut MessageIter, kids: &[(String, String)]) {
    let mut arr = open_cont(lib, iter, DBUS_TYPE_ARRAY, Some("(so)"));
    for (b, p) in kids {
        put_ref(lib, &mut arr, b, p);
    }
    close_cont(lib, iter, &mut arr);
}

unsafe fn put_str_array(lib: &Lib, iter: *mut MessageIter, items: &[&str]) {
    let mut arr = open_cont(lib, iter, DBUS_TYPE_ARRAY, Some("s"));
    for s in items {
        put_str(&mut arr, DBUS_TYPE_STRING, s);
    }
    close_cont(lib, iter, &mut arr);
}

unsafe fn put_u32_array(lib: &Lib, iter: *mut MessageIter, items: &[u32]) {
    let mut arr = open_cont(lib, iter, DBUS_TYPE_ARRAY, Some("u"));
    for &x in items {
        put_u32(&mut arr, x);
    }
    close_cont(lib, iter, &mut arr);
}

fn ifaces(interactive: bool) -> Vec<&'static str> {
    let mut v = vec![
        "org.a11y.atspi.Accessible",
        "org.a11y.atspi.Component",
        "org.freedesktop.DBus.Properties",
        "org.freedesktop.DBus.Introspectable",
    ];
    if interactive {
        v.push("org.a11y.atspi.Action");
    }
    v
}

fn ifaces_node(node: &Node) -> Vec<&'static str> {
    let mut v = ifaces(node.interactive);
    if node.has_text {
        v.push("org.a11y.atspi.Text");
    }
    if node.editable {
        v.push("org.a11y.atspi.EditableText");
    }
    v
}

fn node_text(node: &Node) -> String {
    // 入口/数值控件：文本就是它的值（空值就是空串，不能拿标签名顶替）
    if node.role == 79 || node.role == 52 {
        node.desc.clone()
    } else if !node.desc.is_empty() {
        node.desc.clone()
    } else {
        node.name.clone()
    }
}

fn action_name(node: &Node) -> &'static str {
    if node.role == 88 { "jump" } else if node.role == 79 { "activate" } else { "click" }
}

const INTROSPECT_XML: &str = r#"<!DOCTYPE node PUBLIC "-//freedesktop//DTD D-BUS Object Introspection 1.0//EN"
 "http://www.freedesktop.org/standards/dbus/1.0/introspect.dtd">
<node>
  <interface name="org.a11y.atspi.Accessible">
    <property name="Name" type="s" access="read"/>
    <property name="Description" type="s" access="read"/>
    <property name="Parent" type="(so)" access="read"/>
    <property name="Children" type="a(so)" access="read"/>
    <property name="Role" type="u" access="read"/>
    <property name="Interfaces" type="as" access="read"/>
    <method name="GetChildAtIndex"><arg direction="in" type="i"/><arg direction="out" type="(so)"/></method>
    <method name="GetChildren"><arg direction="out" type="a(so)"/></method>
    <method name="GetRole"><arg direction="out" type="u"/></method>
    <method name="GetRoleName"><arg direction="out" type="s"/></method>
    <method name="GetLocalizedRoleName"><arg direction="out" type="s"/></method>
    <method name="GetState"><arg direction="out" type="au"/></method>
    <method name="GetAttributes"><arg direction="out" type="a{ss}"/></method>
    <method name="GetInterfaces"><arg direction="out" type="as"/></method>
  </interface>
  <interface name="org.a11y.atspi.Action">
    <property name="NActions" type="u" access="read"/>
    <method name="GetActions"><arg direction="out" type="a(sss)"/></method>
    <method name="DoAction"><arg direction="in" type="i"/><arg direction="out" type="b"/></method>
    <method name="GetActionName"><arg direction="in" type="i"/><arg direction="out" type="s"/></method>
    <method name="GetLocalizedActionName"><arg direction="in" type="i"/><arg direction="out" type="s"/></method>
    <method name="GetActionDescription"><arg direction="in" type="i"/><arg direction="out" type="s"/></method>
    <method name="GetKeyBinding"><arg direction="in" type="i"/><arg direction="out" type="s"/></method>
  </interface>
  <interface name="org.a11y.atspi.Text">
    <property name="CharacterCount" type="i" access="read"/>
    <property name="CaretOffset" type="i" access="read"/>
    <method name="GetText"><arg direction="in" type="i"/><arg direction="in" type="i"/><arg direction="out" type="s"/></method>
    <method name="GetCharacterCount"><arg direction="out" type="i"/></method>
    <method name="GetCharacterAtOffset"><arg direction="in" type="i"/><arg direction="out" type="i"/></method>
    <method name="GetTextAtOffset"><arg direction="in" type="i"/><arg direction="in" type="u"/><arg direction="out" type="s"/><arg direction="out" type="i"/><arg direction="out" type="i"/></method>
    <method name="GetSelectionCount"><arg direction="out" type="i"/></method>
    <method name="GetCaretOffset"><arg direction="out" type="i"/></method>
    <method name="SetCaretOffset"><arg direction="in" type="i"/><arg direction="out" type="b"/></method>
    <method name="GetSelection"><arg direction="in" type="i"/><arg direction="out" type="i"/><arg direction="out" type="i"/></method>
    <method name="AddSelection"><arg direction="in" type="i"/><arg direction="in" type="i"/><arg direction="out" type="b"/></method>
    <method name="SetSelection"><arg direction="in" type="i"/><arg direction="in" type="i"/><arg direction="in" type="i"/><arg direction="out" type="b"/></method>
    <method name="RemoveSelection"><arg direction="in" type="i"/><arg direction="out" type="b"/></method>
    <method name="GetRangeExtents"><arg direction="in" type="i"/><arg direction="in" type="i"/><arg direction="in" type="u"/><arg direction="out" type="i"/><arg direction="out" type="i"/><arg direction="out" type="i"/><arg direction="out" type="i"/></method>
    <method name="GetAttributeRun"><arg direction="in" type="i"/><arg direction="in" type="b"/><arg direction="out" type="a{ss}"/><arg direction="out" type="i"/><arg direction="out" type="i"/></method>
    <method name="GetDefaultAttributeSet"><arg direction="out" type="a{ss}"/></method>
    <method name="GetAllAttributes"><arg direction="out" type="a{ss}"/></method>
    <method name="GetAttributes"><arg direction="in" type="i"/><arg direction="out" type="a{ss}"/></method>
  </interface>
  <interface name="org.a11y.atspi.EditableText">
    <method name="SetTextContents"><arg direction="in" type="s"/><arg direction="out" type="b"/></method>
    <method name="InsertText"><arg direction="in" type="i"/><arg direction="in" type="s"/><arg direction="in" type="i"/><arg direction="out" type="b"/></method>
    <method name="DeleteText"><arg direction="in" type="i"/><arg direction="in" type="i"/><arg direction="out" type="b"/></method>
    <method name="CopyText"><arg direction="in" type="i"/><arg direction="in" type="i"/><arg direction="out" type="b"/></method>
    <method name="CutText"><arg direction="in" type="i"/><arg direction="in" type="i"/><arg direction="out" type="b"/></method>
    <method name="PasteText"><arg direction="in" type="i"/><arg direction="out" type="b"/></method>
  </interface>
  <interface name="org.a11y.atspi.Component">
    <method name="Contains"><arg direction="in" type="i"/><arg direction="in" type="i"/><arg direction="in" type="b"/><arg direction="out" type="b"/></method>
    <method name="GetAccessibleAtPoint"><arg direction="in" type="i"/><arg direction="in" type="i"/><arg direction="in" type="u"/><arg direction="out" type="(so)"/></method>
    <method name="GetExtents"><arg direction="in" type="u"/><arg direction="out" type="i"/><arg direction="out" type="i"/><arg direction="out" type="i"/><arg direction="out" type="i"/></method>
    <method name="GetPosition"><arg direction="in" type="u"/><arg direction="out" type="i"/><arg direction="out" type="i"/></method>
    <method name="GetSize"><arg direction="out" type="i"/><arg direction="out" type="i"/></method>
    <method name="GetLayer"><arg direction="out" type="u"/></method>
    <method name="GetMDIZOrder"><arg direction="out" type="n"/></method>
    <method name="GrabFocus"><arg direction="out" type="b"/></method>
    <method name="GetAlpha"><arg direction="out" type="d"/></method>
  </interface>
  <interface name="org.freedesktop.DBus.Properties">
    <method name="Get"><arg direction="in" type="s"/><arg direction="in" type="s"/><arg direction="out" type="v"/></method>
    <method name="GetAll"><arg direction="in" type="s"/><arg direction="out" type="a{sv}"/></method>
    <method name="Set"><arg direction="in" type="s"/><arg direction="in" type="s"/><arg direction="in" type="v"/></method>
  </interface>
  <interface name="org.freedesktop.DBus.Introspectable">
    <method name="Introspect"><arg direction="out" type="s"/></method>
  </interface>
</node>
"#;

fn read_str_arg(lib: &Lib, msg: *mut c_void, idx: usize) -> Option<String> {
    unsafe {
        let mut it = MessageIter::new();
        if (lib.iter_init)(msg, &mut it) == 0 {
            return None;
        }
        for _ in 0..idx {
            if (lib.iter_next)(&mut it) == 0 {
                return None;
            }
        }
        if (lib.iter_arg_type)(&mut it) != DBUS_TYPE_STRING && (lib.iter_arg_type)(&mut it) != DBUS_TYPE_OBJECT_PATH {
            return None;
        }
        let mut p: *const c_char = std::ptr::null();
        (lib.iter_get_basic)(&mut it, &mut p as *mut _ as *mut c_void);
        if p.is_null() {
            None
        } else {
            Some(CStr::from_ptr(p).to_string_lossy().into_owned())
        }
    }
}

fn read_i32_arg(lib: &Lib, msg: *mut c_void) -> Option<i32> {
    unsafe {
        let mut it = MessageIter::new();
        if (lib.iter_init)(msg, &mut it) == 0 || (lib.iter_arg_type)(&mut it) != DBUS_TYPE_INT32 {
            return None;
        }
        let mut x: i32 = 0;
        (lib.iter_get_basic)(&mut it, &mut x as *mut _ as *mut c_void);
        Some(x)
    }
}

fn read_int_arg_n(lib: &Lib, msg: *mut c_void, idx: usize) -> Option<i32> {
    unsafe {
        let mut it = MessageIter::new();
        if (lib.iter_init)(msg, &mut it) == 0 {
            return None;
        }
        for _ in 0..idx {
            if (lib.iter_next)(&mut it) == 0 {
                return None;
            }
        }
        if (lib.iter_arg_type)(&mut it) != DBUS_TYPE_INT32 {
            return None;
        }
        let mut x: i32 = 0;
        (lib.iter_get_basic)(&mut it, &mut x as *mut _ as *mut c_void);
        Some(x)
    }
}

fn send_reply(lib: &Lib, conn: *mut c_void, msg: *mut c_void) {
    unsafe {
        let mut serial: u32 = 0;
        (lib.send)(conn, msg, &mut serial);
        (lib.msg_unref)(msg);
    }
}

fn send_err(lib: &Lib, conn: *mut c_void, call: *mut c_void, name: &str, text: &str) {
    unsafe {
        let m = (lib.new_error)(call, cstr(name).as_ptr(), cstr(text).as_ptr());
        if !m.is_null() {
            let mut serial: u32 = 0;
            (lib.send)(conn, m, &mut serial);
            (lib.msg_unref)(m);
        }
    }
}

extern "C" fn on_message(conn: *mut c_void, msg: *mut c_void, _user: *mut c_void) -> c_int {
    let Ok(lib) = load_lib() else { return DBUS_HANDLER_RESULT_HANDLED };
    let Some(sh) = SHARED.get() else { return DBUS_HANDLER_RESULT_HANDLED };
    unsafe {
        // 不处理信号
        if (lib.msg_get_member)(msg).is_null() {
            return DBUS_HANDLER_RESULT_HANDLED;
        }
        let member = CStr::from_ptr((lib.msg_get_member)(msg)).to_string_lossy().into_owned();
        let path_p = (lib.msg_get_path)(msg);
        let path = if path_p.is_null() { String::new() } else { CStr::from_ptr(path_p).to_string_lossy().into_owned() };
        let iface_p = (lib.msg_get_interface)(msg);
        let iface = if iface_p.is_null() { String::new() } else { CStr::from_ptr(iface_p).to_string_lossy().into_owned() };
        let Some(id) = path_to_id(&path) else { return DBUS_HANDLER_RESULT_HANDLED };
        let nodes = sh.nodes.lock().map(|g| g.clone()).unwrap_or_default();
        if id >= nodes.len() {
            send_err(&lib, conn, msg, "org.freedesktop.DBus.Error.UnknownObject", "no such accessible");
            return DBUS_HANDLER_RESULT_HANDLED;
        }
        let node = &nodes[id];
        let bus = sh.bus_name.lock().map(|g| g.clone()).unwrap_or_default();
        let (reg_bus, reg_path) = sh.registry.lock().map(|g| g.clone()).unwrap_or_default();
        let kids: Vec<(String, String)> = node.children.iter().map(|&c| (bus.clone(), node_path(c))).collect();
        let parent: (String, String) = match node.parent {
            Some(p) => (bus.clone(), node_path(p)),
            None => (reg_bus.clone(), reg_path.clone()),
        };

        if iface == "org.freedesktop.DBus.Introspectable" && member == "Introspect" {
            let reply = (lib.new_method_return)(msg);
            let mut it = MessageIter::new();
            (lib.iter_init_append)(reply, &mut it);
            put_str(&mut it, DBUS_TYPE_STRING, INTROSPECT_XML);
            send_reply(&lib, conn, reply);
            return DBUS_HANDLER_RESULT_HANDLED;
        }

        if iface == "org.freedesktop.DBus.Properties" {
            if member == "Get" {
                let want_iface = read_str_arg(&lib, msg, 0).unwrap_or_default();
                let prop = read_str_arg(&lib, msg, 1).unwrap_or_default();
                let _ = want_iface;
                let reply = (lib.new_method_return)(msg);
                let mut it = MessageIter::new();
                (lib.iter_init_append)(reply, &mut it);
                match prop.as_str() {
                    "Name" => put_variant_str(&lib, &mut it, &node.name),
                    "Description" => put_variant_str(&lib, &mut it, &node.desc),
                    "Role" => put_variant_u32(&lib, &mut it, node.role),
                    "Parent" => put_variant_ref(&lib, &mut it, &parent.0, &parent.1),
                    "Children" => {
                        let mut v = open_cont(&lib, &mut it, DBUS_TYPE_VARIANT, Some("a(so)"));
                        put_children_array(&lib, &mut v, &kids);
                        close_cont(&lib, &mut it, &mut v);
                    }
                    "Interfaces" => {
                        let mut v = open_cont(&lib, &mut it, DBUS_TYPE_VARIANT, Some("as"));
                        put_str_array(&lib, &mut v, &ifaces_node(node));
                        close_cont(&lib, &mut it, &mut v);
                    }
                    "CharacterCount" => {
                        let mut v = open_cont(&lib, &mut it, DBUS_TYPE_VARIANT, Some("i"));
                        let c = node_text(node).chars().count() as i32;
                        put_basic(&mut v, DBUS_TYPE_INT32, &c as *const _ as *const c_void);
                        close_cont(&lib, &mut it, &mut v);
                    }
                    "CaretOffset" => {
                        let mut v = open_cont(&lib, &mut it, DBUS_TYPE_VARIANT, Some("i"));
                        let c: i32 = node.caret;
                        put_basic(&mut v, DBUS_TYPE_INT32, &c as *const _ as *const c_void);
                        close_cont(&lib, &mut it, &mut v);
                    }
                    "NActions" => {
                        let mut v = open_cont(&lib, &mut it, DBUS_TYPE_VARIANT, Some("u"));
                        put_u32(&mut v, if node.interactive { 1 } else { 0 });
                        close_cont(&lib, &mut it, &mut v);
                    }
                    "ChildCount" => {
                        let mut v = open_cont(&lib, &mut it, DBUS_TYPE_VARIANT, Some("i"));
                        let c = kids.len() as i32;
                        put_basic(&mut v, DBUS_TYPE_INT32, &c as *const _ as *const c_void);
                        close_cont(&lib, &mut it, &mut v);
                    }
                    _ => {
                        (lib.msg_unref)(reply);
                        send_err(&lib, conn, msg, "org.freedesktop.DBus.Error.InvalidArgs", "unknown property");
                        return DBUS_HANDLER_RESULT_HANDLED;
                    }
                }
                send_reply(&lib, conn, reply);
                return DBUS_HANDLER_RESULT_HANDLED;
            } else if member == "GetAll" {
                let reply = (lib.new_method_return)(msg);
                let mut it = MessageIter::new();
                (lib.iter_init_append)(reply, &mut it);
                let mut arr = open_cont(&lib, &mut it, DBUS_TYPE_ARRAY, Some("{sv}"));
                // Name
                let mut de = open_cont(&lib, &mut arr, DBUS_TYPE_STRUCT, None);
                put_str(&mut de, DBUS_TYPE_STRING, "Name");
                let mut v = open_cont(&lib, &mut de, DBUS_TYPE_VARIANT, Some("s"));
                put_str(&mut v, DBUS_TYPE_STRING, &node.name);
                close_cont(&lib, &mut de, &mut v);
                close_cont(&lib, &mut arr, &mut de);
                // Description
                let mut de = open_cont(&lib, &mut arr, DBUS_TYPE_STRUCT, None);
                put_str(&mut de, DBUS_TYPE_STRING, "Description");
                let mut v = open_cont(&lib, &mut de, DBUS_TYPE_VARIANT, Some("s"));
                put_str(&mut v, DBUS_TYPE_STRING, &node.desc);
                close_cont(&lib, &mut de, &mut v);
                close_cont(&lib, &mut arr, &mut de);
                // Role
                let mut de = open_cont(&lib, &mut arr, DBUS_TYPE_STRUCT, None);
                put_str(&mut de, DBUS_TYPE_STRING, "Role");
                let mut v = open_cont(&lib, &mut de, DBUS_TYPE_VARIANT, Some("u"));
                put_u32(&mut v, node.role);
                close_cont(&lib, &mut de, &mut v);
                close_cont(&lib, &mut arr, &mut de);
                // Interfaces
                let mut de = open_cont(&lib, &mut arr, DBUS_TYPE_STRUCT, None);
                put_str(&mut de, DBUS_TYPE_STRING, "Interfaces");
                let mut v = open_cont(&lib, &mut de, DBUS_TYPE_VARIANT, Some("as"));
                put_str_array(&lib, &mut v, &ifaces_node(node));
                close_cont(&lib, &mut de, &mut v);
                close_cont(&lib, &mut arr, &mut de);
                // Parent
                let mut de = open_cont(&lib, &mut arr, DBUS_TYPE_STRUCT, None);
                put_str(&mut de, DBUS_TYPE_STRING, "Parent");
                let mut v = open_cont(&lib, &mut de, DBUS_TYPE_VARIANT, Some("(so)"));
                put_ref(&lib, &mut v, &parent.0, &parent.1);
                close_cont(&lib, &mut de, &mut v);
                close_cont(&lib, &mut arr, &mut de);
                // Children
                let mut de = open_cont(&lib, &mut arr, DBUS_TYPE_STRUCT, None);
                put_str(&mut de, DBUS_TYPE_STRING, "Children");
                let mut v = open_cont(&lib, &mut de, DBUS_TYPE_VARIANT, Some("a(so)"));
                put_children_array(&lib, &mut v, &kids);
                close_cont(&lib, &mut de, &mut v);
                close_cont(&lib, &mut arr, &mut de);
                // CharacterCount / CaretOffset（Text）
                let mut de = open_cont(&lib, &mut arr, DBUS_TYPE_STRUCT, None);
                put_str(&mut de, DBUS_TYPE_STRING, "CharacterCount");
                let mut v = open_cont(&lib, &mut de, DBUS_TYPE_VARIANT, Some("i"));
                let cc = node_text(node).chars().count() as i32;
                put_basic(&mut v, DBUS_TYPE_INT32, &cc as *const _ as *const c_void);
                close_cont(&lib, &mut de, &mut v);
                close_cont(&lib, &mut arr, &mut de);
                let mut de = open_cont(&lib, &mut arr, DBUS_TYPE_STRUCT, None);
                put_str(&mut de, DBUS_TYPE_STRING, "CaretOffset");
                let mut v = open_cont(&lib, &mut de, DBUS_TYPE_VARIANT, Some("i"));
                put_basic(&mut v, DBUS_TYPE_INT32, &node.caret as *const _ as *const c_void);
                close_cont(&lib, &mut de, &mut v);
                close_cont(&lib, &mut arr, &mut de);
                // NActions（Action）
                let mut de = open_cont(&lib, &mut arr, DBUS_TYPE_STRUCT, None);
                put_str(&mut de, DBUS_TYPE_STRING, "NActions");
                let mut v = open_cont(&lib, &mut de, DBUS_TYPE_VARIANT, Some("u"));
                put_u32(&mut v, if node.interactive { 1 } else { 0 });
                close_cont(&lib, &mut de, &mut v);
                close_cont(&lib, &mut arr, &mut de);
                close_cont(&lib, &mut it, &mut arr);
                send_reply(&lib, conn, reply);
                return DBUS_HANDLER_RESULT_HANDLED;
            } else if member == "Set" {
                send_err(&lib, conn, msg, "org.freedesktop.DBus.Error.PropertyReadOnly", "properties are read-only");
                return DBUS_HANDLER_RESULT_HANDLED;
            }
        }

        if iface == "org.a11y.atspi.Accessible" {
            match member.as_str() {
                "GetChildAtIndex" => {
                    let i = read_i32_arg(&lib, msg).unwrap_or(-1);
                    if i >= 0 && (i as usize) < kids.len() {
                        let reply = (lib.new_method_return)(msg);
                        let mut it = MessageIter::new();
                        (lib.iter_init_append)(reply, &mut it);
                        put_ref(&lib, &mut it, &kids[i as usize].0, &kids[i as usize].1);
                        send_reply(&lib, conn, reply);
                    } else {
                        send_err(&lib, conn, msg, "org.freedesktop.DBus.Error.InvalidArgs", "child index out of range");
                    }
                    return DBUS_HANDLER_RESULT_HANDLED;
                }
                "GetChildren" => {
                    let reply = (lib.new_method_return)(msg);
                    let mut it = MessageIter::new();
                    (lib.iter_init_append)(reply, &mut it);
                    put_children_array(&lib, &mut it, &kids);
                    send_reply(&lib, conn, reply);
                    return DBUS_HANDLER_RESULT_HANDLED;
                }
                "GetRole" => {
                    let reply = (lib.new_method_return)(msg);
                    let mut it = MessageIter::new();
                    (lib.iter_init_append)(reply, &mut it);
                    put_u32(&mut it, node.role);
                    send_reply(&lib, conn, reply);
                    return DBUS_HANDLER_RESULT_HANDLED;
                }
                "GetRoleName" | "GetLocalizedRoleName" => {
                    let reply = (lib.new_method_return)(msg);
                    let mut it = MessageIter::new();
                    (lib.iter_init_append)(reply, &mut it);
                    put_str(&mut it, DBUS_TYPE_STRING, node.role_name);
                    send_reply(&lib, conn, reply);
                    return DBUS_HANDLER_RESULT_HANDLED;
                }
                "GetState" => {
                    let reply = (lib.new_method_return)(msg);
                    let mut it = MessageIter::new();
                    (lib.iter_init_append)(reply, &mut it);
                    put_u32_array(&lib, &mut it, &[node.states[0], node.states[1]]);
                    send_reply(&lib, conn, reply);
                    return DBUS_HANDLER_RESULT_HANDLED;
                }
                "GetAttributes" => {
                    let reply = (lib.new_method_return)(msg);
                    let mut it = MessageIter::new();
                    (lib.iter_init_append)(reply, &mut it);
                    let mut arr = open_cont(&lib, &mut it, DBUS_TYPE_ARRAY, Some("{ss}"));
                    close_cont(&lib, &mut it, &mut arr);
                    send_reply(&lib, conn, reply);
                    return DBUS_HANDLER_RESULT_HANDLED;
                }
                "GetInterfaces" => {
                    let reply = (lib.new_method_return)(msg);
                    let mut it = MessageIter::new();
                    (lib.iter_init_append)(reply, &mut it);
                    put_str_array(&lib, &mut it, &ifaces_node(node));
                    send_reply(&lib, conn, reply);
                    return DBUS_HANDLER_RESULT_HANDLED;
                }
                _ => {}
            }
        }
        if iface == "org.a11y.atspi.Action" && node.interactive {
            match member.as_str() {
                "GetActions" => {
                    let reply = (lib.new_method_return)(msg);
                    let mut it = MessageIter::new();
                    (lib.iter_init_append)(reply, &mut it);
                    let mut arr = open_cont(&lib, &mut it, DBUS_TYPE_ARRAY, Some("(sss)"));
                    let mut st = open_cont(&lib, &mut arr, DBUS_TYPE_STRUCT, None);
                    put_str(&mut st, DBUS_TYPE_STRING, action_name(node));
                    put_str(&mut st, DBUS_TYPE_STRING, &node.name);
                    put_str(&mut st, DBUS_TYPE_STRING, "");
                    close_cont(&lib, &mut arr, &mut st);
                    close_cont(&lib, &mut it, &mut arr);
                    send_reply(&lib, conn, reply);
                    return DBUS_HANDLER_RESULT_HANDLED;
                }
                "DoAction" => {
                    let i = read_i32_arg(&lib, msg).unwrap_or(-1);
                    let ok = i == 0;
                    if ok {
                        if let Some(d) = node.dom_id {
                            if let Ok(mut q) = PENDING_ACTIONS.lock() {
                                q.push(d);
                            }
                        }
                    }
                    let reply = (lib.new_method_return)(msg);
                    let mut it = MessageIter::new();
                    (lib.iter_init_append)(reply, &mut it);
                    let bv: c_int = if ok { 1 } else { 0 };
                    put_basic(&mut it, b'b' as c_int, &bv as *const _ as *const c_void);
                    send_reply(&lib, conn, reply);
                    return DBUS_HANDLER_RESULT_HANDLED;
                }
                "GetActionName" | "GetLocalizedActionName" | "GetActionDescription" | "GetKeyBinding" => {
                    let i = read_i32_arg(&lib, msg).unwrap_or(-1);
                    let reply = (lib.new_method_return)(msg);
                    let mut it = MessageIter::new();
                    (lib.iter_init_append)(reply, &mut it);
                    let txt = if i != 0 {
                        ""
                    } else if member == "GetActionName" || member == "GetLocalizedActionName" {
                        action_name(node)
                    } else {
                        ""
                    };
                    put_str(&mut it, DBUS_TYPE_STRING, txt);
                    send_reply(&lib, conn, reply);
                    return DBUS_HANDLER_RESULT_HANDLED;
                }
                _ => {}
            }
        }
        if iface == "org.a11y.atspi.Text" && node.has_text {
            let text: Vec<char> = node_text(node).chars().collect();
            let n = text.len();
            let reply_s = |reply: *mut c_void, s: &str| {
                let mut it = MessageIter::new();
                (lib.iter_init_append)(reply, &mut it);
                put_str(&mut it, DBUS_TYPE_STRING, s);
                send_reply(&lib, conn, reply);
            };
            match member.as_str() {
                "GetText" => {
                    let start = read_i32_arg(&lib, msg).unwrap_or(0).max(0) as usize;
                    let raw_end = read_int_arg_n(&lib, msg, 1).unwrap_or(-1);
                    let end = if raw_end < 0 { n } else { (raw_end as usize).min(n) };
                    let end = end.max(start.min(n));
                    let s: String = text[start.min(n)..end].iter().collect();
                    reply_s((lib.new_method_return)(msg), &s);
                    return DBUS_HANDLER_RESULT_HANDLED;
                }
                "GetCharacterCount" => {
                    let reply = (lib.new_method_return)(msg);
                    let mut it = MessageIter::new();
                    (lib.iter_init_append)(reply, &mut it);
                    let c = n as i32;
                    put_basic(&mut it, DBUS_TYPE_INT32, &c as *const _ as *const c_void);
                    send_reply(&lib, conn, reply);
                    return DBUS_HANDLER_RESULT_HANDLED;
                }
                "GetCharacterAtOffset" => {
                    let off = read_i32_arg(&lib, msg).unwrap_or(-1);
                    let c = if off >= 0 && (off as usize) < n { text[off as usize] as i32 } else { -1 };
                    let reply = (lib.new_method_return)(msg);
                    let mut it = MessageIter::new();
                    (lib.iter_init_append)(reply, &mut it);
                    put_basic(&mut it, DBUS_TYPE_INT32, &c as *const _ as *const c_void);
                    send_reply(&lib, conn, reply);
                    return DBUS_HANDLER_RESULT_HANDLED;
                }
                "GetTextAtOffset" => {
                    let off = read_i32_arg(&lib, msg).unwrap_or(0).max(0) as usize;
                    let off = off.min(n);
                    let mut start = 0usize;
                    let mut end = n;
                    if off < n {
                        let is_space = |c: char| c.is_whitespace();
                        start = off;
                        while start > 0 && !is_space(text[start - 1]) { start -= 1; }
                        end = off;
                        while end < n && !is_space(text[end]) { end += 1; }
                        if start == end {
                            end = (off + 1).min(n);
                            start = off;
                        }
                    }
                    let s: String = text[start..end].iter().collect();
                    let reply = (lib.new_method_return)(msg);
                    let mut it = MessageIter::new();
                    (lib.iter_init_append)(reply, &mut it);
                    put_str(&mut it, DBUS_TYPE_STRING, &s);
                    let a = start as i32;
                    put_basic(&mut it, DBUS_TYPE_INT32, &a as *const _ as *const c_void);
                    let b = end as i32;
                    put_basic(&mut it, DBUS_TYPE_INT32, &b as *const _ as *const c_void);
                    send_reply(&lib, conn, reply);
                    return DBUS_HANDLER_RESULT_HANDLED;
                }
                "GetSelectionCount" => {
                    let reply = (lib.new_method_return)(msg);
                    let mut it = MessageIter::new();
                    (lib.iter_init_append)(reply, &mut it);
                    let c: i32 = if node.sel[1] > node.sel[0] { 1 } else { 0 };
                    put_basic(&mut it, DBUS_TYPE_INT32, &c as *const _ as *const c_void);
                    send_reply(&lib, conn, reply);
                    return DBUS_HANDLER_RESULT_HANDLED;
                }
                "GetCaretOffset" => {
                    let reply = (lib.new_method_return)(msg);
                    let mut it = MessageIter::new();
                    (lib.iter_init_append)(reply, &mut it);
                    let c: i32 = node.caret;
                    put_basic(&mut it, DBUS_TYPE_INT32, &c as *const _ as *const c_void);
                    send_reply(&lib, conn, reply);
                    return DBUS_HANDLER_RESULT_HANDLED;
                }
                "GetSelection" => {
                    let idx = read_i32_arg(&lib, msg).unwrap_or(0);
                    let ok = idx == 0 && node.sel[1] > node.sel[0];
                    let reply = (lib.new_method_return)(msg);
                    if ok {
                        let mut it = MessageIter::new();
                        (lib.iter_init_append)(reply, &mut it);
                        let a = node.sel[0];
                        let b = node.sel[1];
                        put_basic(&mut it, DBUS_TYPE_INT32, &a as *const _ as *const c_void);
                        put_basic(&mut it, DBUS_TYPE_INT32, &b as *const _ as *const c_void);
                        send_reply(&lib, conn, reply);
                    } else {
                        (lib.msg_unref)(reply);
                        send_err(&lib, conn, msg, "org.freedesktop.DBus.Error.InvalidArgs", "no such selection");
                    }
                    return DBUS_HANDLER_RESULT_HANDLED;
                }
                "AddSelection" | "SetSelection" => {
                    // SetSelection(sel_num, start, end)；AddSelection(start, end)（只支持单选，等价于设置唯一选区）
                    let (ok_range, start, end) = if member == "SetSelection" {
                        let num = read_int_arg_n(&lib, msg, 0).unwrap_or(-1);
                        (num == 0, read_int_arg_n(&lib, msg, 1).unwrap_or(0), read_int_arg_n(&lib, msg, 2).unwrap_or(0))
                    } else {
                        (true, read_int_arg_n(&lib, msg, 0).unwrap_or(0), read_int_arg_n(&lib, msg, 1).unwrap_or(0))
                    };
                    let ok = ok_range && node.editable && start >= 0 && end >= start && (end as usize) <= n;
                    if ok {
                        if let Some(d) = node.dom_id {
                            queue_edit(d, EditOp::SetSelection(start as usize, end as usize));
                        }
                    }
                    let reply = (lib.new_method_return)(msg);
                    let mut it = MessageIter::new();
                    (lib.iter_init_append)(reply, &mut it);
                    let bv: c_int = if ok { 1 } else { 0 };
                    put_basic(&mut it, b'b' as c_int, &bv as *const _ as *const c_void);
                    send_reply(&lib, conn, reply);
                    return DBUS_HANDLER_RESULT_HANDLED;
                }
                "RemoveSelection" => {
                    let idx = read_i32_arg(&lib, msg).unwrap_or(-1);
                    let ok = idx == 0 && node.editable;
                    if ok {
                        if let Some(d) = node.dom_id {
                            queue_edit(d, EditOp::SetCaret(node.caret.max(0) as usize));
                        }
                    }
                    let reply = (lib.new_method_return)(msg);
                    let mut it = MessageIter::new();
                    (lib.iter_init_append)(reply, &mut it);
                    let bv: c_int = if ok { 1 } else { 0 };
                    put_basic(&mut it, b'b' as c_int, &bv as *const _ as *const c_void);
                    send_reply(&lib, conn, reply);
                    return DBUS_HANDLER_RESULT_HANDLED;
                }
                "GetRangeExtents" => {
                    // 文本选区近似为节点矩形（不做逐字排版测量）
                    let [x, y, w, h] = node.extents;
                    let reply = (lib.new_method_return)(msg);
                    let mut it = MessageIter::new();
                    (lib.iter_init_append)(reply, &mut it);
                    for v in [x, y, w, h] {
                        put_basic(&mut it, DBUS_TYPE_INT32, &v as *const _ as *const c_void);
                    }
                    send_reply(&lib, conn, reply);
                    return DBUS_HANDLER_RESULT_HANDLED;
                }
                "SetCaretOffset" => {
                    let pos = read_i32_arg(&lib, msg).unwrap_or(-1);
                    let ok = node.editable && pos >= 0 && (pos as usize) <= n;
                    if ok {
                        if let Some(d) = node.dom_id {
                            queue_edit(d, EditOp::SetCaret(pos as usize));
                        }
                    }
                    let reply = (lib.new_method_return)(msg);
                    let mut it = MessageIter::new();
                    (lib.iter_init_append)(reply, &mut it);
                    let bv: c_int = if ok { 1 } else { 0 };
                    put_basic(&mut it, b'b' as c_int, &bv as *const _ as *const c_void);
                    send_reply(&lib, conn, reply);
                    return DBUS_HANDLER_RESULT_HANDLED;
                }
                "GetAttributes" | "GetDefaultAttributeSet" | "GetAllAttributes" => {
                    let reply = (lib.new_method_return)(msg);
                    let mut it = MessageIter::new();
                    (lib.iter_init_append)(reply, &mut it);
                    let mut arr = open_cont(&lib, &mut it, DBUS_TYPE_ARRAY, Some("{ss}"));
                    close_cont(&lib, &mut it, &mut arr);
                    send_reply(&lib, conn, reply);
                    return DBUS_HANDLER_RESULT_HANDLED;
                }
                "GetAttributeRun" => {
                    let off = read_i32_arg(&lib, msg).unwrap_or(0).max(0) as usize;
                    let reply = (lib.new_method_return)(msg);
                    let mut it = MessageIter::new();
                    (lib.iter_init_append)(reply, &mut it);
                    let mut arr = open_cont(&lib, &mut it, DBUS_TYPE_ARRAY, Some("{ss}"));
                    close_cont(&lib, &mut it, &mut arr);
                    let a = off as i32;
                    let b = n.saturating_sub(off) as i32;
                    put_basic(&mut it, DBUS_TYPE_INT32, &a as *const _ as *const c_void);
                    put_basic(&mut it, DBUS_TYPE_INT32, &b as *const _ as *const c_void);
                    send_reply(&lib, conn, reply);
                    return DBUS_HANDLER_RESULT_HANDLED;
                }
                _ => {}
            }
        }
        if iface == "org.a11y.atspi.EditableText" && node.editable {
            let bool_reply = |reply: *mut c_void, ok: bool| {
                let mut it = MessageIter::new();
                (lib.iter_init_append)(reply, &mut it);
                let bv: c_int = if ok { 1 } else { 0 };
                put_basic(&mut it, b'b' as c_int, &bv as *const _ as *const c_void);
                send_reply(&lib, conn, reply);
            };
            let cur: Vec<char> = node_text(node).chars().collect();
            match member.as_str() {
                "SetTextContents" => {
                    let s = read_str_arg(&lib, msg, 0).unwrap_or_default();
                    let ok = node.dom_id.is_some();
                    if let Some(d) = node.dom_id {
                        queue_edit(d, EditOp::SetText(s));
                    }
                    bool_reply((lib.new_method_return)(msg), ok);
                    return DBUS_HANDLER_RESULT_HANDLED;
                }
                "InsertText" => {
                    let pos = read_int_arg_n(&lib, msg, 0).unwrap_or(-1);
                    let s = read_str_arg(&lib, msg, 1).unwrap_or_default();
                    let ok = node.dom_id.is_some() && pos >= 0 && (pos as usize) <= cur.len();
                    if ok {
                        if let Some(d) = node.dom_id {
                            queue_edit(d, EditOp::Insert(pos as usize, s));
                        }
                    }
                    bool_reply((lib.new_method_return)(msg), ok);
                    return DBUS_HANDLER_RESULT_HANDLED;
                }
                "DeleteText" => {
                    let start = read_int_arg_n(&lib, msg, 0).unwrap_or(-1);
                    let end = read_int_arg_n(&lib, msg, 1).unwrap_or(-1);
                    let ok = node.dom_id.is_some() && start >= 0 && end >= start && (end as usize) <= cur.len();
                    if ok {
                        if let Some(d) = node.dom_id {
                            queue_edit(d, EditOp::Delete(start as usize, end as usize));
                        }
                    }
                    bool_reply((lib.new_method_return)(msg), ok);
                    return DBUS_HANDLER_RESULT_HANDLED;
                }
                // 剪贴板操作交给系统/会话层，读屏器走 Ctrl+C/X/V 即可
                "CopyText" | "CutText" | "PasteText" => {
                    bool_reply((lib.new_method_return)(msg), false);
                    return DBUS_HANDLER_RESULT_HANDLED;
                }
                _ => {}
            }
        }
        if iface == "org.a11y.atspi.Component" {
            let [ex, ey, ew, eh] = node.extents;
            let i32_reply = |reply: *mut c_void, vals: &[i32]| {
                let mut it = MessageIter::new();
                (lib.iter_init_append)(reply, &mut it);
                for v in vals {
                    let vv = *v;
                    put_basic(&mut it, DBUS_TYPE_INT32, &vv as *const i32 as *const c_void);
                }
                send_reply(&lib, conn, reply);
            };
            match member.as_str() {
                "Contains" => {
                    let x = read_int_arg_n(&lib, msg, 0).unwrap_or(-1);
                    let y = read_int_arg_n(&lib, msg, 1).unwrap_or(-1);
                    let hit = ew > 0 && eh > 0 && x >= ex && y >= ey && x < ex + ew && y < ey + eh;
                    let reply = (lib.new_method_return)(msg);
                    let mut it = MessageIter::new();
                    (lib.iter_init_append)(reply, &mut it);
                    let bv: c_int = if hit { 1 } else { 0 };
                    put_basic(&mut it, b'b' as c_int, &bv as *const _ as *const c_void);
                    send_reply(&lib, conn, reply);
                    return DBUS_HANDLER_RESULT_HANDLED;
                }
                "GetAccessibleAtPoint" => {
                    let x = read_int_arg_n(&lib, msg, 0).unwrap_or(-1);
                    let y = read_int_arg_n(&lib, msg, 1).unwrap_or(-1);
                    // 最深的、包含该点的节点（节点 id 按 DFS 前序分配，id 最大者最深）
                    let mut best: Option<usize> = None;
                    for (i, cand) in nodes.iter().enumerate() {
                        let [cx, cy, cw, ch] = cand.extents;
                        if cw > 0 && ch > 0 && x >= cx && y >= cy && x < cx + cw && y < cy + ch {
                            best = Some(i);
                        }
                    }
                    let hit = best.unwrap_or(0);
                    let reply = (lib.new_method_return)(msg);
                    let mut it = MessageIter::new();
                    (lib.iter_init_append)(reply, &mut it);
                    put_ref(&lib, &mut it, &bus, &node_path(hit));
                    send_reply(&lib, conn, reply);
                    return DBUS_HANDLER_RESULT_HANDLED;
                }
                "GetExtents" => {
                    i32_reply((lib.new_method_return)(msg), &[ex, ey, ew, eh]);
                    return DBUS_HANDLER_RESULT_HANDLED;
                }
                "GetPosition" => {
                    i32_reply((lib.new_method_return)(msg), &[ex, ey]);
                    return DBUS_HANDLER_RESULT_HANDLED;
                }
                "GetSize" => {
                    i32_reply((lib.new_method_return)(msg), &[ew, eh]);
                    return DBUS_HANDLER_RESULT_HANDLED;
                }
                "GetLayer" => {
                    let reply = (lib.new_method_return)(msg);
                    let mut it = MessageIter::new();
                    (lib.iter_init_append)(reply, &mut it);
                    put_u32(&mut it, 0); // ATSPI_LAYER_INVALID / 默认层
                    send_reply(&lib, conn, reply);
                    return DBUS_HANDLER_RESULT_HANDLED;
                }
                "GetMDIZOrder" => {
                    let reply = (lib.new_method_return)(msg);
                    let mut it = MessageIter::new();
                    (lib.iter_init_append)(reply, &mut it);
                    let v: i16 = 0;
                    put_basic(&mut it, b'n' as c_int, &v as *const _ as *const c_void);
                    send_reply(&lib, conn, reply);
                    return DBUS_HANDLER_RESULT_HANDLED;
                }
                "GetAlpha" => {
                    let reply = (lib.new_method_return)(msg);
                    let mut it = MessageIter::new();
                    (lib.iter_init_append)(reply, &mut it);
                    let v: f64 = 1.0;
                    put_basic(&mut it, b'd' as c_int, &v as *const _ as *const c_void);
                    send_reply(&lib, conn, reply);
                    return DBUS_HANDLER_RESULT_HANDLED;
                }
                "GrabFocus" => {
                    let ok = if let Some(d) = node.dom_id {
                        queue_edit(d, EditOp::GrabFocus);
                        true
                    } else {
                        false
                    };
                    let reply = (lib.new_method_return)(msg);
                    let mut it = MessageIter::new();
                    (lib.iter_init_append)(reply, &mut it);
                    let bv: c_int = if ok { 1 } else { 0 };
                    put_basic(&mut it, b'b' as c_int, &bv as *const _ as *const c_void);
                    send_reply(&lib, conn, reply);
                    return DBUS_HANDLER_RESULT_HANDLED;
                }
                _ => {}
            }
        }
        send_err(&lib, conn, msg, "org.freedesktop.DBus.Error.UnknownMethod", "unknown method");
        DBUS_HANDLER_RESULT_HANDLED
    }
}

/// 给 headless 测试/调试用：启动桥并一直停留（仅在 PRISM_A11Y_BRIDGE 打开时由 run() 调用）。
pub fn serve_forever() -> ! {
    start();
    loop {
        std::thread::sleep(std::time::Duration::from_secs(3600));
    }
}

// 让未使用的固定数组导入在非调试构建下不报警
#[allow(dead_code)]
fn _unused(_: c_int) -> c_int {
    DBUS_TYPE_ARRAY
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn atspi_paths_and_roles() {
        assert_eq!(path_to_id(ROOT_PATH), Some(0));
        assert_eq!(path_to_id("/org/a11y/atspi/accessible/42"), Some(42));
        assert_eq!(path_to_id("/org/a11y/atspi/accessible/x"), None);
        assert_eq!(node_path(0), ROOT_PATH.to_string());
        assert_eq!(node_path(7), "/org/a11y/atspi/accessible/7");
        assert_eq!(role_number("button"), (43, "push button"));
        assert_eq!(role_number("link"), (88, "link"));
        assert_eq!(role_number("textbox"), (79, "entry"));
        assert_eq!(role_number("no-such-role"), (67, "unknown"));
        assert!(is_interactive("button") && is_interactive("checkbox"));
        assert!(!is_interactive("heading"));
    }

    #[test]
    fn p12_component_text_editable_surface() {
        let n = Node {
            role: 79,
            role_name: "entry",
            name: "Search".into(),
            desc: String::new(),
            parent: Some(1),
            children: vec![],
            states: [0; 2],
            dom_id: Some(5),
            interactive: true,
            has_text: true,
            editable: true,
            extents: [10, 70, 200, 24],
            caret: 3,
            sel: [1, 3],
        };
        let ifs = ifaces_node(&n);
        assert!(ifs.contains(&"org.a11y.atspi.Component"));
        assert!(ifs.contains(&"org.a11y.atspi.Text"));
        assert!(ifs.contains(&"org.a11y.atspi.EditableText"));
        assert!(ifs.contains(&"org.a11y.atspi.Action"));
        // 入口的文本是它的值：值为空时 GetText 必须是空串，而不是标签名
        assert_eq!(node_text(&n), "");
        // 标题类节点仍然回退到名称
        let h = Node { role: 83, role_name: "heading", name: "Hello".into(), desc: String::new(), editable: false, has_text: true, interactive: false, ..n.clone() };
        assert_eq!(node_text(&h), "Hello");
        assert!(!ifaces_node(&h).contains(&"org.a11y.atspi.EditableText"));
        let mut on = n.clone();
        on.states[0] |= 1 << 4;
        assert!(state_bit(&on, 4));
        assert!(!state_bit(&n, 4));
    }
}
