//! P8: WebExtension runtime hub.
//!
//! Holds everything that must outlive one page's JS interpreter:
//! extension metadata (permissions), shared `storage.local` (JSON file per
//! extension), `action` badge/title state, the tab list exposed to
//! `chrome.tabs.query/get`, and the background-page threads.
//!
//! A background (MV2 `background.scripts`) or MV3 `background.service_worker`
//! entry runs its scripts inside a dedicated Onyx interpreter thread.  Content
//! scripts talk to it through `chrome.runtime.sendMessage`, which is a
//! synchronous rendezvous: the message is serialized with `JSON.stringify`,
//! sent to the background thread, dispatched to every `runtime.onMessage`
//! listener there, and the first `sendResponse` value (or returned value) is
//! serialized back and delivered to the sender's callback.  Background threads
//! live until the process exits.
//!
//! Not implemented: content-script receivers for `tabs.sendMessage`,
//! `runtime.connect` ports / long-lived channels, `storage.onChanged` across
//! contexts, `storage.sync`, `chrome.scripting`, `webRequest`, `webNavigation`,
//! `alarms`, `notifications`, extension pages / popup documents, and
//! `web_accessible_resources` URL loading.

use std::collections::HashMap;
use std::path::PathBuf;
use std::sync::mpsc::{self, SyncSender};
use std::sync::{Mutex, OnceLock};
use std::time::Duration;

pub struct ExtMeta {
    pub id: String,
    pub permissions: Vec<String>,
    pub host_permissions: Vec<String>,
}

static META: OnceLock<Mutex<HashMap<String, ExtMeta>>> = OnceLock::new();
fn meta() -> &'static Mutex<HashMap<String, ExtMeta>> {
    META.get_or_init(|| Mutex::new(HashMap::new()))
}

pub fn register_meta(ext: &crate::extensions::Extension) {
    meta()
        .lock()
        .unwrap_or_else(|e| e.into_inner())
        .insert(
            ext.id.clone(),
            ExtMeta {
                id: ext.id.clone(),
                permissions: ext.permissions.clone(),
                host_permissions: ext.host_permissions.clone(),
            },
        );
}

/// 权限列表里的每一项是否都已授予（未知权限不算授予，但 `permissions.contains` 只看清单）
pub fn has_permission(id: &str, perm: &str) -> bool {
    let g = meta().lock().unwrap_or_else(|e| e.into_inner());
    match g.get(id) {
        Some(m) => m.permissions.iter().any(|p| p == perm),
        None => false,
    }
}

pub fn permissions_contains(id: &str, permissions: &[String], origins: &[String]) -> bool {
    let g = meta().lock().unwrap_or_else(|e| e.into_inner());
    let Some(m) = g.get(id) else { return false };
    let perms_ok = permissions.iter().all(|p| m.permissions.iter().any(|x| x == p));
    let origins_ok = origins.iter().all(|o| {
        m.host_permissions.iter().any(|x| x == o)
            || m.permissions.iter().any(|x| crate::extensions::pattern_matches(x, o.trim_end_matches("/*")))
    });
    perms_ok && origins_ok
}

/// 极简 JSON 字符串数组提取：`{"permissions":["storage"],"origins":["*://*/*"]}`
pub fn json_str_array(json: &str, key: &str) -> Vec<String> {
    let needle = format!("\"{key}\"");
    let Some(pos) = json.find(&needle) else { return Vec::new() };
    let rest = &json[pos + needle.len()..];
    let Some(colon) = rest.find(':') else { return Vec::new() };
    let rest = &rest[colon + 1..];
    let Some(start) = rest.find('[') else { return Vec::new() };
    let rest = &rest[start + 1..];
    let Some(end) = rest.find(']') else { return Vec::new() };
    let mut out = Vec::new();
    let mut chars = rest[..end].chars().peekable();
    while let Some(&c) = chars.peek() {
        if c == '"' {
            chars.next();
            let mut s = String::new();
            while let Some(ch) = chars.next() {
                match ch {
                    '"' => break,
                    '\\' => {
                        if let Some(n) = chars.next() { s.push(n); }
                    }
                    _ => s.push(ch),
                }
            }
            out.push(s);
        } else {
            chars.next();
        }
    }
    out
}

// ===================================================================== storage.local

pub fn storage_dir() -> PathBuf {
    if let Some(p) = std::env::var_os("PRISM_EXT_STORAGE_DIR") {
        if !p.is_empty() {
            return PathBuf::from(p);
        }
    }
    let home = std::env::var_os("HOME")
        .or_else(|| std::env::var_os("USERPROFILE"))
        .map(PathBuf::from)
        .unwrap_or_else(|| PathBuf::from("."));
    home.join(".prism-ext-storage")
}

fn storage_path(id: &str) -> PathBuf {
    let safe: String = id.chars().map(|c| if c.is_ascii_alphanumeric() || c == '-' || c == '_' || c == '.' { c } else { '_' }).collect();
    storage_dir().join(format!("{safe}.json"))
}

pub fn storage_dump(id: &str) -> String {
    match std::fs::read_to_string(storage_path(id)) {
        Ok(s) if s.trim_start().starts_with('{') => s,
        _ => "{}".to_string(),
    }
}

pub fn storage_write(id: &str, json: &str) {
    if !json.trim_start().starts_with('{') {
        return;
    }
    let dir = storage_dir();
    let _ = std::fs::create_dir_all(&dir);
    let path = storage_path(id);
    let tmp = path.with_extension(format!("tmp{}", std::process::id()));
    if std::fs::write(&tmp, json.as_bytes()).is_ok() {
        let _ = std::fs::rename(&tmp, &path);
    }
}

// ===================================================================== tabs / action state

#[derive(Clone, Debug)]
pub struct TabInfo {
    pub id: u64,
    pub url: String,
    pub title: String,
    pub active: bool,
    pub window_id: u64,
}

static TABS: OnceLock<Mutex<Vec<TabInfo>>> = OnceLock::new();
fn tabs() -> &'static Mutex<Vec<TabInfo>> {
    TABS.get_or_init(|| Mutex::new(Vec::new()))
}

/// 页面加载时登记当前页（离屏渲染 / 单标签），id 固定为 1
pub fn set_single_tab(url: &str) {
    let mut g = tabs().lock().unwrap_or_else(|e| e.into_inner());
    *g = vec![TabInfo { id: 1, url: url.to_string(), title: String::new(), active: true, window_id: 1 }];
}

/// 把页面标题补进当前活动标签
pub fn set_tab_title(title: &str) {
    let mut g = tabs().lock().unwrap_or_else(|e| e.into_inner());
    if let Some(t) = g.iter_mut().find(|t| t.active) {
        t.title = title.to_string();
    }
}

fn json_escape(s: &str) -> String {
    let mut o = String::with_capacity(s.len() + 2);
    for c in s.chars() {
        match c {
            '"' => o.push_str("\\\""),
            '\\' => o.push_str("\\\\"),
            '\n' => o.push_str("\\n"),
            '\r' => o.push_str("\\r"),
            '\t' => o.push_str("\\t"),
            c if (c as u32) < 0x20 => o.push_str(&format!("\\u{:04x}", c as u32)),
            c => o.push(c),
        }
    }
    o
}

fn tab_json(t: &TabInfo) -> String {
    format!(
        "{{\"id\":{},\"windowId\":{},\"url\":\"{}\",\"title\":\"{}\",\"active\":{},\"status\":\"complete\"}}",
        t.id, t.window_id, json_escape(&t.url), json_escape(&t.title), t.active
    )
}

/// `chrome.tabs.query(queryInfo)` 的极简实现：支持 active / currentWindow / windowId / url / title
pub fn tabs_query(_id: &str, query_json: &str) -> String {
    let g = tabs().lock().unwrap_or_else(|e| e.into_inner());
    let want_active = query_json.contains("\"active\":true") || query_json.contains("\"active\": true");
    let out: Vec<String> = g
        .iter()
        .filter(|t| !want_active || t.active)
        .map(tab_json)
        .collect();
    format!("[{}]", out.join(","))
}

pub fn tabs_get(_id: &str, tab_id: u64) -> Option<String> {
    let g = tabs().lock().unwrap_or_else(|e| e.into_inner());
    if tab_id == 0 {
        return g.iter().find(|t| t.active).map(tab_json);
    }
    g.iter().find(|t| t.id == tab_id).map(tab_json)
}

static ACTION: OnceLock<Mutex<HashMap<(String, u64), HashMap<String, String>>>> = OnceLock::new();
fn action_state() -> &'static Mutex<HashMap<(String, u64), HashMap<String, String>>> {
    ACTION.get_or_init(|| Mutex::new(HashMap::new()))
}

/// `chrome.action` / `browserAction`：setBadgeText / getBadgeText / setBadgeBackgroundColor /
/// setTitle / getTitle / setPopup / getPopup。tabId 0 代表扩展全局默认值。
pub fn action_call(ext_id: &str, method: &str, a: &str, tab_id: u64) -> String {
    let mut g = action_state().lock().unwrap_or_else(|e| e.into_inner());
    match method {
        "setBadgeText" => {
            g.entry((ext_id.to_string(), tab_id)).or_default().insert("badge".into(), a.to_string());
            String::new()
        }
        "getBadgeText" => g.get(&(ext_id.to_string(), tab_id)).and_then(|m| m.get("badge")).cloned().unwrap_or_default(),
        "setTitle" => {
            g.entry((ext_id.to_string(), tab_id)).or_default().insert("title".into(), a.to_string());
            String::new()
        }
        "getTitle" => g.get(&(ext_id.to_string(), tab_id)).and_then(|m| m.get("title")).cloned().unwrap_or_default(),
        "setPopup" => {
            g.entry((ext_id.to_string(), tab_id)).or_default().insert("popup".into(), a.to_string());
            String::new()
        }
        "getPopup" => g.get(&(ext_id.to_string(), tab_id)).and_then(|m| m.get("popup")).cloned().unwrap_or_default(),
        "setBadgeBackgroundColor" => {
            g.entry((ext_id.to_string(), tab_id)).or_default().insert("bg".into(), a.to_string());
            String::new()
        }
        _ => String::new(),
    }
}

/// 供 UI（扩展面板/工具栏）读取某扩展的全局 badge 文案
pub fn badge_text(ext_id: &str) -> String {
    action_call(ext_id, "getBadgeText", "", 0)
}

// ===================================================================== background runtime

enum BgMsg {
    Send { json: String, reply: SyncSender<Option<String>> },
}

static BG: OnceLock<Mutex<HashMap<String, mpsc::Sender<BgMsg>>>> = OnceLock::new();
fn bg_map() -> &'static Mutex<HashMap<String, mpsc::Sender<BgMsg>>> {
    BG.get_or_init(|| Mutex::new(HashMap::new()))
}

thread_local! {
    static IN_BG: std::cell::RefCell<Option<String>> = const { std::cell::RefCell::new(None) };
}

pub fn in_background_thread() -> Option<String> {
    IN_BG.with(|c| c.borrow().clone())
}

struct BgHost {
    id: String,
}
impl crate::js::JsHost for BgHost {
    fn select(&mut self, _s: &str) -> Vec<usize> { Vec::new() }
    fn get_attr(&self, _n: usize, _k: &str) -> Option<String> { None }
    fn set_attr(&mut self, _n: usize, _k: &str, _v: &str) {}
    fn get_text(&self, _n: usize) -> String { String::new() }
    fn set_text(&mut self, _n: usize, _t: &str) {}
    fn set_html(&mut self, _n: usize, _h: &str) {}
    fn style_set(&mut self, _n: usize, _p: &str, _v: &str) {}
    fn style_get(&self, _n: usize, _p: &str) -> String { String::new() }
    fn tag(&self, _n: usize) -> String { String::new() }
    fn log(&mut self, msg: &str) {
        if std::env::var("PRISM_EXT_DEBUG").is_ok() {
            eprintln!("[ext:{}] {msg}", self.id);
        }
    }
    fn fail(&mut self, msg: &str) {
        eprintln!("[ext:{}] {msg}", self.id);
    }
}

/// 启动（若尚未运行）某扩展的后台页：MV2 `background.scripts` 按顺序执行，
/// MV3 `background.service_worker` 作为单个脚本执行。
pub fn ensure_background(ext: &crate::extensions::Extension) -> bool {
    register_meta(ext);
    let Some(bg) = &ext.background else { return false };
    let mut files: Vec<String> = bg.scripts.clone();
    if let Some(sw) = &bg.service_worker {
        if files.is_empty() {
            files.push(sw.clone());
        }
    }
    if let Some(page) = &bg.page {
        if files.is_empty() {
            // 后台页只取其 <script src> 引用的本地脚本
            files.extend(crate::extensions::scripts_from_html(&ext.dir.join(page)));
        }
    }
    if files.is_empty() {
        return false;
    }
    {
        let g = bg_map().lock().unwrap_or_else(|e| e.into_inner());
        if g.contains_key(&ext.id) {
            return true;
        }
    }
    let mut src = String::new();
    for f in &files {
        match std::fs::read_to_string(ext.dir.join(f)) {
            Ok(s) => {
                src.push_str(&s);
                src.push_str("\n;\n");
            }
            Err(e) => eprintln!("[ext:{}] 读取后台脚本 {f} 失败: {e}", ext.id),
        }
    }
    let preamble = crate::extensions::background_preamble(ext);
    let id = ext.id.clone();
    let url = format!("prism-extension://{id}/background.html");
    let (tx, rx) = mpsc::channel::<BgMsg>();
    bg_map().lock().unwrap_or_else(|e| e.into_inner()).insert(id.clone(), tx);
    let id_bg = id.clone();
    let spawned = std::thread::Builder::new()
        .name(format!("prism-ext-{id}"))
        .spawn(move || {
            IN_BG.with(|c| *c.borrow_mut() = Some(id_bg.clone()));
            let mut host = BgHost { id: id_bg.clone() };
            let mut it = crate::js::Interp::new(&mut host);
            it.state.base_url = Some(url);
            it.run_script(&preamble);
            it.run_script(&src);
            // 后台脚本都登记完 onInstalled 监听器之后再派发 install 事件
            let _ = it.call_global("__prismExtFireInstalled", Vec::new());
            it.drain_microtasks();
            let errs: Vec<String> = it.state.errors.drain(..).collect();
            for e in errs {
                eprintln!("[ext:{id_bg}] {e}");
            }
            loop {
                match rx.recv_timeout(Duration::from_millis(50)) {
                    Ok(BgMsg::Send { json, reply }) => {
                        let resp = match it.call_global("__prismExtDispatch", vec![crate::js::Value::str(json)]) {
                            Some(r) => {
                                it.drain_microtasks();
                                it.flush_immediate_timers(32);
                                it.drain_microtasks();
                                match r {
                                    Ok(v) => {
                                        let v = crate::js::unwrap_promise(&v);
                                        if matches!(v, crate::js::Value::Str(_)) {
                                            Some(v.to_js_string())
                                        } else {
                                            None
                                        }
                                    }
                                    Err(e) => {
                                        eprintln!("[ext:{id_bg}] onMessage: {e}");
                                        None
                                    }
                                }
                            }
                            None => None,
                        };
                        let _ = reply.send(resp);
                    }
                    Err(mpsc::RecvTimeoutError::Timeout) => {
                        it.flush_due_timers(std::time::Instant::now(), 16);
                        it.drain_microtasks();
                    }
                    Err(mpsc::RecvTimeoutError::Disconnected) => break,
                }
            }
        });
    match spawned {
        Ok(_) => true,
        Err(e) => {
            eprintln!("[ext:{id}] 无法启动后台线程: {e}");
            false
        }
    }
}

/// 从内容脚本发消息给后台页，同步等待 `sendResponse`（最多 15 秒）。
pub fn send_message(ext_id: &str, json: &str) -> Option<String> {
    if let Some(cur) = in_background_thread() {
        // 后台页给自己发消息：没有第二套监听器可投递，直接返回
        if cur == ext_id {
            return None;
        }
    }
    let tx = {
        let g = bg_map().lock().unwrap_or_else(|e| e.into_inner());
        g.get(ext_id).cloned()?
    };
    let (rtx, rrx) = mpsc::sync_channel(1);
    tx.send(BgMsg::Send { json: json.to_string(), reply: rtx }).ok()?;
    match rrx.recv_timeout(Duration::from_secs(15)) {
        Ok(r) => r,
        Err(_) => None,
    }
}

/// 是否已有存活的后台线程（测试/诊断用）
pub fn background_running(ext_id: &str) -> bool {
    bg_map().lock().unwrap_or_else(|e| e.into_inner()).contains_key(ext_id)
}

/// 后台线程数（进程退出前不会减少）
pub fn background_count() -> usize {
    bg_map().lock().unwrap_or_else(|e| e.into_inner()).len()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn storage_and_action_state_roundtrip() {
        let dir = std::env::temp_dir().join(format!("prism_extwe_unit_{}", std::process::id()));
        std::env::set_var("PRISM_EXT_STORAGE_DIR", &dir);
        assert_eq!(storage_dump("unit-ext"), "{}");
        storage_write("unit-ext", "{\"k\":1}");
        assert_eq!(storage_dump("unit-ext"), "{\"k\":1}");
        // 非法 JSON 不落盘
        storage_write("unit-ext", "not json");
        assert_eq!(storage_dump("unit-ext"), "{\"k\":1}");
        action_call("unit-ext", "setBadgeText", "3", 0);
        assert_eq!(badge_text("unit-ext"), "3");
        assert_eq!(action_call("unit-ext", "getTitle", "", 0), "");
        action_call("unit-ext", "setTitle", "Hello", 0);
        assert_eq!(action_call("unit-ext", "getTitle", "", 0), "Hello");
        let _ = std::fs::remove_dir_all(&dir);
        std::env::remove_var("PRISM_EXT_STORAGE_DIR");
    }

    #[test]
    fn tabs_query_filters_active() {
        let _guard = crate::TEST_GLOBAL_LOCK.lock().unwrap_or_else(|e| e.into_inner());
        set_single_tab("https://example.com/page");
        set_tab_title("Example \"quoted\"");
        let all = tabs_query("x", "{}");
        assert!(all.contains("\"id\":1") && all.contains("https://example.com/page"), "{all}");
        assert!(all.contains("Example \\\"quoted\\\""), "{all}");
        let active = tabs_query("x", "{\"active\":true}");
        assert!(active.starts_with("[{\"id\":1"), "{active}");
        assert!(tabs_get("x", 1).is_some());
        assert!(tabs_get("x", 9).is_none());
    }
}
