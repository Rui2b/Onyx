//! 自研网络层：HTTP/1.1 客户端（自写报文解析）+ TLS（rustls）+ gzip 解压（复用自研 inflate）。

use std::io::{Read, Write};
use std::net::{TcpStream, ToSocketAddrs};
use std::time::Duration;

use crate::deflate::inflate;
use crate::url::Url;

pub struct Response {
    pub status: u16,
    pub headers: Vec<(String, String)>,
    pub body: Vec<u8>,
    pub url: Url,
}

impl Response {
    pub fn header(&self, name: &str) -> Option<&str> {
        self.headers
            .iter()
            .find(|(k, _)| k.eq_ignore_ascii_case(name))
            .map(|(_, v)| v.as_str())
    }
}

fn connect_tcp(host: &str, port: u16) -> Result<TcpStream, String> {
    let addrs = (host, port)
        .to_socket_addrs()
        .map_err(|e| format!("DNS 解析失败 {host}: {e}"))?;
    let mut last = format!("无法连接 {host}:{port}");
    for a in addrs {
        match TcpStream::connect_timeout(&a, Duration::from_secs(10)) {
            Ok(s) => {
                let _ = s.set_read_timeout(Some(Duration::from_secs(20)));
                let _ = s.set_write_timeout(Some(Duration::from_secs(20)));
                let _ = s.set_nodelay(true);
                return Ok(s);
            }
            Err(e) => last = format!("连接 {a} 失败: {e}"),
        }
    }
    Err(last)
}

enum Stream {
    Plain(TcpStream),
    #[cfg(feature = "tls")]
    Tls(Box<rustls::StreamOwned<rustls::ClientConnection, TcpStream>>),
}

impl Read for Stream {
    fn read(&mut self, buf: &mut [u8]) -> std::io::Result<usize> {
        match self {
            Stream::Plain(s) => s.read(buf),
            #[cfg(feature = "tls")]
            Stream::Tls(s) => s.read(buf),
        }
    }
}

impl Write for Stream {
    fn write(&mut self, buf: &[u8]) -> std::io::Result<usize> {
        match self {
            Stream::Plain(s) => s.write(buf),
            #[cfg(feature = "tls")]
            Stream::Tls(s) => s.write(buf),
        }
    }
    fn flush(&mut self) -> std::io::Result<()> {
        match self {
            Stream::Plain(s) => s.flush(),
            #[cfg(feature = "tls")]
            Stream::Tls(s) => s.flush(),
        }
    }
}

/// 全局只构建一次 TLS 配置：根证书 PEM 解析、证书库排序都很贵，
/// 之前每个请求都重读 /etc/ssl 的 200 多张根证书，apple.com 这种几十张图的页面
/// 光建配置就要好几秒。
#[cfg(feature = "tls")]
fn tls_config() -> std::sync::Arc<rustls::ClientConfig> {
    static CFG: std::sync::OnceLock<std::sync::Arc<rustls::ClientConfig>> = std::sync::OnceLock::new();
    CFG.get_or_init(|| {
        let mut roots = rustls::RootCertStore::empty();
        roots.extend(webpki_roots::TLS_SERVER_ROOTS.iter().cloned());
        let system = load_system_roots(&mut roots);
        if std::env::var("PRISM_TLS_DEBUG").is_ok() {
            eprintln!("[tls] 根证书 {} 张（内置 {} + 系统）", roots.len(), system);
        }
        std::sync::Arc::new(
            rustls::ClientConfig::builder()
                .with_root_certificates(roots)
                .with_no_client_auth(),
        )
    })
    .clone()
}

#[cfg(feature = "tls")]
fn tls_connect(host: &str, port: u16) -> Result<Stream, String> {
    let prof = std::env::var("PRISM_TLS_DEBUG").is_ok();
    let t0 = std::time::Instant::now();
    let config = tls_config();
    let name = rustls::pki_types::ServerName::try_from(host.to_owned())
        .map_err(|e| format!("SNI 名称非法 {host}: {e}"))?;
    let conn = rustls::ClientConnection::new(config, name)
        .map_err(|e| format!("TLS 初始化失败: {e}"))?;
    let sock = connect_tcp(host, port)?;
    if prof { eprintln!("[tls] {host}: tcp+cfg {:?}", t0.elapsed()); }
    Ok(Stream::Tls(Box::new(rustls::StreamOwned::new(conn, sock))))
}

/// 读取系统 CA 包（PEM），这样企业代理/自签根也能被浏览器信任。
#[cfg(feature = "tls")]
fn load_system_roots(store: &mut rustls::RootCertStore) -> usize {
    let paths = [
        "/etc/ssl/certs/ca-certificates.crt",
        "/etc/pki/tls/certs/ca-bundle.crt",
        "/etc/ssl/cert.pem",
        "/usr/local/share/ca-certificates/ca-certificates.crt",
    ];
    for p in paths {
        if let Ok(pem) = std::fs::read_to_string(p) {
            let mut ders = Vec::new();
            for block in pem.split("-----BEGIN CERTIFICATE-----").skip(1) {
                let body: String = block.chars().take_while(|c| *c != '-').collect();
                let clean: String = body.chars().filter(|c| !c.is_whitespace()).collect();
                if let Some(der) = base64_decode(&clean) {
                    ders.push(rustls::pki_types::CertificateDer::from(der));
                }
            }
            if !ders.is_empty() {
                return store.add_parsable_certificates(ders).0;
            }
        }
    }
    0
}

/// 标准 base64 解码（自研，无依赖）。
pub fn base64_decode(s: &str) -> Option<Vec<u8>> {
    let mut out = Vec::with_capacity(s.len() * 3 / 4 + 3);
    let mut acc = 0u32;
    let mut bits = 0u32;
    for c in s.bytes() {
        let v = match c {
            b'A'..=b'Z' => c - b'A',
            b'a'..=b'z' => c - b'a' + 26,
            b'0'..=b'9' => c - b'0' + 52,
            b'+' => 62,
            b'/' => 63,
            b'=' => break,
            _ => return None,
        } as u32;
        acc = (acc << 6) | v;
        bits += 6;
        if bits >= 8 {
            bits -= 8;
            out.push(((acc >> bits) & 0xFF) as u8);
        }
    }
    Some(out)
}

#[cfg(not(feature = "tls"))]
fn tls_connect(_host: &str, _port: u16) -> Result<Stream, String> {
    Err("此构建未启用 TLS（用 --features tls 重新编译）".to_string())
}

fn open_stream(url: &Url) -> Result<Stream, String> {
    if url.scheme == "https" {
        tls_connect(&url.host, url.port)
    } else {
        Ok(Stream::Plain(connect_tcp(&url.host, url.port)?))
    }
}


// ---------------------------------------------------------------- Cookie 罐
// 浏览器级持久 Cookie：按域名/路径/Secure 匹配，~/.prism-cookies 落盘。
// fetch 导航/资源请求自动带 Cookie 并收集 Set-Cookie，document.cookie 也读写同一份。

#[derive(Clone, Debug)]
struct Cookie {
    name: String,
    value: String,
    domain: String,
    path: String,
    secure: bool,
    http_only: bool,
    host_only: bool,
}

fn cookie_file() -> std::path::PathBuf {
    if let Some(p) = std::env::var_os("PRISM_COOKIE_FILE") {
        if !p.is_empty() {
            return std::path::PathBuf::from(p);
        }
    }
    let home = std::env::var_os("HOME")
        .filter(|h| !h.is_empty())
        .or_else(|| std::env::var_os("USERPROFILE").filter(|h| !h.is_empty()))
        .map(std::path::PathBuf::from)
        .unwrap_or_else(|| std::path::PathBuf::from("."));
    home.join(".prism-cookies")
}

fn load_cookies() -> Vec<Cookie> {
    let text = std::fs::read_to_string(cookie_file()).unwrap_or_default();
    let mut out = Vec::new();
    for line in text.lines() {
        let f: Vec<&str> = line.split('\t').collect();
        if f.len() < 7 { continue; }
        out.push(Cookie {
            domain: f[0].to_ascii_lowercase(),
            path: f[1].to_string(),
            secure: f[2] == "1",
            http_only: f[3] == "1",
            host_only: f[4] == "1",
            name: f[5].to_string(),
            value: f[6..].join("\t"),
        });
    }
    out
}

fn save_cookies(list: &[Cookie]) {
    if is_private_mode() {
        return;
    }
    let mut s = String::new();
    for c in list {
        s.push_str(&format!(
            "{}\t{}\t{}\t{}\t{}\t{}\t{}\n",
            c.domain, c.path, if c.secure { 1 } else { 0 }, if c.http_only { 1 } else { 0 },
            if c.host_only { 1 } else { 0 }, c.name, c.value.replace(['\n', '\r', '\t'], " ")
        ));
    }
    let _ = std::fs::write(cookie_file(), s);
}

static PRIVATE_MODE: std::sync::atomic::AtomicBool = std::sync::atomic::AtomicBool::new(false);

/// 当前是否处于无痕/隐私模式（由会话工具栏按钮或无头 `--private` 切换）。
pub fn is_private_mode() -> bool {
    PRIVATE_MODE.load(std::sync::atomic::Ordering::Relaxed)
}

/// 切换无痕模式：进入时使用独立的内存 Cookie 罐（不读不写 `~/.prism-cookies`），
/// 退出时清空该内存罐，普通 Cookie 恢复可用。
pub fn set_private_mode(on: bool) {
    let was = PRIVATE_MODE.swap(on, std::sync::atomic::Ordering::SeqCst);
    if on && !was {
        if let Some(m) = private_jar_lock() {
            m.lock().unwrap().clear();
        }
    } else if !on && was {
        if let Some(m) = private_jar_lock() {
            m.lock().unwrap().clear();
        }
    }
}

fn private_jar_lock() -> Option<&'static std::sync::Mutex<Vec<Cookie>>> {
    static PJAR: std::sync::OnceLock<std::sync::Mutex<Vec<Cookie>>> = std::sync::OnceLock::new();
    // OnceLock 无法判断是否已初始化，直接用 get_or_init 总是返回同一实例
    Some(PJAR.get_or_init(|| std::sync::Mutex::new(Vec::new())))
}

fn jar() -> &'static std::sync::Mutex<Vec<Cookie>> {
    static JAR: std::sync::OnceLock<std::sync::Mutex<Vec<Cookie>>> = std::sync::OnceLock::new();
    if is_private_mode() {
        return private_jar_lock().unwrap();
    }
    JAR.get_or_init(|| std::sync::Mutex::new(load_cookies()))
}

fn default_cookie_path(url: &Url) -> String {
    let p = &url.path;
    match p.rfind('/') {
        Some(0) | None => "/".to_string(),
        Some(i) => p[..i].to_string(),
    }
}

fn domain_matches(req_host: &str, c: &Cookie) -> bool {
    if c.host_only {
        req_host == c.domain
    } else {
        req_host == c.domain || req_host.ends_with(&format!(".{}", c.domain))
    }
}

fn path_matches(req_path: &str, cpath: &str) -> bool {
    if req_path == cpath { return true; }
    if !req_path.starts_with(cpath) { return false; }
    cpath.ends_with('/') || req_path.as_bytes().get(cpath.len()) == Some(&b'/')
}

fn store_set_cookie(url: &Url, raw: &str) {
    let mut parts = raw.split(';');
    let Some((name, value)) = parts.next().and_then(|p| p.split_once('=')) else { return };
    let name = name.trim().to_string();
    if name.is_empty() { return; }
    let value = value.trim().to_string();
    let mut c = Cookie {
        name,
        value,
        domain: url.host.clone(),
        path: default_cookie_path(url),
        secure: false,
        http_only: false,
        host_only: true,
    };
    let mut expires_now = false;
    for attr in parts {
        let attr = attr.trim();
        let lower = attr.to_ascii_lowercase();
        if lower == "secure" {
            c.secure = true;
        } else if lower == "httponly" {
            c.http_only = true;
        } else if let Some(v) = lower.strip_prefix("path=") {
            c.path = attr[5..].trim().to_string();
            if c.path.is_empty() || !c.path.starts_with('/') { c.path = "/".into(); }
        } else if let Some(_v) = lower.strip_prefix("domain=") {
            let d = attr[7..].trim().trim_start_matches('.').to_ascii_lowercase();
            // 拒绝不属于请求域的 Domain（防止跨站写 Cookie）
            if !d.is_empty() && (url.host == d || url.host.ends_with(&format!(".{d}"))) {
                c.domain = d;
                c.host_only = false;
            }
        } else if let Some(v) = lower.strip_prefix("max-age=") {
            if let Ok(secs) = v.trim().parse::<i64>() {
                if secs <= 0 { expires_now = true; }
            }
        } else if let Some(v) = lower.strip_prefix("expires=") {
            if v.contains("1970") || v.contains("1969") { expires_now = true; }
        }
    }
    let mut g = jar().lock().unwrap();
    g.retain(|x| !(x.name == c.name && x.domain == c.domain && x.path == c.path));
    if !expires_now {
        g.push(c);
    }
    save_cookies(&g);
}

fn cookie_header_for_url(url: &Url) -> String {
    let g = jar().lock().unwrap();
    let mut out = Vec::new();
    for c in g.iter() {
        if c.secure && url.scheme != "https" { continue; }
        if !domain_matches(&url.host, c) { continue; }
        if !path_matches(&url.path, &c.path) { continue; }
        out.push(format!("{}={}", c.name, c.value));
    }
    out.join("; ")
}

/// document.cookie getter：不暴露 HttpOnly
pub fn document_cookie_get(url: &str) -> String {
    let Ok(u) = Url::parse(url) else { return String::new() };
    let g = jar().lock().unwrap();
    let mut out = Vec::new();
    for c in g.iter() {
        if c.http_only { continue; }
        if c.secure && u.scheme != "https" { continue; }
        if !domain_matches(&u.host, c) { continue; }
        if !path_matches(&u.path, &c.path) { continue; }
        out.push(format!("{}={}", c.name, c.value));
    }
    out.join("; ")
}

/// document.cookie setter：不允许脚本设置 HttpOnly（直接丢弃该属性）
pub fn document_cookie_set(url: &str, cookie: &str) {
    let Ok(u) = Url::parse(url) else { return };
    let cleaned = cookie.replace("httponly", "").replace("HttpOnly", "");
    store_set_cookie(&u, &cleaned);
}

/// 两个 URL 是否同源（协议 + 主机 + 端口）
pub fn same_origin(a: &Url, b: &Url) -> bool {
    a.scheme == b.scheme && a.host == b.host && a.port == b.port
}

pub fn origin_of(url: &Url) -> String {
    let default = if url.scheme == "https" { 443 } else { 80 };
    if url.port == default {
        format!("{}://{}", url.scheme, url.host)
    } else {
        format!("{}://{}:{}", url.scheme, url.host, url.port)
    }
}

pub fn fetch(url: &Url) -> Result<Response, String> {
    fetch_request(url, "GET", None, None, &[], None, true, 5)
}

/// 以 application/x-www-form-urlencoded 提交一个表单（POST）——导航级请求，带 Cookie
pub fn post_form(url: &Url, body: &[u8]) -> Result<Response, String> {
    fetch_request(url, "POST", Some(body), None, &[], None, true, 5)
}

/// 提交 multipart/form-data（文件上传）
pub fn post_multipart(url: &Url, content_type: &str, body: &[u8]) -> Result<Response, String> {
    let headers = vec![("Content-Type".to_string(), content_type.to_string())];
    fetch_request(url, "POST", Some(body), None, &headers, None, true, 5)
}

/// 抓取资源；`want` 用于给 Accept 头（css/image 等）。
pub fn fetch_with(url: &Url, max_redirects: usize, want: Option<&str>) -> Result<Response, String> {
    fetch_request(url, "GET", None, want, &[], None, true, max_redirects)
}

/// JS fetch：带页面 origin 的 CORS 请求。
/// 跨源时自动发 Origin 头、非简单请求先 OPTIONS 预检、校验 ACAO。
pub fn fetch_cors(
    url: &Url,
    origin: &str,
    method: &str,
    body: Option<&[u8]>,
    headers: &[(String, String)],
) -> Result<Response, String> {
    let method_up = method.to_ascii_uppercase();
    let base = Url::parse(origin).ok();
    let cross = base.as_ref().map(|b| !same_origin(b, url)).unwrap_or(true);
    if !cross {
        let mut hs = headers.to_vec();
        if body.is_some() && !hs.iter().any(|(k, _)| k.eq_ignore_ascii_case("content-type")) {
            hs.push(("Content-Type".into(), "text/plain;charset=UTF-8".into()));
        }
        return fetch_request(url, &method_up, body, None, &hs, None, true, 5);
    }
    // 跨源：判断要不要预检（非 GET/HEAD/POST，或带自定义头）
    let simple_method = matches!(method_up.as_str(), "GET" | "HEAD" | "POST");
    let has_non_simple_header = headers.iter().any(|(k, _)| {
        !matches!(k.to_ascii_lowercase().as_str(), "accept" | "accept-language" | "content-language" | "content-type")
    });
    let simple_ct = headers.iter().all(|(k, v)| {
        !k.eq_ignore_ascii_case("content-type")
            || matches!(
                v.split(';').next().unwrap_or("").trim().to_ascii_lowercase().as_str(),
                "text/plain" | "application/x-www-form-urlencoded" | "multipart/form-data"
            )
    });
    if !simple_method || has_non_simple_header || !simple_ct {
        let mut pre_headers = vec![
            ("Origin".into(), origin.to_string()),
            ("Access-Control-Request-Method".into(), method_up.clone()),
        ];
        if !headers.is_empty() {
            let names: Vec<String> = headers.iter().map(|(k, _)| k.to_ascii_lowercase()).collect();
            pre_headers.push(("Access-Control-Request-Headers".into(), names.join(", ")));
        }
        let pre = fetch_request(url, "OPTIONS", None, None, &pre_headers, Some(origin), false, 5)?;
        if pre.status < 200 || pre.status >= 300 {
            return Err(format!("CORS 预检失败：HTTP {}", pre.status));
        }
        let acao = pre.header("access-control-allow-origin").unwrap_or("");
        if acao != "*" && acao != origin {
            return Err("CORS 预检被拒绝：Access-Control-Allow-Origin 不匹配".into());
        }
        let acam = pre.header("access-control-allow-methods").unwrap_or("");
        if !acam.split(',').any(|m| m.trim().eq_ignore_ascii_case(&method_up)) {
            return Err(format!("CORS 预检被拒绝：未允许方法 {method_up}"));
        }
    }
    let mut hs = headers.to_vec();
    if body.is_some() && !hs.iter().any(|(k, _)| k.eq_ignore_ascii_case("content-type")) {
        hs.push(("Content-Type".into(), "text/plain;charset=UTF-8".into()));
    }
    let resp = fetch_request(url, &method_up, body, None, &hs, Some(origin), false, 5)?;
    let _ = origin;
    Ok(resp)
}

/// 发起请求并跟随重定向。`origin_override` 用于给跨源请求附加 Origin 头并关闭 Cookie。
fn fetch_request(
    url: &Url,
    method: &str,
    body: Option<&[u8]>,
    want: Option<&str>,
    headers: &[(String, String)],
    origin_override: Option<&str>,
    send_cookies: bool,
    max_redirects: usize,
) -> Result<Response, String> {
    let mut current = url.clone();
    let mut cur_method = method.to_string();
    let mut cur_body = body.map(|b| b.to_vec());
    let mut hops = 0usize;
    let mut req_headers: Vec<(String, String)> = headers.to_vec();
    if let Some(origin) = origin_override {
        if !req_headers.iter().any(|(k, _)| k.eq_ignore_ascii_case("origin")) {
            req_headers.push(("Origin".into(), origin.to_string()));
        }
    }
    loop {
        let cross = origin_override
            .and_then(|o| Url::parse(o).ok())
            .map(|b| !same_origin(&b, &current))
            .unwrap_or(false);
        let resp = fetch_once(&current, want, &cur_method, cur_body.as_deref(), &req_headers, send_cookies && !cross)?;
        let status = resp.status;
        if matches!(status, 301 | 302 | 303 | 307 | 308) {
            if let Some(loc) = resp.header("location").map(|s| s.to_string()) {
                if hops < max_redirects {
                    if let Some(next) = current.resolve(&loc) {
                        if matches!(status, 303) || (matches!(status, 301 | 302) && cur_method == "POST") {
                            cur_method = "GET".into();
                            cur_body = None;
                            req_headers.retain(|(k, _)| !k.eq_ignore_ascii_case("content-type") && !k.eq_ignore_ascii_case("content-length"));
                        }
                        current = next;
                        hops += 1;
                        continue;
                    }
                }
            }
        }
        // 跨源 fetch 的响应必须带匹配的 ACAO 才允许页面读取
        if cross {
            let acao = resp.header("access-control-allow-origin").unwrap_or("");
            let origin = origin_override.unwrap_or("");
            if acao != "*" && acao != origin {
                return Err(format!("CORS 阻止读取 {}：缺少匹配的 Access-Control-Allow-Origin", current.display()));
            }
        }
        return Ok(resp);
    }
}

fn fetch_once(
    url: &Url,
    want: Option<&str>,
    method: &str,
    body: Option<&[u8]>,
    headers: &[(String, String)],
    send_cookies: bool,
) -> Result<Response, String> {
    let prof = std::env::var("PRISM_TLS_DEBUG").is_ok();
    let t_open = std::time::Instant::now();
    let mut stream = open_stream(url)?;
    let open_ms = t_open.elapsed().as_millis();
    let mut extra = String::new();
    let mut has_ct = false;
    let mut has_cl = false;
    for (k, v) in headers {
        if k.eq_ignore_ascii_case("content-type") { has_ct = true; }
        if k.eq_ignore_ascii_case("content-length") { has_cl = true; }
        extra.push_str(&format!("{k}: {v}\r\n"));
    }
    if let Some(b) = body {
        if !has_ct {
            extra.push_str("Content-Type: application/x-www-form-urlencoded\r\n");
        }
        if !has_cl {
            extra.push_str(&format!("Content-Length: {}\r\n", b.len()));
        }
    }
    if send_cookies {
        let ck = cookie_header_for_url(url);
        if !ck.is_empty() {
            extra.push_str(&format!("Cookie: {ck}\r\n"));
        }
    }
    let mut req = format!(
        "{} {} HTTP/1.1\r\nHost: {}\r\nUser-Agent: Prism/1.0 (+Onyx; pure-rust engine)\r\nAccept: {}\r\nAccept-Encoding: gzip\r\n{}\r\nConnection: close\r\n\r\n",
        method,
        url.request_target(),
        url.host_header(),
        want.unwrap_or("text/html,application/xhtml+xml,text/plain;q=0.9,*/*;q=0.8"),
        extra
    )
    .into_bytes();
    if let Some(b) = body {
        req.extend_from_slice(b);
    }
    let t_req = std::time::Instant::now();
    stream
        .write_all(&req)
        .map_err(|e| format!("发送请求失败: {e}"))?;
    let _ = stream.flush();
    let write_ms = t_req.elapsed().as_millis();

    let mut raw = Vec::new();
    let mut buf = [0u8; 16384];
    let mut head_parsed = false;
    let mut content_len: Option<usize> = None;
    let mut chunked_resp = false;
    loop {
        match stream.read(&mut buf) {
            Ok(0) => break,
            Ok(n) => {
                raw.extend_from_slice(&buf[..n]);
                if raw.len() > 48 * 1024 * 1024 {
                    return Err("响应超过 48MB，已放弃".into());
                }
                if !head_parsed {
                    if let Some(sep) = find(&raw, b"\r\n\r\n") {
                        head_parsed = true;
                        let head = String::from_utf8_lossy(&raw[..sep]).to_ascii_lowercase();
                        for l in head.split("\r\n").skip(1) {
                            if let Some((k, v)) = l.split_once(':') {
                                let k = k.trim();
                                let v = v.trim();
                                if k == "content-length" {
                                    content_len = v.parse::<usize>().ok();
                                } else if k == "transfer-encoding" && v.contains("chunked") {
                                    chunked_resp = true;
                                }
                            }
                        }
                    }
                }
                if head_parsed {
                    if let Some(sep) = find(&raw, b"\r\n\r\n") {
                        let body = &raw[sep + 4..];
                        if chunked_resp {
                            if chunked_complete(body) {
                                break;
                            }
                        } else if let Some(cl) = content_len {
                            if body.len() >= cl {
                                break;
                            }
                        }
                    }
                }
            }
            Err(e) => {
                if raw.is_empty() {
                    return Err(format!("读取响应失败: {e}"));
                }
                break;
            }
        }
    }

    if prof { eprintln!("[tls] {}: open {open_ms} ms / write(含握手) {write_ms} ms / total {:?}", url.host, t_open.elapsed()); }
    let sep = find(&raw, b"\r\n\r\n").ok_or_else(|| "响应头不完整".to_string())?;
    let head = String::from_utf8_lossy(&raw[..sep]).to_string();
    let mut body = raw[sep + 4..].to_vec();

    let mut lines = head.split("\r\n");
    let status_line = lines.next().unwrap_or("");
    let status = status_line
        .split_whitespace()
        .nth(1)
        .and_then(|s| s.parse::<u16>().ok())
        .ok_or_else(|| format!("无法解析状态行: {status_line}"))?;
    let mut headers = Vec::new();
    for l in lines {
        if let Some((k, v)) = l.split_once(':') {
            let k = k.trim().to_ascii_lowercase();
            let v = v.trim().to_string();
            if k == "set-cookie" {
                store_set_cookie(url, &v);
            }
            headers.push((k, v));
        }
    }
    let chunked = headers
        .iter()
        .any(|(k, v)| k == "transfer-encoding" && v.to_ascii_lowercase().contains("chunked"));
    if chunked {
        body = dechunk(&body);
    }
    let encoding = headers
        .iter()
        .find(|(k, _)| k == "content-encoding")
        .map(|(_, v)| v.to_ascii_lowercase())
        .unwrap_or_default();
    if encoding.contains("gzip") {
        if let Some(g) = gunzip(&body) {
            body = g;
        }
    } else if encoding.contains("deflate") {
        if let Ok(d) = crate::deflate::zlib_decompress(&body) {
            body = d;
        } else if let Ok(d) = inflate(&body) {
            body = d;
        }
    }

    Ok(Response { status, headers, body, url: url.clone() })
}

fn find(hay: &[u8], needle: &[u8]) -> Option<usize> {
    if needle.len() > hay.len() {
        return None;
    }
    hay.windows(needle.len()).position(|w| w == needle)
}

/// 判断 chunked 编码的正文是否已经收到终止块（0 长度块 + 可选 trailer + 空行）
fn chunked_complete(mut data: &[u8]) -> bool {
    loop {
        let Some(pos) = find(data, b"\r\n") else { return false };
        let line = String::from_utf8_lossy(&data[..pos]);
        let hex = line.split(';').next().unwrap_or("").trim();
        let Ok(size) = usize::from_str_radix(hex, 16) else { return false };
        let rest = &data[pos + 2..];
        if size == 0 {
            // 终止块后面可能跟 trailer，最后以空行结束；收到 "0\r\n\r\n" 即可判定完成
            return rest.starts_with(b"\r\n") || find(rest, b"\r\n\r\n").is_some();
        }
        if rest.len() < size + 2 {
            return false;
        }
        data = &rest[size + 2..];
    }
}

fn dechunk(mut data: &[u8]) -> Vec<u8> {
    let mut out = Vec::new();
    loop {
        let Some(pos) = find(data, b"\r\n") else { break };
        let size_line = String::from_utf8_lossy(&data[..pos]).to_string();
        let size_str = size_line.split(';').next().unwrap_or("").trim();
        let n = match usize::from_str_radix(size_str, 16) {
            Ok(n) => n,
            Err(_) => break,
        };
        data = &data[pos + 2..];
        if n == 0 {
            break;
        }
        if n > data.len() {
            out.extend_from_slice(data);
            break;
        }
        out.extend_from_slice(&data[..n]);
        data = &data[n..];
        if data.starts_with(b"\r\n") {
            data = &data[2..];
        }
    }
    out
}

/// gzip 外壳 + 自研 inflate。
pub fn gunzip(data: &[u8]) -> Option<Vec<u8>> {
    if data.len() < 18 || data[0] != 0x1f || data[1] != 0x8b {
        return None;
    }
    let flags = data[3];
    let mut p = 10usize;
    if flags & 0x04 != 0 {
        // FEXTRA
        let xlen = (data[p] as usize) | ((data[p + 1] as usize) << 8);
        p += 2 + xlen;
    }
    if flags & 0x08 != 0 {
        while p < data.len() && data[p] != 0 {
            p += 1;
        }
        p += 1;
    }
    if flags & 0x10 != 0 {
        while p < data.len() && data[p] != 0 {
            p += 1;
        }
        p += 1;
    }
    if flags & 0x02 != 0 {
        p += 2;
    }
    if p + 8 > data.len() {
        return None;
    }
    inflate(&data[p..data.len() - 8]).ok()
}
