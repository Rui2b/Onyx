//! P2/P8 extension mechanism: manifests in `~/.prism-extensions/<id>/manifest.json`.
//!
//! Supported manifest fields (MV2 + MV3 subset):
//! - `manifest_version`, `name`, `version`, `description`, `messages` (for i18n)
//! - `permissions`, `host_permissions`
//! - `content_scripts`: array of `{ matches, exclude_matches, js, css, run_at }`
//!   (`run_at`: `document_start` / `document_end` / `document_idle`); the legacy
//!   flat `matches` + `js` + `css` fields still work and map to `document_end`
//! - `background`: `{ scripts: [...], service_worker: "...", page: "..." }`
//! - `action` / `browser_action` / `page_action`: `{ default_title, default_popup }`
//!
//! The runtime side (background threads, messaging, storage, tabs, badges)
//! lives in `extwe.rs`; this module parses manifests and builds the injected
//! `chrome`/`browser` compatibility object.

use std::path::{Path, PathBuf};

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum RunAt {
    DocumentStart,
    DocumentEnd,
    DocumentIdle,
}

#[derive(Clone, Debug, Default)]
pub struct ContentScript {
    pub matches: Vec<String>,
    pub exclude_matches: Vec<String>,
    pub js: Vec<String>,
    pub css: Vec<String>,
    pub run_at: Option<RunAt>,
}

#[derive(Clone, Debug, Default)]
pub struct Background {
    pub scripts: Vec<String>,
    pub service_worker: Option<String>,
    pub page: Option<String>,
}

#[derive(Clone, Debug, Default)]
pub struct ActionInfo {
    pub default_title: String,
    pub default_popup: Option<String>,
}

#[derive(Clone, Debug)]
pub struct Extension {
    pub id: String,
    pub dir: PathBuf,
    pub name: String,
    pub manifest_version: u32,
    /// 旧式平铺字段（`matches`/`js`/`css`）合并后的列表，也包含 content_scripts 里的匹配模式
    pub matches: Vec<String>,
    pub js: Option<String>,
    pub css: Option<String>,
    pub content_scripts: Vec<ContentScript>,
    pub background: Option<Background>,
    pub action: Option<ActionInfo>,
    pub enabled: bool,
    pub description: String,
    pub version: String,
    pub permissions: Vec<String>,
    pub host_permissions: Vec<String>,
    pub raw_manifest: String,
}

pub fn extensions_dir() -> PathBuf {
    if let Some(p) = std::env::var_os("PRISM_EXTENSIONS_DIR") {
        if !p.is_empty() {
            return PathBuf::from(p);
        }
    }
    let home = std::env::var_os("HOME")
        .filter(|h| !h.is_empty())
        .or_else(|| std::env::var_os("USERPROFILE").filter(|h| !h.is_empty()))
        .map(PathBuf::from)
        .unwrap_or_else(|| PathBuf::from("."));
    home.join(".prism-extensions")
}

fn disabled_file() -> PathBuf {
    extensions_dir().join("disabled.txt")
}

fn disabled_ids() -> Vec<String> {
    std::fs::read_to_string(disabled_file())
        .unwrap_or_default()
        .lines()
        .map(|s| s.trim().to_string())
        .filter(|s| !s.is_empty())
        .collect()
}

pub fn set_enabled(id: &str, enabled: bool) {
    let mut ids = disabled_ids();
    if enabled {
        ids.retain(|x| x != id);
    } else if !ids.iter().any(|x| x == id) {
        ids.push(id.to_string());
    }
    let dir = extensions_dir();
    let _ = std::fs::create_dir_all(&dir);
    let _ = std::fs::write(disabled_file(), ids.join("\n") + "\n");
}

// ------------------------------------------------------------ mini JSON

#[derive(Clone, Debug)]
enum JVal {
    Null,
    Bool(bool),
    Num(f64),
    Str(String),
    Arr(Vec<JVal>),
    Obj(Vec<(String, JVal)>),
}

impl JVal {
    fn get(&self, k: &str) -> Option<&JVal> {
        match self {
            JVal::Obj(items) => items.iter().find(|(key, _)| key == k).map(|(_, v)| v),
            _ => None,
        }
    }
    fn as_str(&self) -> Option<&str> {
        match self {
            JVal::Str(s) => Some(s),
            _ => None,
        }
    }
    fn as_f64(&self) -> Option<f64> {
        match self {
            JVal::Num(n) => Some(*n),
            _ => None,
        }
    }
    fn as_arr(&self) -> &[JVal] {
        match self {
            JVal::Arr(v) => v,
            _ => &[],
        }
    }
    fn str_list(&self) -> Vec<String> {
        self.as_arr().iter().filter_map(|v| v.as_str().map(|s| s.to_string())).collect()
    }
}

struct JParser<'a> {
    b: &'a [u8],
    i: usize,
}

impl<'a> JParser<'a> {
    fn ws(&mut self) {
        while self.i < self.b.len() && matches!(self.b[self.i], b' ' | b'\t' | b'\r' | b'\n') {
            self.i += 1;
        }
    }
    fn parse(&mut self) -> Option<JVal> {
        self.ws();
        let c = *self.b.get(self.i)?;
        match c {
            b'{' => {
                self.i += 1;
                let mut items = Vec::new();
                self.ws();
                if self.b.get(self.i) == Some(&b'}') {
                    self.i += 1;
                    return Some(JVal::Obj(items));
                }
                loop {
                    self.ws();
                    let k = match self.parse()? {
                        JVal::Str(s) => s,
                        _ => return None,
                    };
                    self.ws();
                    if self.b.get(self.i) != Some(&b':') {
                        return None;
                    }
                    self.i += 1;
                    let v = self.parse()?;
                    items.push((k, v));
                    self.ws();
                    match self.b.get(self.i) {
                        Some(b',') => self.i += 1,
                        Some(b'}') => {
                            self.i += 1;
                            return Some(JVal::Obj(items));
                        }
                        _ => return None,
                    }
                }
            }
            b'[' => {
                self.i += 1;
                let mut items = Vec::new();
                self.ws();
                if self.b.get(self.i) == Some(&b']') {
                    self.i += 1;
                    return Some(JVal::Arr(items));
                }
                loop {
                    let v = self.parse()?;
                    items.push(v);
                    self.ws();
                    match self.b.get(self.i) {
                        Some(b',') => self.i += 1,
                        Some(b']') => {
                            self.i += 1;
                            return Some(JVal::Arr(items));
                        }
                        _ => return None,
                    }
                }
            }
            b'"' => {
                self.i += 1;
                let mut out: Vec<u8> = Vec::new();
                while self.i < self.b.len() {
                    let ch = self.b[self.i];
                    self.i += 1;
                    match ch {
                        b'"' => return Some(JVal::Str(String::from_utf8_lossy(&out).to_string())),
                        b'\\' => {
                            let e = *self.b.get(self.i)?;
                            self.i += 1;
                            match e {
                                b'n' => out.push(b'\n'),
                                b't' => out.push(b'\t'),
                                b'r' => out.push(b'\r'),
                                b'b' => out.push(0x08),
                                b'f' => out.push(0x0c),
                                b'u' => {
                                    let hex = self.b.get(self.i..self.i + 4)?;
                                    let s = std::str::from_utf8(hex).ok()?;
                                    let cp = u32::from_str_radix(s, 16).ok()?;
                                    self.i += 4;
                                    let c = char::from_u32(cp).unwrap_or('\u{fffd}');
                                    let mut buf = [0u8; 4];
                                    out.extend_from_slice(c.encode_utf8(&mut buf).as_bytes());
                                }
                                other => out.push(other),
                            }
                        }
                        _ => out.push(ch),
                    }
                }
                None
            }
            b't' if self.b[self.i..].starts_with(b"true") => {
                self.i += 4;
                Some(JVal::Bool(true))
            }
            b'f' if self.b[self.i..].starts_with(b"false") => {
                self.i += 5;
                Some(JVal::Bool(false))
            }
            b'n' if self.b[self.i..].starts_with(b"null") => {
                self.i += 4;
                Some(JVal::Null)
            }
            _ => {
                let start = self.i;
                while self.i < self.b.len()
                    && matches!(self.b[self.i], b'0'..=b'9' | b'-' | b'+' | b'.' | b'e' | b'E')
                {
                    self.i += 1;
                }
                if self.i == start {
                    return None;
                }
                let s = std::str::from_utf8(&self.b[start..self.i]).ok()?;
                s.parse::<f64>().ok().map(JVal::Num)
            }
        }
    }
}

fn jparse(src: &str) -> Option<JVal> {
    let mut p = JParser { b: src.as_bytes(), i: 0 };
    p.parse()
}

fn run_at_of(s: Option<&str>) -> Option<RunAt> {
    match s {
        Some("document_start") => Some(RunAt::DocumentStart),
        Some("document_end") => Some(RunAt::DocumentEnd),
        Some("document_idle") => Some(RunAt::DocumentIdle),
        _ => None,
    }
}

pub fn discover() -> Vec<Extension> {
    let root = extensions_dir();
    let disabled = disabled_ids();
    let mut out = Vec::new();
    let Ok(entries) = std::fs::read_dir(&root) else { return out };
    for entry in entries.flatten() {
        let dir = entry.path();
        if !dir.is_dir() { continue; }
        let manifest_path = dir.join("manifest.json");
        let Ok(text) = std::fs::read_to_string(&manifest_path) else { continue };
        let Some(parsed) = jparse(&text) else { continue };
        let id = dir.file_name().map(|s| s.to_string_lossy().to_string()).unwrap_or_default();
        let name = parsed.get("name").and_then(|v| v.as_str()).unwrap_or(&id).to_string();
        let manifest_version = parsed.get("manifest_version").and_then(|v| v.as_f64()).unwrap_or(2.0) as u32;
        let description = parsed.get("description").and_then(|v| v.as_str()).unwrap_or("").to_string();
        let version = parsed.get("version").and_then(|v| v.as_str()).unwrap_or("0.0.0").to_string();
        let mut permissions = parsed.get("permissions").map(|v| v.str_list()).unwrap_or_default();
        let mut host_permissions = parsed.get("host_permissions").map(|v| v.str_list()).unwrap_or_default();
        // MV2 把主机匹配模式写在 permissions 里
        let (hosts_in_perms, rest): (Vec<String>, Vec<String>) = permissions.into_iter().partition(|p| p.contains("://") || p == "<all_urls>");
        permissions = rest;
        for h in hosts_in_perms {
            if !host_permissions.contains(&h) { host_permissions.push(h); }
        }
        let mut content_scripts: Vec<ContentScript> = Vec::new();
        if let Some(arr) = parsed.get("content_scripts") {
            for cs in arr.as_arr() {
                let cs_matches = cs.get("matches").map(|v| v.str_list()).unwrap_or_default();
                if cs_matches.is_empty() { continue; }
                content_scripts.push(ContentScript {
                    matches: cs_matches,
                    exclude_matches: cs.get("exclude_matches").map(|v| v.str_list()).unwrap_or_default(),
                    js: cs.get("js").map(|v| v.str_list()).unwrap_or_default(),
                    css: cs.get("css").map(|v| v.str_list()).unwrap_or_default(),
                    run_at: run_at_of(cs.get("run_at").and_then(|v| v.as_str())).or(Some(RunAt::DocumentIdle)),
                });
            }
        }
        // 旧式平铺字段；旧式扩展没有权限声明，视为完全信任（授予 storage/tabs/action，与旧版兼容层行为一致）
        let is_legacy_flat = parsed.get("permissions").is_none()
            && parsed.get("manifest_version").is_none()
            && parsed.get("matches").is_some()
            && (parsed.get("js").is_some() || parsed.get("css").is_some());
        if is_legacy_flat {
            for p in ["storage", "tabs", "action"] {
                if !permissions.iter().any(|x| x == p) {
                    permissions.push(p.to_string());
                }
            }
        }
        let legacy_matches = parsed.get("matches").map(|v| v.str_list()).unwrap_or_default();
        let legacy_js = parsed.get("js").and_then(|v| v.as_str()).map(|s| s.to_string());
        let legacy_css = parsed.get("css").and_then(|v| v.as_str()).map(|s| s.to_string());
        if !legacy_matches.is_empty() && (legacy_js.is_some() || legacy_css.is_some()) {
            content_scripts.push(ContentScript {
                matches: legacy_matches.clone(),
                exclude_matches: Vec::new(),
                js: legacy_js.iter().cloned().collect(),
                css: legacy_css.iter().cloned().collect(),
                run_at: Some(RunAt::DocumentEnd),
            });
        }
        let background = parsed.get("background").and_then(|bg| {
            let scripts = bg.get("scripts").map(|v| v.str_list()).unwrap_or_default();
            let service_worker = bg.get("service_worker").and_then(|v| v.as_str()).map(|s| s.to_string());
            let page = bg.get("page").and_then(|v| v.as_str()).map(|s| s.to_string());
            if scripts.is_empty() && service_worker.is_none() && page.is_none() {
                None
            } else {
                Some(Background { scripts, service_worker, page })
            }
        });
        let action = parsed
            .get("action")
            .or_else(|| parsed.get("browser_action"))
            .or_else(|| parsed.get("page_action"))
            .map(|a| ActionInfo {
                default_title: a.get("default_title").and_then(|v| v.as_str()).unwrap_or("").to_string(),
                default_popup: a.get("default_popup").and_then(|v| v.as_str()).map(|s| s.to_string()),
            });
        let mut all_matches: Vec<String> = Vec::new();
        for m in legacy_matches.iter().chain(permissions.iter().filter(|p| p.contains("://") || *p == "<all_urls>")) {
            if !all_matches.contains(m) { all_matches.push(m.clone()); }
        }
        for cs in &content_scripts {
            for m in &cs.matches {
                if !all_matches.contains(m) { all_matches.push(m.clone()); }
            }
        }
        if content_scripts.is_empty() && background.is_none() { continue; }
        let enabled = !disabled.iter().any(|d| d == &id);
        out.push(Extension {
            id,
            dir,
            name,
            manifest_version,
            matches: all_matches,
            js: legacy_js,
            css: legacy_css,
            content_scripts,
            background,
            action,
            enabled,
            description,
            version,
            permissions,
            host_permissions,
            raw_manifest: text.trim().to_string(),
        });
    }
    out.sort_by(|a, b| a.id.cmp(&b.id));
    out
}

/// URL 通配匹配：`*` 匹配任意字符，`://` 等普通字符精确匹配；不区分 scheme 大小写。
pub fn pattern_matches(pattern: &str, url: &str) -> bool {
    let pat = pattern.trim();
    if pat.is_empty() { return false; }
    if pat == "*" || pat == "*://*/*" || pat == "<all_urls>" { return true; }
    let p: Vec<char> = pat.to_ascii_lowercase().chars().collect();
    let u: Vec<char> = url.to_ascii_lowercase().chars().collect();
    // 经典双指针通配（支持多个 *）
    let (mut pi, mut ui) = (0usize, 0usize);
    let (mut star, mut mark) = (usize::MAX, 0usize);
    while ui < u.len() {
        if pi < p.len() && (p[pi] == u[ui]) {
            pi += 1;
            ui += 1;
        } else if pi < p.len() && p[pi] == '*' {
            star = pi;
            pi += 1;
            mark = ui;
        } else if star != usize::MAX {
            pi = star + 1;
            mark += 1;
            ui = mark;
        } else {
            return false;
        }
    }
    while pi < p.len() && p[pi] == '*' { pi += 1; }
    pi == p.len()
}

pub fn matches_url(ext: &Extension, url: &str) -> bool {
    ext.matches.iter().any(|m| pattern_matches(m, url))
}

fn css_entry_matches(cs: &ContentScript, url: &str) -> bool {
    if !cs.matches.iter().any(|m| pattern_matches(m, url)) {
        return false;
    }
    if cs.exclude_matches.iter().any(|m| pattern_matches(m, url)) {
        return false;
    }
    true
}

/// 返回当前 URL 命中且已启用的扩展，以及它们要注入的 CSS/JS 源码。
pub struct Injection {
    pub id: String,
    pub run_at: RunAt,
    pub css: String,
    /// 注入脚本前执行的兼容 API 前导（chrome.runtime/storage/tabs/action/permissions/i18n）。
    pub preamble: String,
    pub js: String,
}

fn js_quote(s: &str) -> String {
    let mut out = String::from("\"");
    for c in s.chars() {
        match c {
            '"' => out.push_str("\\\""),
            '\\' => out.push_str("\\\\"),
            '\n' => out.push_str("\\n"),
            '\r' => out.push_str("\\r"),
            _ => out.push(c),
        }
    }
    out.push('"');
    out
}

fn json_list(items: &[String]) -> String {
    let parts: Vec<String> = items.iter().map(|s| js_quote(s)).collect();
    format!("[{}]", parts.join(","))
}

fn preamble_js(ext: &Extension, is_bg: bool) -> String {
    let os = if cfg!(target_os = "macos") {
        "mac"
    } else if cfg!(target_os = "windows") {
        "win"
    } else {
        "linux"
    };
    let arch = if cfg!(target_arch = "aarch64") { "arm64" } else { "x86-64" };
    let manifest = if ext.raw_manifest.trim_start().starts_with('{') {
        ext.raw_manifest.clone()
    } else {
        format!("{{\"name\":{},\"version\":{}}}", js_quote(&ext.name), js_quote(&ext.version))
    };
    let tpl = r##"(function(){
  if (globalThis.chrome && globalThis.chrome.runtime && globalThis.chrome.runtime.id === __EXT_ID__) return;
  var EXT_ID = __EXT_ID__;
  var MANIFEST = __MANIFEST__;
  var PERMS = __PERMS__;
  var HOSTS = __HOSTS__;
  var IS_BG = __IS_BG__;
  function Ev(){ this._l = []; }
  Ev.prototype.addListener = function(f){ if (typeof f === 'function' && this._l.indexOf(f) < 0) this._l.push(f); };
  Ev.prototype.removeListener = function(f){ var i = this._l.indexOf(f); if (i >= 0) this._l.splice(i, 1); };
  Ev.prototype.hasListener = function(f){ return this._l.indexOf(f) >= 0; };
  function settle(v, cb){
    if (typeof cb === 'function') { try { cb(v); } catch(e) {} }
    try { return Promise.resolve(v); } catch(e2) { return { then: function(f){ if (f) f(v); return this; }, catch: function(){ return this; } }; }
  }
  function hasPerm(p){ return PERMS.indexOf(p) >= 0; }
  var storageOnChanged = new Ev();
  function loadAll(){ try { return JSON.parse(__prismExtStorageDump(EXT_ID)); } catch(e) { return {}; } }
  function saveAll(obj){ __prismExtStorageWrite(EXT_ID, JSON.stringify(obj)); }
  function makeArea(name){
    return {
      get: function(keys, cb){
        if (!hasPerm('storage')) { return settle(undefined, cb); }
        var all = loadAll(); var out = {};
        if (keys === undefined || keys === null) { for (var k in all) if (Object.prototype.hasOwnProperty.call(all, k)) out[k] = all[k]; }
        else if (typeof keys === 'string') { if (Object.prototype.hasOwnProperty.call(all, keys)) out[keys] = all[keys]; }
        else if (Array.isArray(keys)) { for (var i = 0; i < keys.length; i++) if (Object.prototype.hasOwnProperty.call(all, keys[i])) out[keys[i]] = all[keys[i]]; }
        else if (typeof keys === 'object') { for (var d in keys) out[d] = Object.prototype.hasOwnProperty.call(all, d) ? all[d] : keys[d]; }
        return settle(out, cb);
      },
      set: function(items, cb){
        if (!hasPerm('storage')) { return settle(undefined, cb); }
        var all = loadAll(); var changes = {};
        for (var k in items) if (Object.prototype.hasOwnProperty.call(items, k)) { changes[k] = { oldValue: Object.prototype.hasOwnProperty.call(all, k) ? all[k] : undefined, newValue: items[k] }; all[k] = items[k]; }
        saveAll(all);
        for (var j = 0; j < storageOnChanged._l.length; j++) { try { storageOnChanged._l[j](changes, name); } catch(e) {} }
        return settle(undefined, cb);
      },
      remove: function(keys, cb){
        if (!hasPerm('storage')) { return settle(undefined, cb); }
        var all = loadAll(); var list = Array.isArray(keys) ? keys : [keys];
        for (var i = 0; i < list.length; i++) delete all[list[i]];
        saveAll(all);
        return settle(undefined, cb);
      },
      clear: function(cb){
        if (!hasPerm('storage')) { return settle(undefined, cb); }
        saveAll({});
        return settle(undefined, cb);
      }
    };
  }
  var localArea = makeArea('local');
  var msgListeners = [];
  var onMessage = {
    addListener: function(f){ if (typeof f === 'function') msgListeners.push(f); },
    removeListener: function(f){ var i = msgListeners.indexOf(f); if (i >= 0) msgListeners.splice(i, 1); },
    hasListener: function(f){ return msgListeners.indexOf(f) >= 0; }
  };
  var runtimeOnInstalled = new Ev();
  var runtime = {
    id: EXT_ID,
    lastError: undefined,
    getManifest: function(){ return MANIFEST; },
    getURL: function(p){ return 'prism-extension://' + EXT_ID + '/' + String(p || '').replace(/^\/+/, ''); },
    getPlatformInfo: function(cb){ return settle({ os: '__OS__', arch: '__ARCH__', nacl_arch: '___' }, cb); },
    sendMessage: function(msg, cb){
      if (IS_BG) { return settle(undefined, cb); }
      var raw = __prismExtSendMessage(EXT_ID, JSON.stringify(msg === undefined ? null : msg));
      var val = (raw === undefined || raw === null) ? undefined : JSON.parse(raw);
      return settle(val, cb);
    },
    onMessage: onMessage,
    onInstalled: runtimeOnInstalled,
    onConnect: new Ev(),
    connect: function(){ return { postMessage: function(){}, disconnect: function(){}, onMessage: new Ev(), onDisconnect: new Ev() }; }
  };
  function actionCall(method, arg){
    if (!hasPerm('action') && !hasPerm('browserAction')) { return ''; }
    var tid = 0; var a = '';
    if (arg && typeof arg === 'object') {
      if (arg.tabId) tid = arg.tabId;
      if (typeof arg.text === 'string') a = arg.text;
      else if (typeof arg.title === 'string') a = arg.title;
      else if (typeof arg.popup === 'string') a = arg.popup;
      else if (arg.color) a = String(arg.color);
    }
    return String(__prismExtAction(EXT_ID, method, a, tid) || '');
  }
  var actionOnClicked = new Ev();
  function makeAction(){
    return {
      setBadgeText: function(d, cb){ actionCall('setBadgeText', d); return settle(undefined, cb); },
      getBadgeText: function(d, cb){ if (typeof d === 'function') { cb = d; d = {}; } return settle(actionCall('getBadgeText', d), cb); },
      setBadgeBackgroundColor: function(d, cb){ actionCall('setBadgeBackgroundColor', d); return settle(undefined, cb); },
      setTitle: function(d, cb){ actionCall('setTitle', d); return settle(undefined, cb); },
      getTitle: function(d, cb){ if (typeof d === 'function') { cb = d; d = {}; } return settle(actionCall('getTitle', d), cb); },
      setPopup: function(d, cb){ actionCall('setPopup', d); return settle(undefined, cb); },
      getPopup: function(d, cb){ if (typeof d === 'function') { cb = d; d = {}; } return settle(actionCall('getPopup', d), cb); },
      onClicked: actionOnClicked
    };
  }
  var tabs = {
    query: function(q, cb){
      if (typeof q === 'function') { cb = q; q = {}; }
      if (!hasPerm('tabs')) { return settle([], cb); }
      var list = [];
      try { list = JSON.parse(__prismExtTabsQuery(EXT_ID, JSON.stringify(q || {}))); } catch(e) { list = []; }
      return settle(list, cb);
    },
    get: function(id, cb){
      if (!hasPerm('tabs')) { return settle(undefined, cb); }
      var raw = __prismExtTabsGet(EXT_ID, id);
      return settle(raw ? JSON.parse(raw) : undefined, cb);
    },
    sendMessage: function(tabId, msg, cb){
      runtime.lastError = { message: 'tabs.sendMessage: content-script receivers are not implemented' };
      var out = settle(undefined, typeof msg === 'function' ? msg : cb);
      runtime.lastError = undefined;
      return out;
    },
    create: function(props, cb){ return settle(undefined, cb); },
    update: function(tabId, props, cb){ return settle(undefined, typeof props === 'function' ? props : cb); },
    remove: function(tabId, cb){ return settle(undefined, cb); },
    onUpdated: new Ev(), onActivated: new Ev(), onCreated: new Ev(), onRemoved: new Ev()
  };
  var permissions = {
    contains: function(p, cb){ var ok = false; try { ok = __prismExtPermissionsContains(EXT_ID, JSON.stringify(p || {})); } catch(e) { ok = false; } return settle(ok, cb); },
    getAll: function(cb){ return settle({ permissions: PERMS.slice(0), origins: HOSTS.slice(0) }, cb); },
    request: function(p, cb){ return permissions.contains(p, cb); },
    remove: function(p, cb){ return settle(false, cb); }
  };
  var i18n = {
    getMessage: function(name){ var m = MANIFEST.messages; if (m && m[name] && typeof m[name].message === 'string') return m[name].message; return ''; },
    getUILanguage: function(){ return 'en-US'; }
  };
  var chromeObj = {
    runtime: runtime,
    storage: { local: localArea, sync: localArea, session: localArea, onChanged: storageOnChanged },
    tabs: tabs,
    action: makeAction(),
    browserAction: makeAction(),
    permissions: permissions,
    i18n: i18n
  };
  try { globalThis.chrome = chromeObj; globalThis.browser = chromeObj; } catch(e) {}
  if (IS_BG) {
    globalThis.__prismExtDispatch = function(json){
      var msg = JSON.parse(json);
      var sender = { id: EXT_ID, url: 'prism-extension://' + EXT_ID + '/content.js' };
      var answered = false; var answer;
      for (var i = 0; i < msgListeners.length; i++) {
        var r = undefined;
        try { r = msgListeners[i](msg, sender, function(resp){ if (!answered) { answered = true; answer = resp; } }); } catch(e) {}
        if (!answered && r !== undefined && typeof r !== 'function') { answered = true; answer = r; }
      }
      if (answered && answer !== undefined) { return JSON.stringify(answer); }
      return undefined;
    };
    globalThis.__prismExtFireInstalled = function(){
      for (var k = 0; k < runtimeOnInstalled._l.length; k++) {
        try { runtimeOnInstalled._l[k]({ reason: 'install', previousVersion: undefined }); } catch(e) {}
      }
    };
  } else {
    globalThis.__prismExtDispatch = function(json){ return undefined; };
  }
})();
"##;
    tpl.replace("__EXT_ID__", &js_quote(&ext.id))
        .replace("__MANIFEST__", &manifest)
        .replace("__PERMS__", &json_list(&ext.permissions))
        .replace("__HOSTS__", &json_list(&ext.host_permissions))
        .replace("__IS_BG__", if is_bg { "true" } else { "false" })
        .replace("__OS__", os)
        .replace("__ARCH__", arch)
}

/// 内容脚本的 `chrome.*` / `browser.*` 兼容前导
pub fn compat_preamble(ext: &Extension) -> String {
    preamble_js(ext, false)
}

/// 后台页的 `chrome.*` / `browser.*` 兼容前导（额外提供 `__prismExtDispatch`）
pub fn background_preamble(ext: &Extension) -> String {
    preamble_js(ext, true)
}

fn read_joined(dir: &Path, files: &[String]) -> String {
    let mut out = String::new();
    for rel in files {
        if let Ok(s) = std::fs::read_to_string(dir.join(rel)) {
            out.push_str(&s);
            out.push_str("\n;\n");
        }
    }
    out
}

/// 后台页 HTML 里 `<script src="...">` 引用的本地脚本（按出现顺序）
pub fn scripts_from_html(path: &Path) -> Vec<String> {
    let Ok(html) = std::fs::read_to_string(path) else { return Vec::new() };
    let lower = html.to_ascii_lowercase();
    let mut out = Vec::new();
    let mut idx = 0usize;
    while let Some(pos) = lower[idx..].find("<script") {
        let start = idx + pos + 7;
        let Some(end_rel) = lower[start..].find('>') else { break };
        let tag = &html[start..start + end_rel];
        idx = start + end_rel + 1;
        let ltag = tag.to_ascii_lowercase();
        if let Some(sp) = ltag.find("src") {
            let rest = &tag[sp + 3..];
            let rest = rest.trim_start();
            if let Some(rest) = rest.strip_prefix('=') {
                let rest = rest.trim_start();
                let q = rest.chars().next();
                if q == Some('"') || q == Some('\'') {
                    let quote = q.unwrap();
                    if let Some(e) = rest[1..].find(quote) {
                        let src = &rest[1..1 + e];
                        if !src.starts_with("http://") && !src.starts_with("https://") && !src.starts_with("//") {
                            out.push(src.trim_start_matches('/').to_string());
                        }
                    }
                }
            }
        }
    }
    out
}

pub fn injections_for(url: &str) -> Vec<Injection> {
    crate::extwe::set_single_tab(url);
    let mut out = Vec::new();
    for ext in discover() {
        if !ext.enabled {
            continue;
        }
        crate::extwe::register_meta(&ext);
        if ext.background.is_some() {
            crate::extwe::ensure_background(&ext);
        }
        for run_at in [RunAt::DocumentStart, RunAt::DocumentEnd, RunAt::DocumentIdle] {
            let mut css = String::new();
            let mut js = String::new();
            for cs in &ext.content_scripts {
                if cs.run_at.unwrap_or(RunAt::DocumentIdle) != run_at || !css_entry_matches(cs, url) {
                    continue;
                }
                css.push_str(&read_joined(&ext.dir, &cs.css));
                js.push_str(&read_joined(&ext.dir, &cs.js));
            }
            if !css.trim().is_empty() || !js.trim().is_empty() {
                out.push(Injection {
                    id: ext.id.clone(),
                    run_at,
                    css,
                    preamble: compat_preamble(&ext),
                    js,
                });
            }
        }
    }
    out
}

/// 把扩展 CSS 注入文档（追加到 body/head 的 `<style>`），返回注入的样式节点数。
pub fn inject_css(doc: &mut crate::dom::Doc, injections: &[Injection]) -> usize {
    use crate::dom::NodeKind;
    let mut n = 0usize;
    for inj in injections {
        if inj.css.trim().is_empty() { continue; }
        let style = doc.create(NodeKind::Element(crate::dom::Element {
            name: "style".into(),
            attrs: vec![("data-prism-extension".into(), inj.id.clone())],
        }));
        let text = doc.create(NodeKind::Text(inj.css.clone()));
        doc.append(style, text);
        let target = doc.find_tag("head").or_else(|| doc.find_tag("body")).unwrap_or_else(|| doc.root());
        doc.append(target, style);
        n += 1;
    }
    n
}

/// 注入扩展脚本时使用的占位 URL（document.currentScript.src）。
pub fn script_url(ext_id: &str) -> String {
    format!("prism-extension://{ext_id}/content.js")
}

pub fn display_path(p: &Path) -> String {
    p.to_string_lossy().to_string()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn wildcard_patterns() {
        assert!(pattern_matches("*://*/*", "https://example.com/a"));
        assert!(pattern_matches("https://example.com/*", "https://example.com/a/b"));
        assert!(!pattern_matches("https://example.com/*", "https://other.com/a"));
        assert!(pattern_matches("*://*.example.com/*", "https://sub.example.com/x"));
        assert!(pattern_matches("*", "file:///tmp/a.html"));
        assert!(pattern_matches("<all_urls>", "file:///tmp/a.html"));
    }

    #[test]
    fn mini_json_parses_nested_manifest_shapes() {
        let v = jparse(r#"{"name":"中文名","n":2,"arr":["a","b"],"obj":{"k":true,"s":"x\"y"},"z":null}"#).unwrap();
        assert_eq!(v.get("name").and_then(|x| x.as_str()), Some("中文名"));
        assert_eq!(v.get("n").and_then(|x| x.as_f64()), Some(2.0));
        assert_eq!(v.get("arr").unwrap().str_list(), vec!["a", "b"]);
        assert_eq!(v.get("obj").unwrap().get("s").and_then(|x| x.as_str()), Some("x\"y"));
        assert!(jparse("{bad").is_none());
    }

    #[test]
    fn discover_and_inject_extension() {
        let _guard = crate::TEST_GLOBAL_LOCK.lock().unwrap_or_else(|e| e.into_inner());
        let dir = std::env::temp_dir().join(format!("prism_ext_{}", std::process::id()));
        let ext_dir = dir.join("demo-ext");
        let _ = std::fs::create_dir_all(&ext_dir);
        std::fs::write(
            ext_dir.join("manifest.json"),
            r#"{"name":"Demo Ext","matches":["*://*/*"],"js":"content.js","css":"style.css","description":"d"}"#,
        )
        .unwrap();
        std::fs::write(ext_dir.join("content.js"), "console.log('ext-loaded')").unwrap();
        std::fs::write(ext_dir.join("style.css"), ".ext { color: red }").unwrap();
        std::env::set_var("PRISM_EXTENSIONS_DIR", &dir);
        let list = discover();
        assert_eq!(list.len(), 1);
        assert_eq!(list[0].name, "Demo Ext");
        assert!(list[0].enabled);
        let inj = injections_for("https://example.com/page");
        assert_eq!(inj.len(), 1);
        assert_eq!(inj[0].run_at, RunAt::DocumentEnd);
        assert!(inj[0].css.contains("color: red"));
        assert!(inj[0].js.contains("ext-loaded"));
        assert!(inj[0].preamble.contains("getManifest") && inj[0].preamble.contains("storage"));
        assert!(inj[0].preamble.contains("permissions") && inj[0].preamble.contains("action"));
        set_enabled("demo-ext", false);
        assert!(injections_for("https://example.com/page").is_empty());
        set_enabled("demo-ext", true);
        assert_eq!(injections_for("https://example.com/page").len(), 1);
        std::env::remove_var("PRISM_EXTENSIONS_DIR");
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn discover_mv3_content_scripts_background_and_permissions() {
        let _guard = crate::TEST_GLOBAL_LOCK.lock().unwrap_or_else(|e| e.into_inner());
        let dir = std::env::temp_dir().join(format!("prism_ext_mv3_{}", std::process::id()));
        let ext_dir = dir.join("mv3-ext");
        let _ = std::fs::create_dir_all(&ext_dir);
        std::fs::write(
            ext_dir.join("manifest.json"),
            r#"{
              "manifest_version": 3,
              "name": "MV3 Ext",
              "version": "2.1.0",
              "permissions": ["storage", "tabs", "https://api.example.com/*"],
              "host_permissions": ["*://*.example.com/*"],
              "background": { "service_worker": "bg.js" },
              "action": { "default_title": "MV3", "default_popup": "popup.html" },
              "content_scripts": [
                { "matches": ["*://*.example.com/*"], "exclude_matches": ["*://admin.example.com/*"], "js": ["a.js", "b.js"], "css": ["a.css"], "run_at": "document_start" },
                { "matches": ["<all_urls>"], "js": ["late.js"], "run_at": "document_idle" }
              ],
              "messages": { "hello": { "message": "Hi" } }
            }"#,
        )
        .unwrap();
        for f in ["a.js", "b.js", "late.js", "bg.js"] {
            std::fs::write(ext_dir.join(f), format!("/* {f} */")).unwrap();
        }
        std::fs::write(ext_dir.join("a.css"), "body{color:blue}").unwrap();
        std::env::set_var("PRISM_EXTENSIONS_DIR", &dir);
        let list = discover();
        assert_eq!(list.len(), 1);
        let e = &list[0];
        assert_eq!(e.manifest_version, 3);
        assert_eq!(e.permissions, vec!["storage", "tabs"]);
        assert!(e.host_permissions.contains(&"https://api.example.com/*".to_string()));
        assert!(e.host_permissions.contains(&"*://*.example.com/*".to_string()));
        assert_eq!(e.content_scripts.len(), 2);
        assert_eq!(e.action.as_ref().unwrap().default_title, "MV3");
        assert_eq!(e.background.as_ref().unwrap().service_worker.as_deref(), Some("bg.js"));
        // admin 子域被 exclude_matches 排除：只剩 document_idle 那条
        let inj = injections_for("https://admin.example.com/x");
        assert!(inj.iter().all(|i| i.run_at == RunAt::DocumentIdle));
        assert!(inj.iter().any(|i| i.js.contains("late.js")));
        // 普通子域：document_start 拿到 a.js+b.js+a.css，document_idle 拿到 late.js
        let inj = injections_for("https://www.example.com/x");
        let start = inj.iter().find(|i| i.run_at == RunAt::DocumentStart).expect("应有 document_start 注入");
        assert!(start.js.contains("a.js") && start.js.contains("b.js"));
        assert!(start.css.contains("color:blue"));
        assert!(inj.iter().any(|i| i.run_at == RunAt::DocumentIdle && i.js.contains("late.js")));
        assert!(inj.iter().any(|i| i.run_at == RunAt::DocumentIdle && i.js.contains("late.js") && i.preamble.contains("\"storage\"")));
        // 内部页面：<all_urls> 的 document_idle 仍注入，但 document_start/end 的 *.example.com 规则不命中
        let other = injections_for("prism://internal/");
        assert!(other.iter().all(|i| i.run_at == RunAt::DocumentIdle));
        assert!(!other.iter().any(|i| i.js.contains("a.js")));
        assert!(crate::extwe::background_running("mv3-ext"));
        assert!(crate::extwe::has_permission("mv3-ext", "storage"));
        assert!(!crate::extwe::has_permission("mv3-ext", "webRequest"));
        std::env::remove_var("PRISM_EXTENSIONS_DIR");
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn scripts_from_background_page_html() {
        let p = std::env::temp_dir().join(format!("prism_ext_bg_{}.html", std::process::id()));
        std::fs::write(&p, r#"<html><head><script src="lib/a.js"></script><script src='b.js'></script><script>inline()</script><script src="https://cdn.example.com/x.js"></script></head></html>"#).unwrap();
        let s = scripts_from_html(&p);
        assert_eq!(s, vec!["lib/a.js".to_string(), "b.js".to_string()]);
        let _ = std::fs::remove_file(&p);
    }
}
