//! Prism 的 Windows 读屏桥：UI Automation（Narrator / 讲述人）服务端提供程序。
//!
//! 结构与 Linux AT-SPI（`a11y_atspi.rs`）、macOS NSAccessibility（`a11y_mac.rs`）同构：
//! 每帧把 `Doc` 的可访问性树拍成一份快照 `Vec<UiaNode>`，窗口收到 `WM_GETOBJECT`
//! 时用 `UiaReturnRawElementProvider` 把根元素（节点 0）交给 UIA Core；UIA 随后通过
//! 手写的 COM 接口表（`Elem` 的多个子接口）读取角色 / 名称 / 值 / 位置 / 子元素，
//! 并通过 `IInvokeProvider` / `IToggleProvider` / `IValueProvider` /
//! `ISelectionItemProvider` 把 Narrator 的操作排进队列，由 `Session::render` 下一帧
//! 写回 DOM。
//!
//! 接口 IID 全部取自 Windows SDK / MinGW-w64 的 `uiautomationcore.h`（不凭记忆写）。
//! 说明：`ITextProvider`（复杂文本范围）未实现，Narrator 读文本走 Name / Value 属性；
//! 本模块只在 Linux 上交叉编译验证（x86_64 / aarch64 两个 Windows 目标），没有在真实
//! Windows 上运行过，见 README 的“未完成 / 未验证”说明。

use crate::a11y::EditOp;
use crate::dom::Doc;
use std::ffi::c_void;
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::sync::{Mutex, OnceLock};

type Hr = i32;
const S_OK: Hr = 0;
const S_FALSE: Hr = 1;
#[allow(dead_code)]
const E_NOINTERFACE: Hr = 0x8000_4002u32 as i32;
const E_FAIL: Hr = 0x8000_4005u32 as i32;
const E_INVALIDARG: Hr = 0x8007_0057u32 as i32;

// ------------------------------------------------------------------ 常量（Windows SDK 数值）

const WM_GETOBJECT_LPARAM_ROOT: isize = -25; // UiaRootObjectId
const OBJID_CLIENT_LPARAM: isize = -4;

const PROVIDER_OPTIONS_SERVER_SIDE: i32 = 0x2;

// UIA 属性 ID（uiautomationclient.h）
const PROP_BOUNDING_RECT: i32 = 30001;
const PROP_CONTROL_TYPE: i32 = 30003;
const PROP_NAME: i32 = 30005;
const PROP_HAS_KEYBOARD_FOCUS: i32 = 30008;
const PROP_IS_KEYBOARD_FOCUSABLE: i32 = 30009;
const PROP_IS_ENABLED: i32 = 30010;
const PROP_IS_INVOKE_AVAILABLE: i32 = 30031;
const PROP_IS_SELITEM_AVAILABLE: i32 = 30036;
const PROP_IS_TOGGLE_AVAILABLE: i32 = 30041;
const PROP_IS_VALUE_AVAILABLE: i32 = 30043;
const PROP_VALUE_VALUE: i32 = 30045;
const PROP_VALUE_READONLY: i32 = 30046;
const PROP_SELITEM_IS_SELECTED: i32 = 30079;
const PROP_TOGGLE_STATE: i32 = 30086;

// UIA 控件模式 ID
const PAT_INVOKE: i32 = 10000;
const PAT_VALUE: i32 = 10002;
const PAT_SELITEM: i32 = 10010;
const PAT_TOGGLE: i32 = 10015;

// UIA 事件 ID
const EVENT_FOCUS_CHANGED: i32 = 20005;
const STRUCTURE_REORDERED: i32 = 5;

// UIA ControlType
const CT_BUTTON: i32 = 50000;
const CT_CHECKBOX: i32 = 50002;
const CT_COMBOBOX: i32 = 50003;
const CT_EDIT: i32 = 50004;
const CT_HYPERLINK: i32 = 50005;
const CT_IMAGE: i32 = 50006;
const CT_LISTITEM: i32 = 50007;
const CT_LIST: i32 = 50008;
const CT_MENU: i32 = 50009;
const CT_MENUBAR: i32 = 50010;
const CT_MENUITEM: i32 = 50011;
const CT_PROGRESSBAR: i32 = 50012;
const CT_RADIO: i32 = 50013;
const CT_SLIDER: i32 = 50015;
const CT_SPINNER: i32 = 50016;
const CT_TAB: i32 = 50018;
const CT_TABITEM: i32 = 50019;
const CT_TEXT: i32 = 50020;
const CT_TOOLBAR: i32 = 50021;
const CT_TREEITEM: i32 = 50024;
const CT_GROUP: i32 = 50026;
const CT_DATAITEM: i32 = 50029;
const CT_DOCUMENT: i32 = 50030;
const CT_PANE: i32 = 50033;
const CT_HEADERITEM: i32 = 50034;
const CT_TABLE: i32 = 50036;
const CT_SEPARATOR: i32 = 50038;

// VARTYPE
const VT_EMPTY: u16 = 0;
const VT_I4: u16 = 3;
const VT_R8: u16 = 5;
const VT_BSTR: u16 = 8;
const VT_BOOL: u16 = 11;
const VT_ARRAY_R8: u16 = 0x2000 | 5;

// ------------------------------------------------------------------ GUID / VARIANT / 结构

#[repr(C)]
#[derive(Clone, Copy, PartialEq, Eq)]
struct Guid {
    d1: u32,
    d2: u16,
    d3: u16,
    d4: [u8; 8],
}

const IID_IUNKNOWN: Guid = Guid { d1: 0, d2: 0, d3: 0, d4: [0xC0, 0, 0, 0, 0, 0, 0, 0x46] };
const IID_SIMPLE: Guid = Guid { d1: 0xd6dd68d1, d2: 0x86fd, d3: 0x4332, d4: [0x86, 0x66, 0x9a, 0xbe, 0xde, 0xa2, 0xd2, 0x4c] };
const IID_FRAGMENT: Guid = Guid { d1: 0xf7063da8, d2: 0x8359, d3: 0x439c, d4: [0x92, 0x97, 0xbb, 0xc5, 0x29, 0x9a, 0x7d, 0x87] };
const IID_ROOT: Guid = Guid { d1: 0x620ce2a5, d2: 0xab8f, d3: 0x40a9, d4: [0x86, 0xcb, 0xde, 0x3c, 0x75, 0x59, 0x9b, 0x58] };
const IID_INVOKE: Guid = Guid { d1: 0x54fcb24b, d2: 0xe18e, d3: 0x47a2, d4: [0xb4, 0xd3, 0xec, 0xcb, 0xe7, 0x75, 0x99, 0xa2] };
const IID_TOGGLE: Guid = Guid { d1: 0x56d00bd0, d2: 0xc4f4, d3: 0x433c, d4: [0xa8, 0x36, 0x1a, 0x52, 0xa5, 0x7e, 0x08, 0x92] };
const IID_VALUE: Guid = Guid { d1: 0xc7935180, d2: 0x6fb3, d3: 0x4201, d4: [0xb1, 0x74, 0x7d, 0xf7, 0x3a, 0xdb, 0xf6, 0x4a] };
const IID_SELITEM: Guid = Guid { d1: 0x2acad808, d2: 0xb2d4, d3: 0x452d, d4: [0xa4, 0x07, 0x91, 0xff, 0x1a, 0xd1, 0x67, 0xb2] };

/// Windows `VARIANT`（x64 为 24 字节：8 字节头 + 16 字节联合体）。
#[repr(C)]
#[derive(Clone, Copy)]
struct Variant {
    vt: u16,
    r1: u16,
    r2: u16,
    r3: u16,
    data: [u64; 2],
}

impl Variant {
    fn empty() -> Variant {
        Variant { vt: VT_EMPTY, r1: 0, r2: 0, r3: 0, data: [0, 0] }
    }
    fn boolean(v: bool) -> Variant {
        Variant { vt: VT_BOOL, r1: 0, r2: 0, r3: 0, data: [if v { 0xFFFF } else { 0 }, 0] }
    }
    fn i4(v: i32) -> Variant {
        Variant { vt: VT_I4, r1: 0, r2: 0, r3: 0, data: [v as u32 as u64, 0] }
    }
    fn bstr(p: *mut u16) -> Variant {
        Variant { vt: VT_BSTR, r1: 0, r2: 0, r3: 0, data: [p as usize as u64, 0] }
    }
    fn array_r8(p: *mut c_void) -> Variant {
        Variant { vt: VT_ARRAY_R8, r1: 0, r2: 0, r3: 0, data: [p as usize as u64, 0] }
    }
    fn bstr_ptr(&self) -> *mut u16 {
        if self.vt == VT_BSTR {
            self.data[0] as usize as *mut u16
        } else {
            std::ptr::null_mut()
        }
    }
}

#[repr(C)]
#[derive(Clone, Copy, Default)]
struct UiaRect {
    left: f64,
    top: f64,
    width: f64,
    height: f64,
}

#[repr(C)]
#[derive(Clone, Copy)]
struct Point {
    x: i32,
    y: i32,
}

// ------------------------------------------------------------------ FFI（UIAutomationCore / oleaut32 / user32）

#[link(name = "uiautomationcore")]
extern "system" {
    fn UiaReturnRawElementProvider(hwnd: *mut c_void, wparam: usize, lparam: isize, elprov: *mut c_void) -> isize;
    fn UiaRaiseAutomationEvent(provider: *mut c_void, id: i32) -> Hr;
    fn UiaRaiseAutomationPropertyChangedEvent(provider: *mut c_void, prop: i32, old: Variant, new: Variant) -> Hr;
    fn UiaRaiseStructureChangedEvent(provider: *mut c_void, kind: i32, runtime_id: *const i32, runtime_id_len: i32) -> Hr;
    fn UiaHostProviderFromHwnd(hwnd: *mut c_void, out: *mut *mut c_void) -> Hr;
}

#[link(name = "oleaut32")]
extern "system" {
    fn SysAllocStringLen(p: *const u16, len: u32) -> *mut u16;
    fn SysFreeString(b: *mut u16);
    fn SafeArrayCreateVector(vt: u16, lbound: i32, count: u32) -> *mut c_void;
    fn SafeArrayPutElement(psa: *mut c_void, idx: *const i32, pv: *const c_void) -> Hr;
}

#[link(name = "user32")]
extern "system" {
    fn ClientToScreen(hwnd: *mut c_void, pt: *mut Point) -> i32;
    fn SetFocus(hwnd: *mut c_void) -> *mut c_void;
}

// ------------------------------------------------------------------ 快照

#[derive(Clone)]
struct UiaNode {
    role: &'static str,
    kind: i32,
    label: String,
    value: String,
    children: Vec<usize>,
    parent: Option<usize>,
    /// 客户区坐标（左上角为原点，物理像素）：x, y, w, h
    extents: [i32; 4],
    press: bool,
    enabled: bool,
    editable: bool,
    checked: Option<bool>,
    focused: bool,
    dom: Option<usize>,
}

static SNAP: OnceLock<Mutex<Vec<UiaNode>>> = OnceLock::new();
static ELEMS: OnceLock<Mutex<Vec<usize>>> = OnceLock::new();
static PENDING_ACTS: OnceLock<Mutex<Vec<usize>>> = OnceLock::new();
static PENDING_EDITS: OnceLock<Mutex<Vec<(usize, EditOp)>>> = OnceLock::new();
static INSTALLED: AtomicBool = AtomicBool::new(false);
static HWND: AtomicUsize = AtomicUsize::new(0);

fn snap() -> &'static Mutex<Vec<UiaNode>> {
    SNAP.get_or_init(|| Mutex::new(Vec::new()))
}
fn elems() -> &'static Mutex<Vec<usize>> {
    ELEMS.get_or_init(|| Mutex::new(Vec::new()))
}
fn pending_acts() -> &'static Mutex<Vec<usize>> {
    PENDING_ACTS.get_or_init(|| Mutex::new(Vec::new()))
}
fn pending_edits() -> &'static Mutex<Vec<(usize, EditOp)>> {
    PENDING_EDITS.get_or_init(|| Mutex::new(Vec::new()))
}

fn snap_get(i: usize) -> Option<UiaNode> {
    snap().lock().ok().and_then(|g| g.get(i).cloned())
}

fn hwnd_ptr() -> *mut c_void {
    HWND.load(Ordering::SeqCst) as *mut c_void
}

/// 窗口创建后登记 HWND（读屏桥从这里开始工作）。
pub fn set_hwnd(hwnd: *mut c_void) {
    HWND.store(hwnd as usize, Ordering::SeqCst);
    INSTALLED.store(true, Ordering::SeqCst);
}

pub fn is_installed() -> bool {
    INSTALLED.load(Ordering::SeqCst)
}

/// Narrator 按下控件（Invoke / Toggle / Select）排队，Session 下一帧激活对应 DOM 节点。
pub fn drain_actions() -> Vec<usize> {
    pending_acts().lock().map(|mut g| std::mem::take(&mut *g)).unwrap_or_default()
}

/// Narrator 写值 / 聚焦排队，Session 下一帧写回 DOM。
pub fn drain_edits() -> Vec<(usize, EditOp)> {
    pending_edits().lock().map(|mut g| std::mem::take(&mut *g)).unwrap_or_default()
}

pub fn has_pending() -> bool {
    if pending_acts().lock().map(|g| !g.is_empty()).unwrap_or(false) {
        return true;
    }
    pending_edits().lock().map(|g| !g.is_empty()).unwrap_or(false)
}

/// 发布快照时附带的界面上下文（与 Linux / macOS 桥一致）。
#[derive(Default)]
pub struct Extras<'a> {
    pub root: Option<&'a crate::layout::LayoutBox>,
    pub scroll: f32,
    pub view: (f32, f32),
    pub field: Option<(usize, i32, Option<i32>)>,
}

// ------------------------------------------------------------------ 角色映射

fn control_type(role: &str) -> i32 {
    match role {
        "heading" => CT_TEXT,
        "paragraph" | "static" | "status" => CT_TEXT,
        "link" => CT_HYPERLINK,
        "button" => CT_BUTTON,
        "textbox" | "searchbox" => CT_EDIT,
        "checkbox" => CT_CHECKBOX,
        "radio" => CT_RADIO,
        "slider" => CT_SLIDER,
        "combobox" => CT_COMBOBOX,
        "spinbutton" => CT_SPINNER,
        "listbox" | "list" => CT_LIST,
        "menu" => CT_MENU,
        "menuitem" => CT_MENUITEM,
        "menubar" => CT_MENUBAR,
        "tab" => CT_TABITEM,
        "tablist" => CT_TAB,
        "toolbar" => CT_TOOLBAR,
        "separator" => CT_SEPARATOR,
        "progressbar" => CT_PROGRESSBAR,
        "listitem" => CT_LISTITEM,
        "treeitem" => CT_TREEITEM,
        "table" => CT_TABLE,
        "cell" | "rowheader" => CT_DATAITEM,
        "columnheader" => CT_HEADERITEM,
        "img" | "image" | "canvas" | "video" => CT_IMAGE,
        "dialog" | "alertdialog" | "alert" => CT_PANE,
        "document" => CT_DOCUMENT,
        _ => CT_GROUP,
    }
}

fn is_pressable(role: &str) -> bool {
    matches!(
        role,
        "link" | "button" | "checkbox" | "radio" | "slider" | "combobox" | "spinbutton" | "menuitem" | "tab"
    )
}

fn is_selectable(role: &str) -> bool {
    matches!(role, "radio" | "tab" | "listitem" | "menuitem" | "treeitem")
}

#[allow(unreachable_patterns)]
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

fn flatten(
    n: &crate::a11y::A11yNode,
    parent: Option<usize>,
    out: &mut Vec<UiaNode>,
    ex: &Extras,
    rects: &std::collections::HashMap<usize, [i32; 4]>,
) -> usize {
    let id = out.len();
    let role = n.role.as_str();
    let editable = matches!(role, "textbox" | "searchbox" | "spinbutton") && !n.disabled;
    let value = if editable {
        n.value.clone()
    } else {
        match role {
            "heading" | "paragraph" | "listitem" | "cell" | "columnheader" | "rowheader" | "static" => {
                if n.value.is_empty() {
                    n.name.clone()
                } else {
                    n.value.clone()
                }
            }
            "link" | "button" => n.name.clone(),
            _ => String::new(),
        }
    };
    let focused = ex.field.map(|(fd, _, _)| fd == n.node).unwrap_or(false);
    out.push(UiaNode {
        role: match role {
            "heading" => "heading",
            "paragraph" => "paragraph",
            "static" | "status" => "static",
            "link" => "link",
            "button" => "button",
            "textbox" => "textbox",
            "searchbox" => "searchbox",
            "checkbox" => "checkbox",
            "radio" => "radio",
            "slider" => "slider",
            "combobox" => "combobox",
            "spinbutton" => "spinbutton",
            "listbox" => "listbox",
            "list" => "list",
            "listitem" => "listitem",
            "treeitem" => "treeitem",
            "menu" => "menu",
            "menuitem" => "menuitem",
            "menubar" => "menubar",
            "tab" => "tab",
            "tablist" => "tablist",
            "toolbar" => "toolbar",
            "separator" => "separator",
            "progressbar" => "progressbar",
            "table" => "table",
            "cell" => "cell",
            "columnheader" => "columnheader",
            "rowheader" => "rowheader",
            "img" | "image" => "img",
            "canvas" => "canvas",
            "video" => "video",
            "dialog" | "alertdialog" | "alert" => "dialog",
            "document" => "document",
            _ => "other",
        },
        kind: control_type(role),
        label: n.name.clone(),
        value,
        children: Vec::new(),
        parent,
        extents: rects.get(&n.node).copied().unwrap_or([0, 0, 0, 0]),
        press: is_pressable(role) && !n.disabled,
        enabled: !n.disabled,
        editable,
        checked: n.checked,
        focused,
        dom: Some(n.node),
    });
    let mut kids = Vec::new();
    for c in &n.children {
        kids.push(flatten(c, Some(id), out, ex, rects));
    }
    out[id].children = kids;
    id
}

fn build(doc: &Doc, ex: &Extras) -> Vec<UiaNode> {
    let mut out: Vec<UiaNode> = Vec::new();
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
    // 0 = 根（窗口 / 应用容器，WM_GETOBJECT 返回它）
    out.push(UiaNode {
        role: "root",
        kind: CT_PANE,
        label: "Prism".into(),
        value: String::new(),
        children: vec![1],
        parent: None,
        extents: [0, 0, vw, vh],
        press: false,
        enabled: true,
        editable: false,
        checked: None,
        focused: false,
        dom: None,
    });
    let title = doc.find_tag("title").map(|t| crate::a11y::deep_text(doc, t)).unwrap_or_default();
    // 1 = 页面（Document）
    out.push(UiaNode {
        role: "document",
        kind: CT_DOCUMENT,
        label: title.clone(),
        value: String::new(),
        children: Vec::new(),
        parent: Some(0),
        extents: [0, tab_h, vw, (vh - tab_h).max(0)],
        press: false,
        enabled: true,
        editable: false,
        checked: None,
        focused: false,
        dom: None,
    });
    let tree = crate::a11y::tree(doc);
    let mut kids = Vec::new();
    for c in &tree.children {
        kids.push(flatten(c, Some(1), &mut out, ex, &rects));
    }
    out[1].children = kids;
    out
}

// ------------------------------------------------------------------ BSTR / SAFEARRAY 工具

unsafe fn make_bstr(s: &str) -> *mut u16 {
    let units: Vec<u16> = s.encode_utf16().collect();
    let p = if units.is_empty() { std::ptr::null::<u16>() } else { units.as_ptr() };
    SysAllocStringLen(p, units.len() as u32)
}

unsafe fn read_wide(p: *const u16) -> String {
    if p.is_null() {
        return String::new();
    }
    let mut len = 0usize;
    while *p.add(len) != 0 && len < 65536 {
        len += 1;
    }
    let units = std::slice::from_raw_parts(p, len);
    String::from_utf16_lossy(units)
}

unsafe fn rect_safearray(l: f64, t: f64, w: f64, h: f64) -> *mut c_void {
    let psa = SafeArrayCreateVector(VT_R8, 0, 4);
    if psa.is_null() {
        return std::ptr::null_mut();
    }
    let vals = [l, t, w, h];
    for (i, v) in vals.iter().enumerate() {
        let idx = i as i32;
        SafeArrayPutElement(psa, &idx, v as *const f64 as *const c_void);
    }
    psa
}

fn screen_rect(n: &UiaNode) -> (f64, f64, f64, f64) {
    let mut ox = 0i32;
    let mut oy = 0i32;
    let hwnd = hwnd_ptr();
    if !hwnd.is_null() {
        let mut pt = Point { x: 0, y: 0 };
        unsafe {
            if ClientToScreen(hwnd, &mut pt) != 0 {
                ox = pt.x;
                oy = pt.y;
            }
        }
    }
    (
        (ox + n.extents[0]) as f64,
        (oy + n.extents[1]) as f64,
        n.extents[2] as f64,
        n.extents[3] as f64,
    )
}

// ------------------------------------------------------------------ COM 对象

#[repr(C)]
struct SimpleVtbl {
    qi: unsafe extern "system" fn(*mut c_void, *const Guid, *mut *mut c_void) -> Hr,
    addref: unsafe extern "system" fn(*mut c_void) -> u32,
    release: unsafe extern "system" fn(*mut c_void) -> u32,
    get_provider_options: unsafe extern "system" fn(*mut c_void, *mut i32) -> Hr,
    get_pattern_provider: unsafe extern "system" fn(*mut c_void, i32, *mut *mut c_void) -> Hr,
    get_property_value: unsafe extern "system" fn(*mut c_void, i32, *mut Variant) -> Hr,
    get_host_raw_element_provider: unsafe extern "system" fn(*mut c_void, *mut *mut c_void) -> Hr,
}

#[repr(C)]
struct FragmentVtbl {
    qi: unsafe extern "system" fn(*mut c_void, *const Guid, *mut *mut c_void) -> Hr,
    addref: unsafe extern "system" fn(*mut c_void) -> u32,
    release: unsafe extern "system" fn(*mut c_void) -> u32,
    navigate: unsafe extern "system" fn(*mut c_void, i32, *mut *mut c_void) -> Hr,
    get_runtime_id: unsafe extern "system" fn(*mut c_void, *mut *mut c_void) -> Hr,
    get_bounding_rectangle: unsafe extern "system" fn(*mut c_void, *mut UiaRect) -> Hr,
    get_embedded_fragment_roots: unsafe extern "system" fn(*mut c_void, *mut *mut c_void) -> Hr,
    set_focus: unsafe extern "system" fn(*mut c_void) -> Hr,
    get_fragment_root: unsafe extern "system" fn(*mut c_void, *mut *mut c_void) -> Hr,
}

#[repr(C)]
struct RootVtbl {
    qi: unsafe extern "system" fn(*mut c_void, *const Guid, *mut *mut c_void) -> Hr,
    addref: unsafe extern "system" fn(*mut c_void) -> u32,
    release: unsafe extern "system" fn(*mut c_void) -> u32,
    element_provider_from_point: unsafe extern "system" fn(*mut c_void, f64, f64, *mut *mut c_void) -> Hr,
    get_focus: unsafe extern "system" fn(*mut c_void, *mut *mut c_void) -> Hr,
}

#[repr(C)]
struct InvokeVtbl {
    qi: unsafe extern "system" fn(*mut c_void, *const Guid, *mut *mut c_void) -> Hr,
    addref: unsafe extern "system" fn(*mut c_void) -> u32,
    release: unsafe extern "system" fn(*mut c_void) -> u32,
    invoke: unsafe extern "system" fn(*mut c_void) -> Hr,
}

#[repr(C)]
struct ToggleVtbl {
    qi: unsafe extern "system" fn(*mut c_void, *const Guid, *mut *mut c_void) -> Hr,
    addref: unsafe extern "system" fn(*mut c_void) -> u32,
    release: unsafe extern "system" fn(*mut c_void) -> u32,
    toggle: unsafe extern "system" fn(*mut c_void) -> Hr,
    get_toggle_state: unsafe extern "system" fn(*mut c_void, *mut i32) -> Hr,
}

#[repr(C)]
struct ValueVtbl {
    qi: unsafe extern "system" fn(*mut c_void, *const Guid, *mut *mut c_void) -> Hr,
    addref: unsafe extern "system" fn(*mut c_void) -> u32,
    release: unsafe extern "system" fn(*mut c_void) -> u32,
    set_value: unsafe extern "system" fn(*mut c_void, *const u16) -> Hr,
    get_value: unsafe extern "system" fn(*mut c_void, *mut *mut u16) -> Hr,
    get_is_read_only: unsafe extern "system" fn(*mut c_void, *mut i32) -> Hr,
}

#[repr(C)]
struct SelItemVtbl {
    qi: unsafe extern "system" fn(*mut c_void, *const Guid, *mut *mut c_void) -> Hr,
    addref: unsafe extern "system" fn(*mut c_void) -> u32,
    release: unsafe extern "system" fn(*mut c_void) -> u32,
    select: unsafe extern "system" fn(*mut c_void) -> Hr,
    add_to_selection: unsafe extern "system" fn(*mut c_void) -> Hr,
    remove_from_selection: unsafe extern "system" fn(*mut c_void) -> Hr,
    get_is_selected: unsafe extern "system" fn(*mut c_void, *mut i32) -> Hr,
    get_selection_container: unsafe extern "system" fn(*mut c_void, *mut *mut c_void) -> Hr,
}

/// 一个节点对应一个 `Elem`；每个 COM 接口是结构体里的一个字段（其值即该接口的 vtable 指针），
/// `QueryInterface` 返回字段地址，方法里再用 vtable 地址反推 `Elem` 首地址。
#[repr(C)]
struct Elem {
    simple: *const SimpleVtbl,
    fragment: *const FragmentVtbl,
    root: *const RootVtbl,
    invoke: *const InvokeVtbl,
    toggle: *const ToggleVtbl,
    value: *const ValueVtbl,
    selitem: *const SelItemVtbl,
    node: usize,
    refs: i32,
}

static SIMPLE_VTBL: SimpleVtbl = SimpleVtbl {
    qi: u_qi,
    addref: u_addref,
    release: u_release,
    get_provider_options: s_provider_options,
    get_pattern_provider: s_pattern_provider,
    get_property_value: s_property_value,
    get_host_raw_element_provider: s_host_raw,
};
static FRAGMENT_VTBL: FragmentVtbl = FragmentVtbl {
    qi: u_qi,
    addref: u_addref,
    release: u_release,
    navigate: f_navigate,
    get_runtime_id: f_runtime_id,
    get_bounding_rectangle: f_bounding_rectangle,
    get_embedded_fragment_roots: f_embedded_roots,
    set_focus: f_set_focus,
    get_fragment_root: f_fragment_root,
};
static ROOT_VTBL: RootVtbl = RootVtbl {
    qi: u_qi,
    addref: u_addref,
    release: u_release,
    element_provider_from_point: r_from_point,
    get_focus: r_get_focus,
};
static INVOKE_VTBL: InvokeVtbl = InvokeVtbl { qi: u_qi, addref: u_addref, release: u_release, invoke: i_invoke };
static TOGGLE_VTBL: ToggleVtbl = ToggleVtbl {
    qi: u_qi,
    addref: u_addref,
    release: u_release,
    toggle: t_toggle,
    get_toggle_state: t_state,
};
static VALUE_VTBL: ValueVtbl = ValueVtbl {
    qi: u_qi,
    addref: u_addref,
    release: u_release,
    set_value: v_set,
    get_value: v_get,
    get_is_read_only: v_readonly,
};
static SELITEM_VTBL: SelItemVtbl = SelItemVtbl {
    qi: u_qi,
    addref: u_addref,
    release: u_release,
    select: si_select,
    add_to_selection: si_add,
    remove_from_selection: si_remove,
    get_is_selected: si_selected,
    get_selection_container: si_container,
};

fn elem_ptr(i: usize) -> *mut Elem {
    let mutex = elems();
    let mut g = match mutex.lock() {
        Ok(g) => g,
        Err(p) => p.into_inner(),
    };
    while g.len() <= i {
        let node = g.len();
        let e = Box::new(Elem {
            simple: &SIMPLE_VTBL,
            fragment: &FRAGMENT_VTBL,
            root: &ROOT_VTBL,
            invoke: &INVOKE_VTBL,
            toggle: &TOGGLE_VTBL,
            value: &VALUE_VTBL,
            selitem: &SELITEM_VTBL,
            node,
            refs: 0,
        });
        g.push(Box::into_raw(e) as usize);
    }
    g[i] as *mut Elem
}

/// 从任一接口指针反推 `Elem` 首地址（各接口靠 vtable 地址区分）。
unsafe fn elem_of(iface: *mut c_void) -> *mut Elem {
    if iface.is_null() {
        return std::ptr::null_mut();
    }
    let vt = *(iface as *const usize);
    let base = iface as usize;
    if vt == &SIMPLE_VTBL as *const SimpleVtbl as usize {
        return base as *mut Elem;
    }
    let table: [(usize, usize); 6] = [
        (std::mem::offset_of!(Elem, fragment), &FRAGMENT_VTBL as *const FragmentVtbl as usize),
        (std::mem::offset_of!(Elem, root), &ROOT_VTBL as *const RootVtbl as usize),
        (std::mem::offset_of!(Elem, invoke), &INVOKE_VTBL as *const InvokeVtbl as usize),
        (std::mem::offset_of!(Elem, toggle), &TOGGLE_VTBL as *const ToggleVtbl as usize),
        (std::mem::offset_of!(Elem, value), &VALUE_VTBL as *const ValueVtbl as usize),
        (std::mem::offset_of!(Elem, selitem), &SELITEM_VTBL as *const SelItemVtbl as usize),
    ];
    for (off, v) in table {
        if vt == v && base >= off {
            return (base - off) as *mut Elem;
        }
    }
    std::ptr::null_mut()
}

/// 把节点 i 的某个接口（字段偏移 off）AddRef 后写到 out。
unsafe fn hand_out(i: usize, off: usize, out: *mut *mut c_void) -> Hr {
    if out.is_null() {
        return E_INVALIDARG;
    }
    *out = std::ptr::null_mut();
    let n = match snap_get(i) {
        Some(n) => n,
        None => return S_FALSE,
    };
    let _ = n;
    let p = elem_ptr(i);
    if p.is_null() {
        return E_FAIL;
    }
    (*p).refs += 1;
    *out = (p as usize + off) as *mut c_void;
    S_OK
}

// ---- IUnknown（所有接口共用同一组实现）

unsafe extern "system" fn u_qi(iface: *mut c_void, iid: *const Guid, out: *mut *mut c_void) -> Hr {
    if out.is_null() {
        return E_INVALIDARG;
    }
    *out = std::ptr::null_mut();
    let e = elem_of(iface);
    if e.is_null() || iid.is_null() {
        return E_NOINTERFACE;
    }
    let g = *iid;
    let n = snap_get((*e).node);
    let off: Option<usize> = if g == IID_IUNKNOWN || g == IID_SIMPLE {
        Some(0)
    } else if g == IID_FRAGMENT {
        Some(std::mem::offset_of!(Elem, fragment))
    } else if g == IID_ROOT {
        if (*e).node == 0 {
            Some(std::mem::offset_of!(Elem, root))
        } else {
            None
        }
    } else if g == IID_INVOKE {
        if n.as_ref().map(|x| x.press).unwrap_or(false) {
            Some(std::mem::offset_of!(Elem, invoke))
        } else {
            None
        }
    } else if g == IID_TOGGLE {
        if n.as_ref().and_then(|x| x.checked).is_some() {
            Some(std::mem::offset_of!(Elem, toggle))
        } else {
            None
        }
    } else if g == IID_VALUE {
        if n.as_ref().map(|x| x.editable).unwrap_or(false) {
            Some(std::mem::offset_of!(Elem, value))
        } else {
            None
        }
    } else if g == IID_SELITEM {
        if n.as_ref().map(|x| is_selectable(x.role)).unwrap_or(false) {
            Some(std::mem::offset_of!(Elem, selitem))
        } else {
            None
        }
    } else {
        None
    };
    match off {
        Some(o) => {
            (*e).refs += 1;
            *out = (e as usize + o) as *mut c_void;
            S_OK
        }
        None => E_NOINTERFACE,
    }
}

unsafe extern "system" fn u_addref(iface: *mut c_void) -> u32 {
    let e = elem_of(iface);
    if e.is_null() {
        return 0;
    }
    (*e).refs += 1;
    (*e).refs.max(0) as u32
}

unsafe extern "system" fn u_release(iface: *mut c_void) -> u32 {
    let e = elem_of(iface);
    if e.is_null() {
        return 0;
    }
    (*e).refs -= 1;
    if (*e).refs < 0 {
        (*e).refs = 0;
    }
    (*e).refs as u32
}

// ---- IRawElementProviderSimple

unsafe extern "system" fn s_provider_options(iface: *mut c_void, out: *mut i32) -> Hr {
    if iface.is_null() || out.is_null() {
        return E_INVALIDARG;
    }
    *out = PROVIDER_OPTIONS_SERVER_SIDE;
    S_OK
}

unsafe extern "system" fn s_pattern_provider(iface: *mut c_void, pattern: i32, out: *mut *mut c_void) -> Hr {
    if out.is_null() {
        return E_INVALIDARG;
    }
    *out = std::ptr::null_mut();
    let e = elem_of(iface);
    if e.is_null() {
        return E_INVALIDARG;
    }
    let n = match snap_get((*e).node) {
        Some(n) => n,
        None => return S_OK,
    };
    let off = match pattern {
        PAT_INVOKE if n.press => Some(std::mem::offset_of!(Elem, invoke)),
        PAT_TOGGLE if n.checked.is_some() => Some(std::mem::offset_of!(Elem, toggle)),
        PAT_VALUE if n.editable => Some(std::mem::offset_of!(Elem, value)),
        PAT_SELITEM if is_selectable(n.role) => Some(std::mem::offset_of!(Elem, selitem)),
        _ => None,
    };
    if let Some(o) = off {
        (*e).refs += 1;
        *out = (e as usize + o) as *mut c_void;
    }
    S_OK
}

unsafe extern "system" fn s_property_value(iface: *mut c_void, prop: i32, out: *mut Variant) -> Hr {
    if out.is_null() {
        return E_INVALIDARG;
    }
    std::ptr::write(out, Variant::empty());
    let e = elem_of(iface);
    if e.is_null() {
        return E_INVALIDARG;
    }
    let n = match snap_get((*e).node) {
        Some(n) => n,
        None => return S_OK,
    };
    match prop {
        PROP_CONTROL_TYPE => *out = Variant::i4(n.kind),
        PROP_NAME => *out = Variant::bstr(make_bstr(&n.label)),
        PROP_BOUNDING_RECT => {
            let (l, t, w, h) = screen_rect(&n);
            let psa = rect_safearray(l, t, w, h);
            if !psa.is_null() {
                *out = Variant::array_r8(psa);
            }
        }
        PROP_IS_ENABLED => *out = Variant::boolean(n.enabled),
        PROP_IS_KEYBOARD_FOCUSABLE => *out = Variant::boolean(n.press || n.editable || is_selectable(n.role)),
        PROP_HAS_KEYBOARD_FOCUS => *out = Variant::boolean(n.focused),
        PROP_VALUE_VALUE => {
            if n.editable {
                *out = Variant::bstr(make_bstr(&n.value));
            }
        }
        PROP_VALUE_READONLY => {
            if n.editable {
                *out = Variant::boolean(false);
            }
        }
        PROP_IS_INVOKE_AVAILABLE => *out = Variant::boolean(n.press),
        PROP_IS_TOGGLE_AVAILABLE => *out = Variant::boolean(n.checked.is_some()),
        PROP_IS_VALUE_AVAILABLE => *out = Variant::boolean(n.editable),
        PROP_IS_SELITEM_AVAILABLE => *out = Variant::boolean(is_selectable(n.role)),
        PROP_TOGGLE_STATE => {
            if let Some(c) = n.checked {
                *out = Variant::i4(if c { 1 } else { 0 });
            }
        }
        PROP_SELITEM_IS_SELECTED => {
            if is_selectable(n.role) {
                *out = Variant::boolean(n.focused);
            }
        }
        _ => {}
    }
    S_OK
}

unsafe extern "system" fn s_host_raw(iface: *mut c_void, out: *mut *mut c_void) -> Hr {
    if out.is_null() {
        return E_INVALIDARG;
    }
    *out = std::ptr::null_mut();
    let e = elem_of(iface);
    if e.is_null() {
        return E_INVALIDARG;
    }
    if (*e).node == 0 {
        let hwnd = hwnd_ptr();
        if !hwnd.is_null() {
            return UiaHostProviderFromHwnd(hwnd, out);
        }
    }
    S_OK
}

// ---- IRawElementProviderFragment

unsafe extern "system" fn f_navigate(iface: *mut c_void, dir: i32, out: *mut *mut c_void) -> Hr {
    if out.is_null() {
        return E_INVALIDARG;
    }
    *out = std::ptr::null_mut();
    let e = elem_of(iface);
    if e.is_null() {
        return E_INVALIDARG;
    }
    let i = (*e).node;
    let (me, parent, children, parent_children) = match snap().lock() {
        Ok(g) => match g.get(i) {
            Some(n) => {
                let sibs = n
                    .parent
                    .and_then(|p| g.get(p))
                    .map(|p| p.children.clone())
                    .unwrap_or_default();
                (Some(i), n.parent, n.children.clone(), sibs)
            }
            None => (None, None, Vec::new(), Vec::new()),
        },
        Err(_) => (None, None, Vec::new(), Vec::new()),
    };
    if me.is_none() {
        return S_FALSE;
    }
    let target: Option<usize> = match dir {
        0 => parent,
        1 => {
            let pos = parent_children.iter().position(|&x| x == i);
            pos.and_then(|p| parent_children.get(p + 1).copied())
        }
        2 => {
            let pos = parent_children.iter().position(|&x| x == i);
            pos.and_then(|p| if p > 0 { parent_children.get(p - 1).copied() } else { None })
        }
        3 => children.first().copied(),
        4 => children.last().copied(),
        _ => None,
    };
    match target {
        Some(t) => hand_out(t, std::mem::offset_of!(Elem, fragment), out),
        None => S_FALSE,
    }
}

unsafe extern "system" fn f_runtime_id(iface: *mut c_void, out: *mut *mut c_void) -> Hr {
    if out.is_null() {
        return E_INVALIDARG;
    }
    *out = std::ptr::null_mut();
    let e = elem_of(iface);
    if e.is_null() {
        return E_INVALIDARG;
    }
    let psa = SafeArrayCreateVector(VT_I4, 0, 2);
    if psa.is_null() {
        return E_FAIL;
    }
    let rid: [i32; 2] = [42, ((*e).node as i32) + 1];
    for (k, v) in rid.iter().enumerate() {
        let idx = k as i32;
        SafeArrayPutElement(psa, &idx, v as *const i32 as *const c_void);
    }
    *out = psa;
    S_OK
}

unsafe extern "system" fn f_bounding_rectangle(iface: *mut c_void, out: *mut UiaRect) -> Hr {
    if out.is_null() {
        return E_INVALIDARG;
    }
    let e = elem_of(iface);
    if e.is_null() {
        return E_INVALIDARG;
    }
    let n = match snap_get((*e).node) {
        Some(n) => n,
        None => return S_FALSE,
    };
    let (l, t, w, h) = screen_rect(&n);
    *out = UiaRect { left: l, top: t, width: w, height: h };
    S_OK
}

unsafe extern "system" fn f_embedded_roots(_iface: *mut c_void, out: *mut *mut c_void) -> Hr {
    if out.is_null() {
        return E_INVALIDARG;
    }
    *out = std::ptr::null_mut();
    S_FALSE
}

unsafe extern "system" fn f_set_focus(iface: *mut c_void) -> Hr {
    let e = elem_of(iface);
    if e.is_null() {
        return E_INVALIDARG;
    }
    let i = (*e).node;
    if i == 0 {
        let hwnd = hwnd_ptr();
        if !hwnd.is_null() {
            SetFocus(hwnd);
        }
        return S_OK;
    }
    if let Some(n) = snap_get(i) {
        if let Some(dom) = n.dom {
            if let Ok(mut g) = pending_edits().lock() {
                g.push((dom, EditOp::GrabFocus));
                return S_OK;
            }
        }
    }
    S_OK
}

unsafe extern "system" fn f_fragment_root(_iface: *mut c_void, out: *mut *mut c_void) -> Hr {
    hand_out(0, std::mem::offset_of!(Elem, root), out)
}

// ---- IRawElementProviderFragmentRoot

unsafe extern "system" fn r_from_point(_iface: *mut c_void, x: f64, y: f64, out: *mut *mut c_void) -> Hr {
    if out.is_null() {
        return E_INVALIDARG;
    }
    *out = std::ptr::null_mut();
    let mut ox = 0i32;
    let mut oy = 0i32;
    let hwnd = hwnd_ptr();
    if !hwnd.is_null() {
        let mut pt = Point { x: 0, y: 0 };
        if ClientToScreen(hwnd, &mut pt) != 0 {
            ox = pt.x;
            oy = pt.y;
        }
    }
    let lx = (x - ox as f64).round() as i32;
    let ly = (y - oy as f64).round() as i32;
    let mut hit: Option<usize> = None;
    if let Ok(g) = snap().lock() {
        // 后序（子节点总排在父节点之后）取最深的包含点节点
        for (i, n) in g.iter().enumerate().skip(1) {
            let r = n.extents;
            if lx >= r[0] && ly >= r[1] && lx < r[0] + r[2] && ly < r[1] + r[3] {
                hit = Some(i);
            }
        }
    }
    match hit {
        Some(i) => hand_out(i, 0, out),
        None => hand_out(0, 0, out),
    }
}

unsafe extern "system" fn r_get_focus(_iface: *mut c_void, out: *mut *mut c_void) -> Hr {
    if out.is_null() {
        return E_INVALIDARG;
    }
    *out = std::ptr::null_mut();
    let mut hit: Option<usize> = None;
    if let Ok(g) = snap().lock() {
        for (i, n) in g.iter().enumerate() {
            if n.focused && n.dom.is_some() {
                hit = Some(i);
            }
        }
    }
    match hit {
        Some(i) => hand_out(i, 0, out),
        None => S_FALSE,
    }
}

// ---- IInvokeProvider

unsafe extern "system" fn i_invoke(iface: *mut c_void) -> Hr {
    let e = elem_of(iface);
    if e.is_null() {
        return E_INVALIDARG;
    }
    let n = match snap_get((*e).node) {
        Some(n) => n,
        None => return E_FAIL,
    };
    match n.dom {
        Some(dom) => {
            if let Ok(mut g) = pending_acts().lock() {
                g.push(dom);
                S_OK
            } else {
                E_FAIL
            }
        }
        None => E_FAIL,
    }
}

// ---- IToggleProvider

unsafe extern "system" fn t_toggle(iface: *mut c_void) -> Hr {
    i_invoke(iface)
}

unsafe extern "system" fn t_state(iface: *mut c_void, out: *mut i32) -> Hr {
    if out.is_null() {
        return E_INVALIDARG;
    }
    let e = elem_of(iface);
    if e.is_null() {
        return E_INVALIDARG;
    }
    let n = match snap_get((*e).node) {
        Some(n) => n,
        None => return E_FAIL,
    };
    *out = match n.checked {
        Some(true) => 1, // ToggleState_On
        _ => 0,          // ToggleState_Off
    };
    S_OK
}

// ---- IValueProvider

unsafe extern "system" fn v_set(iface: *mut c_void, val: *const u16) -> Hr {
    let e = elem_of(iface);
    if e.is_null() {
        return E_INVALIDARG;
    }
    let n = match snap_get((*e).node) {
        Some(n) => n,
        None => return E_FAIL,
    };
    if !n.editable {
        return E_FAIL;
    }
    let text = read_wide(val);
    match n.dom {
        Some(dom) => {
            if let Ok(mut g) = pending_edits().lock() {
                g.push((dom, EditOp::SetText(text)));
                S_OK
            } else {
                E_FAIL
            }
        }
        None => E_FAIL,
    }
}

unsafe extern "system" fn v_get(iface: *mut c_void, out: *mut *mut u16) -> Hr {
    if out.is_null() {
        return E_INVALIDARG;
    }
    *out = std::ptr::null_mut();
    let e = elem_of(iface);
    if e.is_null() {
        return E_INVALIDARG;
    }
    let n = match snap_get((*e).node) {
        Some(n) => n,
        None => return S_FALSE,
    };
    *out = make_bstr(&n.value);
    S_OK
}

unsafe extern "system" fn v_readonly(iface: *mut c_void, out: *mut i32) -> Hr {
    if out.is_null() {
        return E_INVALIDARG;
    }
    let e = elem_of(iface);
    if e.is_null() {
        return E_INVALIDARG;
    }
    let n = match snap_get((*e).node) {
        Some(n) => n,
        None => return E_FAIL,
    };
    *out = if n.editable { 0 } else { 1 };
    S_OK
}

// ---- ISelectionItemProvider

unsafe extern "system" fn si_select(iface: *mut c_void) -> Hr {
    f_set_focus(iface)
}

unsafe extern "system" fn si_add(_iface: *mut c_void) -> Hr {
    S_OK
}

unsafe extern "system" fn si_remove(_iface: *mut c_void) -> Hr {
    S_OK
}

unsafe extern "system" fn si_selected(iface: *mut c_void, out: *mut i32) -> Hr {
    if out.is_null() {
        return E_INVALIDARG;
    }
    let e = elem_of(iface);
    if e.is_null() {
        return E_INVALIDARG;
    }
    let n = match snap_get((*e).node) {
        Some(n) => n,
        None => return E_FAIL,
    };
    *out = if n.focused { 1 } else { 0 };
    S_OK
}

unsafe extern "system" fn si_container(iface: *mut c_void, out: *mut *mut c_void) -> Hr {
    if out.is_null() {
        return E_INVALIDARG;
    }
    *out = std::ptr::null_mut();
    let e = elem_of(iface);
    if e.is_null() {
        return E_INVALIDARG;
    }
    let n = match snap_get((*e).node) {
        Some(n) => n,
        None => return S_FALSE,
    };
    match n.parent {
        Some(p) => hand_out(p, 0, out),
        None => S_FALSE,
    }
}

// ------------------------------------------------------------------ WM_GETOBJECT / 发布 / 事件

/// 窗口过程收到 `WM_GETOBJECT` 时调用；返回 `Some(lresult)` 表示已交给 UIA。
pub fn on_wm_getobject(hwnd: *mut c_void, wparam: usize, lparam: isize) -> Option<isize> {
    if lparam != WM_GETOBJECT_LPARAM_ROOT && lparam != OBJID_CLIENT_LPARAM {
        return None;
    }
    if hwnd.is_null() {
        return None;
    }
    HWND.store(hwnd as usize, Ordering::SeqCst);
    INSTALLED.store(true, Ordering::SeqCst);
    unsafe {
        let p = elem_ptr(0);
        (*p).refs += 1;
        let r = UiaReturnRawElementProvider(hwnd, wparam, lparam, p as *mut c_void);
        Some(r)
    }
}

/// 每帧渲染开头 / 处理完操作后调用（主线程）：更新快照并向 Narrator 发变化事件。
pub fn publish_with(doc: &Doc, ex: &Extras) {
    if !INSTALLED.load(Ordering::SeqCst) || hwnd_ptr().is_null() {
        return;
    }
    let new = build(doc, ex);
    let old: Vec<UiaNode> = match snap().lock() {
        Ok(mut g) => std::mem::replace(&mut *g, new.clone()),
        Err(_) => return,
    };
    unsafe {
        emit_changes(&old, &new);
    }
}

unsafe fn raise_prop(i: usize, prop: i32, ov: Variant, nv: Variant) {
    if snap_get(i).is_none() {
        return;
    }
    let p = elem_ptr(i) as *mut c_void;
    if p.is_null() {
        return;
    }
    UiaRaiseAutomationPropertyChangedEvent(p, prop, ov, nv);
    // UIA 同步拷贝事件参数，返回后由我们释放 BSTR
    let a = ov.bstr_ptr();
    if !a.is_null() {
        SysFreeString(a);
    }
    let b = nv.bstr_ptr();
    if !b.is_null() {
        SysFreeString(b);
    }
}

unsafe fn emit_changes(old: &[UiaNode], new: &[UiaNode]) {
    if old.is_empty() {
        return;
    }
    let n = old.len().min(new.len());
    for i in 0..n {
        let (o, w) = (&old[i], &new[i]);
        if o.value != w.value {
            let ov = Variant::bstr(make_bstr(&o.value));
            let nv = Variant::bstr(make_bstr(&w.value));
            raise_prop(i, PROP_VALUE_VALUE, ov, nv);
        }
        if o.label != w.label {
            let ov = Variant::bstr(make_bstr(&o.label));
            let nv = Variant::bstr(make_bstr(&w.label));
            raise_prop(i, PROP_NAME, ov, nv);
        }
        if o.checked != w.checked {
            raise_prop(i, PROP_TOGGLE_STATE, Variant::i4(0), Variant::i4(0));
        }
        if !o.focused && w.focused {
            let p = elem_ptr(i) as *mut c_void;
            if !p.is_null() {
                UiaRaiseAutomationEvent(p, EVENT_FOCUS_CHANGED);
            }
        }
    }
    if old.len() != new.len() {
        let p = elem_ptr(1) as *mut c_void;
        if !p.is_null() {
            UiaRaiseStructureChangedEvent(p, STRUCTURE_REORDERED, std::ptr::null(), 0);
        }
    }
}

// 编译期自查：VARIANT 必须是 24 字节（x64），否则事件 API 的按值传参会对不上。
const _: [(); 24] = [(); std::mem::size_of::<Variant>()];
const _: [(); 16] = [(); std::mem::size_of::<Guid>()];
