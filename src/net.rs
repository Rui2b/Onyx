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

pub fn fetch(url: &Url) -> Result<Response, String> {
    fetch_with(url, 5, None)
}

/// 以 application/x-www-form-urlencoded 提交一个表单（POST）
pub fn post_form(url: &Url, body: &[u8]) -> Result<Response, String> {
    let mut current = url.clone();
    let mut hops = 0;
    loop {
        let resp = fetch_once(&current, None, "POST", Some(body))?;
        let status = resp.status;
        if matches!(status, 301 | 302 | 303 | 307 | 308) {
            if let Some(loc) = resp.header("location").map(|s| s.to_string()) {
                if hops < 5 {
                    if let Some(next) = current.resolve(&loc) {
                        current = next;
                        hops += 1;
                        continue;
                    }
                }
            }
        }
        return Ok(resp);
    }
}

/// 抓取资源；`want` 用于给 Accept 头（css/image 等）。
pub fn fetch_with(url: &Url, max_redirects: usize, want: Option<&str>) -> Result<Response, String> {
    let mut current = url.clone();
    let mut hops = 0;
    loop {
        let resp = fetch_once(&current, want, "GET", None)?;
        let status = resp.status;
        if matches!(status, 301 | 302 | 303 | 307 | 308) {
            if let Some(loc) = resp.header("location").map(|s| s.to_string()) {
                if hops < max_redirects {
                    if let Some(next) = current.resolve(&loc) {
                        current = next;
                        hops += 1;
                        continue;
                    }
                }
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
) -> Result<Response, String> {
    let prof = std::env::var("PRISM_TLS_DEBUG").is_ok();
    let t_open = std::time::Instant::now();
    let mut stream = open_stream(url)?;
    let open_ms = t_open.elapsed().as_millis();
    let extra = match body {
        Some(b) => format!(
            "Content-Type: application/x-www-form-urlencoded\r\nContent-Length: {}\r\n",
            b.len()
        ),
        None => String::new(),
    };
    let mut req = format!(
        "{} {} HTTP/1.1\r\nHost: {}\r\nUser-Agent: Prism/0.2 (+Onyx; pure-rust engine)\r\nAccept: {}\r\nAccept-Encoding: gzip\r\n{}\r\nConnection: close\r\n\r\n",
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
    // 有些 CDN 即使收到 Connection: close 也要等 keep-alive 超时（约 1 秒）才断开。
    // 之前死等 EOF，导致每个请求白白多 ~1.1 秒；这里按 Content-Length / chunked 终止块提前收工。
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
    // 拆分头部与正文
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
            headers.push((k.trim().to_ascii_lowercase(), v.trim().to_string()));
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
