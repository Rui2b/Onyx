//! P2 轻量扩展机制：从 `~/.prism-extensions/<id>/manifest.json` 读取内容脚本扩展。
//!
//! manifest 支持字段：
//! `name`、`matches`（URL 通配模式数组）、`js`（脚本相对路径）、`css`（样式相对路径，可选）。
//! 扩展在页面加载时按其匹配规则注入 CSS/JS；`disabled` 文件记录被禁用的扩展 id。

use std::path::{Path, PathBuf};

#[derive(Clone, Debug)]
pub struct Extension {
    pub id: String,
    pub dir: PathBuf,
    pub name: String,
    pub matches: Vec<String>,
    pub js: Option<String>,
    pub css: Option<String>,
    pub enabled: bool,
    pub description: String,
    pub version: String,
    pub permissions: Vec<String>,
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

/// 极简 JSON 字段读取：只取本模块 manifest 需要的字符串/字符串数组字段。
fn json_string_field(text: &str, key: &str) -> Option<String> {
    let needle = format!("\"{key}\"");
    let pos = text.find(&needle)?;
    let mut rest = &text[pos + needle.len()..];
    rest = rest.trim_start();
    if !rest.starts_with(':') { return None; }
    rest = rest[1..].trim_start();
    if !rest.starts_with('"') { return None; }
    let mut out = String::new();
    let mut chars = rest[1..].chars();
    while let Some(c) = chars.next() {
        match c {
            '"' => return Some(out),
            '\\' => {
                if let Some(n) = chars.next() {
                    out.push(match n {
                        'n' => '\n',
                        't' => '\t',
                        'r' => '\r',
                        other => other,
                    });
                }
            }
            _ => out.push(c),
        }
    }
    None
}

fn json_array_field(text: &str, key: &str) -> Vec<String> {
    let needle = format!("\"{key}\"");
    let Some(pos) = text.find(&needle) else { return Vec::new() };
    let rest = &text[pos + needle.len()..];
    let Some(colon) = rest.find(':') else { return Vec::new() };
    let rest = &rest[colon + 1..];
    let Some(start) = rest.find('[') else { return Vec::new() };
    let rest = &rest[start + 1..];
    let Some(end) = rest.find(']') else { return Vec::new() };
    let arr = &rest[..end];
    let mut out = Vec::new();
    let mut chars = arr.chars().peekable();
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
        let id = dir.file_name().map(|s| s.to_string_lossy().to_string()).unwrap_or_default();
        let name = json_string_field(&text, "name").unwrap_or_else(|| id.clone());
        let matches = json_array_field(&text, "matches");
        let js = json_string_field(&text, "js");
        let css = json_string_field(&text, "css");
        let description = json_string_field(&text, "description").unwrap_or_default();
        let version = json_string_field(&text, "version").unwrap_or_else(|| "0.0.0".into());
        let permissions = json_array_field(&text, "permissions");
        if matches.is_empty() && js.is_none() && css.is_none() { continue; }
        let enabled = !disabled.iter().any(|d| d == &id);
        out.push(Extension { id, dir, name, matches, js, css, enabled, description, version, permissions });
    }
    out.sort_by(|a, b| a.id.cmp(&b.id));
    out
}

/// URL 通配匹配：`*` 匹配任意字符，`://` 等普通字符精确匹配；不区分 scheme 大小写。
pub fn pattern_matches(pattern: &str, url: &str) -> bool {
    let pat = pattern.trim();
    if pat.is_empty() { return false; }
    if pat == "*" || pat == "*://*/*" { return true; }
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

/// 返回当前 URL 命中且已启用的扩展，以及它们要注入的 CSS/JS 源码。
pub struct Injection {
    pub id: String,
    pub css: String,
    /// P3：注入脚本前执行的兼容 API 前导（chrome.runtime/storage.local）。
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

/// P3：为内容脚本提供基础 `chrome.*` / `browser.*` 兼容层。
/// 当前实现 runtime.id/getManifest 与 storage.local（按扩展前缀存 localStorage）。
pub fn compat_preamble(ext: &Extension) -> String {
    let id = js_quote(&ext.id);
    let name = js_quote(&ext.name);
    let version = js_quote(&ext.version);
    format!(r#"(function(){{
  var prefix = "__prism_ext_{id}__";
  var enc = JSON.stringify;
  var storage = {{
    get: function(keys, cb) {{
      var out = {{}};
      var list = null;
      if (typeof keys === 'undefined' || keys === null) {{
        list = [];
        for (var i=0;i<localStorage.length;i++) {{
          var k = localStorage.key(i);
          if (k && k.indexOf(prefix) === 0) list.push(k.slice(prefix.length));
        }}
      }} else if (typeof keys === 'string') {{ list = [keys]; }}
      else if (Array.isArray(keys)) {{ list = keys; }}
      else if (typeof keys === 'object') {{
        list = Object.keys(keys);
        for (var j=0;j<list.length;j++) out[list[j]] = keys[list[j]];
      }}
      for (var n=0;n<(list||[]).length;n++) {{
        var key = list[n];
        var raw = localStorage.getItem(prefix + key);
        if (raw !== null) {{ try {{ out[key] = JSON.parse(raw); }} catch(e) {{ out[key] = raw; }} }}
      }}
      if (typeof cb === 'function') cb(out);
      return Promise.resolve(out);
    }},
    set: function(obj, cb) {{
      if (obj) for (var k in obj) if (Object.prototype.hasOwnProperty.call(obj,k)) localStorage.setItem(prefix+k, enc(obj[k]));
      if (typeof cb === 'function') cb();
      return Promise.resolve();
    }},
    remove: function(keys, cb) {{
      var list = Array.isArray(keys) ? keys : [keys];
      for (var i=0;i<list.length;i++) localStorage.removeItem(prefix+list[i]);
      if (typeof cb === 'function') cb();
      return Promise.resolve();
    }},
    clear: function(cb) {{
      var del = [];
      for (var i=0;i<localStorage.length;i++) {{
        var k = localStorage.key(i);
        if (k && k.indexOf(prefix) === 0) del.push(k);
      }}
      for (var j=0;j<del.length;j++) localStorage.removeItem(del[j]);
      if (typeof cb === 'function') cb();
      return Promise.resolve();
    }}
  }};
  var runtime = {{
    id: {id},
    getManifest: function() {{ return {{ name: {name}, version: {version} }}; }},
    sendMessage: function(msg, cb) {{ if (typeof cb === 'function') cb(undefined); return Promise.resolve(undefined); }},
    onMessage: {{ addListener: function(){{}} }}
  }};
  if (typeof globalThis.chrome === 'undefined') globalThis.chrome = {{ runtime: runtime, storage: {{ local: storage }} }};
  if (typeof globalThis.browser === 'undefined') globalThis.browser = globalThis.chrome;
}})();
"#)
}

pub fn injections_for(url: &str) -> Vec<Injection> {
    let mut out = Vec::new();
    for ext in discover() {
        if !ext.enabled || !matches_url(&ext, url) {
            continue;
        }
        let mut css = String::new();
        if let Some(rel) = &ext.css {
            if let Ok(s) = std::fs::read_to_string(ext.dir.join(rel)) {
                css = s;
            }
        }
        let mut js = String::new();
        if let Some(rel) = &ext.js {
            if let Ok(s) = std::fs::read_to_string(ext.dir.join(rel)) {
                js = s;
            }
        }
        if !css.trim().is_empty() || !js.trim().is_empty() {
            out.push(Injection { id: ext.id.clone(), css, preamble: compat_preamble(&ext), js });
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
        assert!(inj[0].css.contains("color: red"));
        assert!(inj[0].js.contains("ext-loaded"));
        assert!(inj[0].preamble.contains("getManifest") && inj[0].preamble.contains("storage"));
        set_enabled("demo-ext", false);
        assert!(injections_for("https://example.com/page").is_empty());
        set_enabled("demo-ext", true);
        assert_eq!(injections_for("https://example.com/page").len(), 1);
        std::env::remove_var("PRISM_EXTENSIONS_DIR");
        let _ = std::fs::remove_dir_all(&dir);
    }
}
