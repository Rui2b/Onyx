//! Service Worker runtime (P7).
//!
//! A registered worker script runs inside its own interpreter (`Interp`) on a
//! dedicated thread, with the usual `self.addEventListener('fetch', ...)`
//! programming model.  The page's `fetch()` consults the registry first and
//! routes matching URLs (longest scope prefix wins) to the worker; whatever the
//! worker passes to `event.respondWith(...)` is sent back and becomes the
//! page-visible response.  `Cache Storage` (`caches.open(...)` → `cache.put /
//! match / delete / keys / add / addAll`) lives here as well, persisted to
//! `PRISM_SW_CACHE` (default `~/.prism-sw-cache.bin`).
//!
//! Not implemented: classic worker `importScripts`, navigation preload,
//! background sync / push, `clients` enumeration, updateViaCache heuristics,
//! byte-range requests, and idle shutdown (a worker thread lives until the
//! process exits or its scope is re-registered).

use std::path::PathBuf;
use std::sync::mpsc::{self, SyncSender};
use std::sync::{Mutex, OnceLock};
use std::time::Duration;

#[derive(Clone, Debug)]
pub struct Request {
    pub url: String,
    pub method: String,
    pub headers: Vec<(String, String)>,
    pub body: Option<String>,
}

#[derive(Clone, Debug)]
pub struct Response {
    pub status: u16,
    pub headers: Vec<(String, String)>,
    pub body: Vec<u8>,
}

enum SwMsg {
    Fetch { req: Request, reply: SyncSender<Option<Response>> },
}

struct Reg {
    scope: String,
    script_url: String,
    tx: mpsc::Sender<SwMsg>,
}

static REGISTRY: OnceLock<Mutex<Vec<Reg>>> = OnceLock::new();
fn registry() -> &'static Mutex<Vec<Reg>> {
    REGISTRY.get_or_init(|| Mutex::new(Vec::new()))
}

thread_local! {
    static IN_SW_THREAD: std::cell::Cell<bool> = std::cell::Cell::new(false);
}

/// 当前线程是不是 Service Worker 解释器线程（SW 自己发出的 fetch 不再被拦截）
pub fn in_sw_thread() -> bool {
    IN_SW_THREAD.with(|f| f.get())
}

/// 脚本 URL 对应的默认作用域（去掉最后一段文件名）
pub fn scope_for_script(script_url: &str) -> String {
    match script_url.rfind('/') {
        Some(i) => script_url[..=i].to_string(),
        None => "/".to_string(),
    }
}

/// 列出所有已注册作用域（供 `getRegistrations` 与测试）
pub fn registrations() -> Vec<(String, String)> {
    registry()
        .lock()
        .unwrap_or_else(|e| e.into_inner())
        .iter()
        .map(|r| (r.scope.clone(), r.script_url.clone()))
        .collect()
}

/// 在页面 URL 下查找已激活的作用域
pub fn find_scope(page_url: &str) -> Option<(String, String)> {
    registry()
        .lock()
        .unwrap_or_else(|e| e.into_inner())
        .iter()
        .filter(|r| page_url.starts_with(&r.scope))
        .max_by_key(|r| r.scope.len())
        .map(|r| (r.scope.clone(), r.script_url.clone()))
}

/// 注销某作用域
pub fn unregister(scope: &str) -> bool {
    let mut g = registry().lock().unwrap_or_else(|e| e.into_inner());
    let before = g.len();
    g.retain(|r| r.scope != scope);
    g.len() != before
}

struct SwHost {
    url: String,
}

impl crate::js::JsHost for SwHost {
    fn select(&mut self, _s: &str) -> Vec<usize> { Vec::new() }
    fn get_attr(&self, _n: usize, _k: &str) -> Option<String> { None }
    fn set_attr(&mut self, _n: usize, _k: &str, _v: &str) {}
    fn get_text(&self, _n: usize) -> String { String::new() }
    fn set_text(&mut self, _n: usize, _t: &str) {}
    fn set_html(&mut self, _n: usize, _h: &str) {}
    fn style_set(&mut self, _n: usize, _p: &str, _v: &str) {}
    fn style_get(&self, _n: usize, _p: &str) -> String { String::new() }
    fn tag(&self, _n: usize) -> String { String::new() }
    fn log(&mut self, _msg: &str) {}
    fn fail(&mut self, msg: &str) {
        if std::env::var("PRISM_SW_DEBUG").is_ok() {
            eprintln!("[sw:{}] {msg}", self.url);
        }
    }
}

/// 注册（或替换同作用域）一个 Service Worker。等脚本顶层跑完才返回。
pub fn register(script_url: &str, scope: &str, source: &str, base_url: &str) -> Result<(), String> {
    let (tx, rx) = mpsc::channel::<SwMsg>();
    let (ready_tx, ready_rx) = mpsc::channel::<Result<(), String>>();
    let url = script_url.to_string();
    let base = base_url.to_string();
    let src = source.to_string();
    {
        let mut g = registry().lock().unwrap_or_else(|e| e.into_inner());
        g.retain(|r| r.scope != scope);
        g.push(Reg { scope: scope.to_string(), script_url: script_url.to_string(), tx });
    }
    std::thread::Builder::new()
        .name("prism-sw".into())
        .spawn(move || {
            IN_SW_THREAD.with(|f| f.set(true));
            let mut host = SwHost { url: base.clone() };
            let mut it = crate::js::Interp::new(&mut host);
            it.state.base_url = Some(url.clone());
            it.run_script(&src);
            let errs: Vec<String> = it.state.errors.drain(..).collect();
            let _ = ready_tx.send(if errs.is_empty() { Ok(()) } else { Err(errs.join("; ")) });
            for e in errs {
                if std::env::var("PRISM_SW_DEBUG").is_ok() {
                    eprintln!("[sw] script error: {e}");
                }
            }
            loop {
                match rx.recv_timeout(Duration::from_millis(50)) {
                    Ok(SwMsg::Fetch { req, reply }) => {
                        let resp = it.sw_handle_fetch(req);
                        let _ = reply.send(resp);
                    }
                    Err(mpsc::RecvTimeoutError::Timeout) => {
                        it.flush_due_timers(std::time::Instant::now(), 16);
                        it.drain_microtasks();
                    }
                    Err(mpsc::RecvTimeoutError::Disconnected) => break,
                }
            }
        })
        .map_err(|e| format!("无法启动 Service Worker 线程：{e}"))?;
    match ready_rx.recv_timeout(Duration::from_secs(15)) {
        Ok(r) => r,
        Err(_) => Err("Service Worker 启动超时".into()),
    }
}

/// 页面的 `fetch()` 调用：命中某个已注册作用域就交给 worker 处理。
/// 返回 `Some` 表示 worker 通过 `respondWith` 给了响应；`None` 走网络。
pub fn intercept(url: &str, method: &str, headers: &[(String, String)], body: Option<&str>) -> Option<Response> {
    if in_sw_thread() {
        return None;
    }
    let tx = {
        let g = registry().lock().unwrap_or_else(|e| e.into_inner());
        g.iter()
            .filter(|r| url.starts_with(&r.scope))
            .max_by_key(|r| r.scope.len())
            .map(|r| r.tx.clone())?
    };
    let (rtx, rrx) = mpsc::sync_channel(1);
    let req = Request {
        url: url.to_string(),
        method: method.to_string(),
        headers: headers.to_vec(),
        body: body.map(|s| s.to_string()),
    };
    if tx.send(SwMsg::Fetch { req, reply: rtx }).is_err() {
        return None;
    }
    match rrx.recv_timeout(Duration::from_secs(20)) {
        Ok(r) => r,
        Err(_) => None,
    }
}

// ===================================================================== Cache Storage

type Entry = (String, Response);
type Cache = (String, Vec<Entry>);

static STORE: OnceLock<Mutex<Option<Vec<Cache>>>> = OnceLock::new();
fn store() -> &'static Mutex<Option<Vec<Cache>>> {
    STORE.get_or_init(|| Mutex::new(None))
}

fn cache_path() -> PathBuf {
    if let Ok(p) = std::env::var("PRISM_SW_CACHE") {
        if !p.is_empty() {
            return PathBuf::from(p);
        }
    }
    let home = std::env::var("HOME").unwrap_or_else(|_| ".".to_string());
    PathBuf::from(home).join(".prism-sw-cache.bin")
}

fn put_u32(o: &mut Vec<u8>, v: u32) { o.extend_from_slice(&v.to_le_bytes()); }
fn put_str(o: &mut Vec<u8>, s: &str) { put_u32(o, s.len() as u32); o.extend_from_slice(s.as_bytes()); }
fn get_u32(d: &[u8], i: &mut usize) -> Option<u32> {
    if *i + 4 > d.len() { return None; }
    let v = u32::from_le_bytes([d[*i], d[*i + 1], d[*i + 2], d[*i + 3]]);
    *i += 4;
    Some(v)
}
fn get_str(d: &[u8], i: &mut usize) -> Option<String> {
    let n = get_u32(d, i)? as usize;
    if *i + n > d.len() { return None; }
    let s = String::from_utf8_lossy(&d[*i..*i + n]).to_string();
    *i += n;
    Some(s)
}

fn load_from_disk() -> Vec<Cache> {
    let data = match std::fs::read(cache_path()) { Ok(d) => d, Err(_) => return Vec::new() };
    if data.len() < 5 || &data[0..5] != b"PSWC1" { return Vec::new(); }
    let mut i = 5usize;
    let mut parse = || -> Option<Vec<Cache>> {
        let nc = get_u32(&data, &mut i)? as usize;
        let mut out = Vec::with_capacity(nc.min(1024));
        for _ in 0..nc {
            let cname = get_str(&data, &mut i)?;
            let ne = get_u32(&data, &mut i)? as usize;
            let mut entries = Vec::with_capacity(ne.min(4096));
            for _ in 0..ne {
                let url = get_str(&data, &mut i)?;
                let status = get_u32(&data, &mut i)? as u16;
                let nh = get_u32(&data, &mut i)? as usize;
                let mut headers = Vec::with_capacity(nh.min(256));
                for _ in 0..nh {
                    let k = get_str(&data, &mut i)?;
                    let v = get_str(&data, &mut i)?;
                    headers.push((k, v));
                }
                let bl = get_u32(&data, &mut i)? as usize;
                if i + bl > data.len() { return None; }
                let body = data[i..i + bl].to_vec();
                i += bl;
                entries.push((url, Response { status, headers, body }));
            }
            out.push((cname, entries));
        }
        Some(out)
    };
    parse().unwrap_or_default()
}

fn save_to_disk(caches: &[Cache]) {
    let mut o = Vec::new();
    o.extend_from_slice(b"PSWC1");
    put_u32(&mut o, caches.len() as u32);
    for (name, entries) in caches {
        put_str(&mut o, name);
        put_u32(&mut o, entries.len() as u32);
        for (url, r) in entries {
            put_str(&mut o, url);
            put_u32(&mut o, r.status as u32);
            put_u32(&mut o, r.headers.len() as u32);
            for (k, v) in &r.headers {
                put_str(&mut o, k);
                put_str(&mut o, v);
            }
            put_u32(&mut o, r.body.len() as u32);
            o.extend_from_slice(&r.body);
        }
    }
    let path = cache_path();
    if let Some(dir) = path.parent() {
        if !dir.as_os_str().is_empty() {
            let _ = std::fs::create_dir_all(dir);
        }
    }
    let tmp = path.with_extension(format!("tmp{}", std::process::id()));
    if std::fs::write(&tmp, &o).is_ok() {
        let _ = std::fs::rename(&tmp, &path);
    }
}

fn with_store<T>(f: impl FnOnce(&mut Vec<Cache>) -> T, persist: bool) -> T {
    let mut g = store().lock().unwrap_or_else(|e| e.into_inner());
    if g.is_none() {
        *g = Some(load_from_disk());
    }
    let list = g.as_mut().unwrap();
    let out = f(list);
    if persist {
        save_to_disk(list);
    }
    out
}

/// 缓存键归一化：去掉 hash，便于 `caches.match('/a#x')` 命中 `/a`
fn norm_url(url: &str) -> String {
    match url.find('#') {
        Some(i) => url[..i].to_string(),
        None => url.to_string(),
    }
}

pub fn cache_has(name: &str) -> bool {
    with_store(|c| c.iter().any(|(n, _)| n == name), false)
}

pub fn cache_open(name: &str) {
    with_store(|c| {
        if !c.iter().any(|(n, _)| n == name) {
            c.push((name.to_string(), Vec::new()));
        }
    }, true);
}

pub fn cache_delete_store(name: &str) -> bool {
    with_store(|c| {
        let before = c.len();
        c.retain(|(n, _)| n != name);
        c.len() != before
    }, true)
}

pub fn cache_names() -> Vec<String> {
    with_store(|c| c.iter().map(|(n, _)| n.clone()).collect(), false)
}

pub fn cache_put(cache: &str, url: &str, resp: Response) {
    let key = norm_url(url);
    with_store(|c| {
        if !c.iter().any(|(n, _)| n == cache) {
            c.push((cache.to_string(), Vec::new()));
        }
        let (_, entries) = c.iter_mut().find(|(n, _)| n == cache).unwrap();
        match entries.iter_mut().find(|(u, _)| *u == key) {
            Some(e) => e.1 = resp,
            None => entries.push((key.clone(), resp)),
        }
    }, true);
}

/// `cache` 为 `None` 时按创建顺序在所有缓存里找（CacheStorage.match 语义）
pub fn cache_match(cache: Option<&str>, url: &str) -> Option<Response> {
    let key = norm_url(url);
    with_store(|c| {
        for (n, entries) in c.iter() {
            if let Some(want) = cache {
                if n != want {
                    continue;
                }
            }
            if let Some((_, r)) = entries.iter().find(|(u, _)| *u == key) {
                return Some(r.clone());
            }
        }
        None
    }, false)
}

pub fn cache_match_all(cache: Option<&str>, url: &str) -> Vec<Response> {
    let key = norm_url(url);
    with_store(|c| {
        let mut out = Vec::new();
        for (n, entries) in c.iter() {
            if let Some(want) = cache {
                if n != want {
                    continue;
                }
            }
            if let Some((_, r)) = entries.iter().find(|(u, _)| *u == key) {
                out.push(r.clone());
            }
        }
        out
    }, false)
}

pub fn cache_delete_entry(cache: &str, url: &str) -> bool {
    let key = norm_url(url);
    with_store(|c| {
        if let Some((_, entries)) = c.iter_mut().find(|(n, _)| n == cache) {
            let before = entries.len();
            entries.retain(|(u, _)| *u != key);
            return entries.len() != before;
        }
        false
    }, true)
}

pub fn cache_keys(cache: &str) -> Vec<String> {
    with_store(|c| {
        c.iter()
            .find(|(n, _)| n == cache)
            .map(|(_, e)| e.iter().map(|(u, _)| u.clone()).collect())
            .unwrap_or_default()
    }, false)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn resp(body: &str) -> Response {
        Response { status: 200, headers: vec![("content-type".into(), "text/plain".into())], body: body.as_bytes().to_vec() }
    }

    #[test]
    fn scope_is_directory_of_script() {
        assert_eq!(scope_for_script("https://a.test/app/sw.js"), "https://a.test/app/");
        assert_eq!(scope_for_script("sw.js"), "/");
    }

    #[test]
    fn cache_store_roundtrip_and_persistence() {
        let path = std::env::temp_dir().join(format!("prism_sw_unit_{}.bin", std::process::id()));
        std::env::set_var("PRISM_SW_CACHE", &path);
        let _ = std::fs::remove_file(&path);
        // 强制重新读盘
        *store().lock().unwrap() = None;
        assert!(!cache_has("unit-v1"));
        cache_open("unit-v1");
        assert!(cache_has("unit-v1"));
        cache_put("unit-v1", "https://a.test/x#frag", resp("hello"));
        let m = cache_match(Some("unit-v1"), "https://a.test/x").expect("应命中");
        assert_eq!(m.body, b"hello");
        assert_eq!(m.status, 200);
        assert_eq!(cache_keys("unit-v1"), vec!["https://a.test/x".to_string()]);
        // 丢内存，只靠落盘文件重新加载
        *store().lock().unwrap() = None;
        assert_eq!(cache_match(None, "https://a.test/x").unwrap().body, b"hello");
        assert!(cache_delete_entry("unit-v1", "https://a.test/x"));
        assert!(cache_match(Some("unit-v1"), "https://a.test/x").is_none());
        assert!(cache_delete_store("unit-v1"));
        assert!(cache_names().is_empty());
        let _ = std::fs::remove_file(&path);
    }
}
