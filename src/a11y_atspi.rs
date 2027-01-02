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
//! Interfaces、GetAttributes、Properties.Get/GetAll/Set、Introspect。
//! 未实现（如实说明）：Action 接口（DoAction 激活控件）、Component 接口（屏幕坐标
//! 与命中测试）、Text 接口、事件信号（StateChanged/NameChanged 等）与缓存。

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

fn flatten(n: &A11yNode, parent: Option<usize>, out: &mut Vec<Node>) -> usize {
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
    set(&mut states, 26, matches!(n.role.as_str(), "textbox" | "searchbox")); // single line
    if let Some(e) = n.expanded {
        set(&mut states, 9, true); // expandable
        set(&mut states, 10, e); // expanded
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
    });
    let mut kids = Vec::new();
    for c in &n.children {
        kids.push(flatten(c, Some(id), out));
    }
    out[id].children = kids;
    id
}

fn build_nodes(doc: &Doc) -> Vec<Node> {
    let mut out = Vec::new();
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
    });
    out[1].states[0] |= 1 << 8;
    out[1].states[0] |= 1 << 30;
    out[1].states[0] |= 1 << 25;
    let tree = a11y::tree(doc);
    let mut kids = Vec::new();
    for c in &tree.children {
        kids.push(flatten(c, Some(1), &mut out));
    }
    out[1].children = kids;
    out
}

/// 释放上一份快照（给分配的新节点注册 D-Bus 路径），并把当前页面的无障碍树发布给读屏器。
pub fn publish(doc: &Doc) {
    if std::env::var("PRISM_A11Y_BRIDGE").is_err() {
        return;
    }
    start();
    let nodes = build_nodes(doc);
    let n = nodes.len();
    if let Some(sh) = SHARED.get() {
        if let Ok(mut g) = sh.nodes.lock() {
            *g = nodes;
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
    v
}

fn node_text(node: &Node) -> String {
    if !node.desc.is_empty() {
        node.desc.clone()
    } else if node.role == 79 {
        node.name.clone()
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
    <method name="GetAttributes"><arg direction="in" type="i"/><arg direction="out" type="a{ss}"/></method>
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
                        let c: i32 = 0;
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
                "GetSelectionCount" | "GetCaretOffset" => {
                    let reply = (lib.new_method_return)(msg);
                    let mut it = MessageIter::new();
                    (lib.iter_init_append)(reply, &mut it);
                    let c: i32 = 0;
                    put_basic(&mut it, DBUS_TYPE_INT32, &c as *const _ as *const c_void);
                    send_reply(&lib, conn, reply);
                    return DBUS_HANDLER_RESULT_HANDLED;
                }
                "SetCaretOffset" => {
                    let reply = (lib.new_method_return)(msg);
                    let mut it = MessageIter::new();
                    (lib.iter_init_append)(reply, &mut it);
                    let bv: c_int = 0;
                    put_basic(&mut it, b'b' as c_int, &bv as *const _ as *const c_void);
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
}
