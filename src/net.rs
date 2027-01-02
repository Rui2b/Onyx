//! 自研网络层：HTTP/1.1 客户端（自写报文解析）+ TLS（rustls）+ gzip 解压（复用自研 inflate）。

use std::io::{Read, Write};
use std::net::{TcpStream, ToSocketAddrs};
use std::time::Duration;
use std::sync::mpsc::{self, Sender};
use std::sync::{Arc, Mutex};
use std::sync::atomic::{AtomicBool, Ordering};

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

impl Stream {
    /// ALPN 协商结果是否为 h2（只有 TLS 连接才可能为真）。
    fn is_h2(&self) -> bool {
        match self {
            #[cfg(feature = "tls")]
            Stream::Tls(s) => s.conn.alpn_protocol() == Some(b"h2".as_slice()),
            _ => false,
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
        let mut cfg = rustls::ClientConfig::builder()
            .with_root_certificates(roots)
            .with_no_client_auth();
        // P6：ALPN 协商 HTTP/2（PRISM_HTTP2=0 可强制回退 HTTP/1.1 做对照）
        if std::env::var("PRISM_HTTP2").map(|v| v != "0").unwrap_or(true) {
            cfg.alpn_protocols = vec![b"h2".to_vec(), b"http/1.1".to_vec()];
        } else {
            cfg.alpn_protocols = vec![b"http/1.1".to_vec()];
        }
        std::sync::Arc::new(cfg)
    })
    .clone()
}

#[cfg(feature = "tls")]
fn tls_connect(host: &str, port: u16) -> Result<Stream, String> {
    let prof = std::env::var("PRISM_TLS_DEBUG").is_ok();
    let t0 = std::time::Instant::now();
    let config = tls_config();
    if std::env::var("PRISM_H2_DEBUG").is_ok() {
        eprintln!("[tls] {host} cfg alpn={:?}", config.alpn_protocols);
    }
    let name = rustls::pki_types::ServerName::try_from(host.to_owned())
        .map_err(|e| format!("SNI 名称非法 {host}: {e}"))?;
    let conn = rustls::ClientConnection::new(config, name)
        .map_err(|e| format!("TLS 初始化失败: {e}"))?;
    let sock = connect_tcp(host, port)?;
    if prof { eprintln!("[tls] {host}: tcp+cfg {:?}", t0.elapsed()); }
    let mut st = Stream::Tls(Box::new(rustls::StreamOwned::new(conn, sock)));
    // P6：先完成 TLS 握手，才能读到 ALPN 协商结果（决定走 h2 还是 HTTP/1.1）
    if let Stream::Tls(t) = &mut st {
        while t.conn.is_handshaking() {
            t.conn.complete_io(&mut t.sock).map_err(|e| format!("TLS 握手失败: {e}"))?;
        }
    }
    if std::env::var("PRISM_H2_DEBUG").is_ok() {
        if let Stream::Tls(t) = &st {
            eprintln!("[tls] {host} alpn={:?} handshaking={} proto={:?}", t.conn.alpn_protocol(), t.conn.is_handshaking(), t.conn.protocol_version());
        }
    }
    Ok(st)
}

/// 读取系统 CA 包（PEM），这样企业代理/自签根也能被浏览器信任。
/// 解析 PEM 里的全部证书（供系统根证书与 PRISM_CA_FILE 使用）。
#[cfg(feature = "tls")]
pub(crate) fn parse_pem_certs(pem: &str) -> Vec<rustls::pki_types::CertificateDer<'static>> {
    let mut ders = Vec::new();
    for block in pem.split("-----BEGIN CERTIFICATE-----").skip(1) {
        let body: String = block.chars().take_while(|c| *c != '-').collect();
        let clean: String = body.chars().filter(|c| !c.is_whitespace()).collect();
        if let Some(der) = base64_decode(&clean) {
            ders.push(rustls::pki_types::CertificateDer::from(der));
        }
    }
    ders
}

#[cfg(feature = "tls")]
pub(crate) fn load_system_roots(store: &mut rustls::RootCertStore) -> usize {
    let paths = [
        "/etc/ssl/certs/ca-certificates.crt",
        "/etc/pki/tls/certs/ca-bundle.crt",
        "/etc/ssl/cert.pem",
        "/usr/local/share/ca-certificates/ca-certificates.crt",
    ];
    let mut n = 0;
    for p in paths {
        if let Ok(pem) = std::fs::read_to_string(p) {
            let ders = parse_pem_certs(&pem);
            if !ders.is_empty() {
                n += store.add_parsable_certificates(ders).0;
                break;
            }
        }
    }
    // 额外根证书（企业代理 / 本地测试）：PRISM_CA_FILE=/path/to/ca.pem
    if let Ok(path) = std::env::var("PRISM_CA_FILE") {
        if let Ok(pem) = std::fs::read_to_string(&path) {
            let ders = parse_pem_certs(&pem);
            let mut added = 0;
            for d in ders {
                if store.add(d).is_ok() {
                    added += 1;
                }
            }
            n += added;
        }
    }
    n
}

/// 标准 base64 编码（自研，无依赖）。
pub fn base64_encode(data: &[u8]) -> String {
    const T: &[u8; 64] = b"ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789+/";
    let mut out = String::with_capacity((data.len() + 2) / 3 * 4);
    for chunk in data.chunks(3) {
        let b0 = chunk[0] as u32;
        let b1 = *chunk.get(1).unwrap_or(&0) as u32;
        let b2 = *chunk.get(2).unwrap_or(&0) as u32;
        let n = (b0 << 16) | (b1 << 8) | b2;
        out.push(T[((n >> 18) & 63) as usize] as char);
        out.push(T[((n >> 12) & 63) as usize] as char);
        out.push(if chunk.len() > 1 { T[((n >> 6) & 63) as usize] as char } else { '=' });
        out.push(if chunk.len() > 2 { T[(n & 63) as usize] as char } else { '=' });
    }
    out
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



// ---------------------------------------------------------------- WebSocket（P3）
// 自研 RFC 6455 客户端：HTTP Upgrade 握手、客户端掩码帧、文本/二进制/关闭/心跳。
// 便于 JS 层直接使用；网络读超时轮询，避免阻塞页面主线程。

#[derive(Clone, Debug)]
pub enum WsEvent {
    Open,
    Text(String),
    Binary(Vec<u8>),
    Closed { code: u16, clean: bool },
    Error(String),
}

enum WsOut {
    Text(String),
    Binary(Vec<u8>),
    Close,
}

/// 线程安全 WebSocket 句柄：写消息经通道交给读线程统一发送。
#[derive(Clone)]
pub struct WsHandle {
    tx: Sender<WsOut>,
    events: Arc<Mutex<Vec<WsEvent>>>,
}

impl WsHandle {
    pub fn poll(&self) -> Vec<WsEvent> {
        let mut guard = self.events.lock().unwrap_or_else(|e| e.into_inner());
        std::mem::take(&mut *guard)
    }
    pub fn send_text(&self, text: String) {
        let _ = self.tx.send(WsOut::Text(text));
    }
    pub fn send_binary(&self, data: Vec<u8>) {
        let _ = self.tx.send(WsOut::Binary(data));
    }
    pub fn close(&self) {
        let _ = self.tx.send(WsOut::Close);
    }
}

fn random_bytes(n: usize) -> Vec<u8> {
    let rng = ring::rand::SystemRandom::new();
    use ring::rand::SecureRandom;
    let mut out = vec![0u8; n];
    let _ = rng.fill(&mut out);
    out
}

fn encode_client_frame(opcode: u8, payload: &[u8]) -> Vec<u8> {
    let mut out = Vec::with_capacity(payload.len() + 14);
    out.push(0x80 | (opcode & 0x0f));
    let len = payload.len();
    if len < 126 {
        out.push(0x80 | len as u8);
    } else if len <= 0xffff {
        out.push(0x80 | 126);
        out.extend_from_slice(&(len as u16).to_be_bytes());
    } else {
        out.push(0x80 | 127);
        out.extend_from_slice(&(len as u64).to_be_bytes());
    }
    let mask = random_bytes(4);
    out.extend_from_slice(&mask);
    for (i, b) in payload.iter().enumerate() {
        out.push(b ^ mask[i % 4]);
    }
    out
}

fn set_stream_timeout(stream: &Stream, d: Option<Duration>) {
    match stream {
        Stream::Plain(s) => { let _ = s.set_read_timeout(d); }
        #[cfg(feature = "tls")]
        Stream::Tls(t) => { let _ = t.sock.set_read_timeout(d); }
    }
}

struct WsParser {
    buf: Vec<u8>,
    frag_opcode: Option<u8>,
    frag_data: Vec<u8>,
}

impl WsParser {
    fn new(initial: Vec<u8>) -> Self {
        Self { buf: initial, frag_opcode: None, frag_data: Vec::new() }
    }
    /// 尝试从缓冲区解析一帧；返回 (opcode, payload) 或 None（数据不够）。
    fn next_frame(&mut self) -> Option<(u8, Vec<u8>)> {
        if self.buf.len() < 2 { return None; }
        let b0 = self.buf[0];
        let b1 = self.buf[1];
        let fin = b0 & 0x80 != 0;
        let opcode = b0 & 0x0f;
        let masked = b1 & 0x80 != 0;
        let mut len = (b1 & 0x7f) as usize;
        let mut pos = 2usize;
        if len == 126 {
            if self.buf.len() < 4 { return None; }
            len = u16::from_be_bytes([self.buf[2], self.buf[3]]) as usize;
            pos = 4;
        } else if len == 127 {
            if self.buf.len() < 10 { return None; }
            let mut arr = [0u8; 8];
            arr.copy_from_slice(&self.buf[2..10]);
            len = u64::from_be_bytes(arr) as usize;
            pos = 10;
        }
        let mask = if masked {
            if self.buf.len() < pos + 4 { return None; }
            let m = [self.buf[pos], self.buf[pos + 1], self.buf[pos + 2], self.buf[pos + 3]];
            pos += 4;
            Some(m)
        } else { None };
        if self.buf.len() < pos + len { return None; }
        let mut payload = self.buf[pos..pos + len].to_vec();
        if let Some(m) = mask {
            for (i, b) in payload.iter_mut().enumerate() { *b ^= m[i % 4]; }
        }
        self.buf.drain(..pos + len);
        // 处理分片
        if opcode == 0 {
            if self.frag_opcode.is_some() {
                self.frag_data.extend_from_slice(&payload);
                if fin {
                    let op = self.frag_opcode.take().unwrap_or(1);
                    let data = std::mem::take(&mut self.frag_data);
                    return Some((op, data));
                }
            }
            return None;
        }
        if !fin && (opcode == 1 || opcode == 2) {
            self.frag_opcode = Some(opcode);
            self.frag_data = payload;
            return None;
        }
        Some((opcode, payload))
    }
}

fn ws_write_all(stream: &mut Stream, data: &[u8]) -> std::io::Result<()> {
    stream.write_all(data)?;
    stream.flush()
}

/// 建立 WebSocket 连接（`ws://` 或 `wss://`），握手完成后后台线程负责收发。
pub fn ws_connect(raw_url: &str) -> Result<WsHandle, String> {
    let trimmed = raw_url.trim();
    let mapped = if let Some(rest) = trimmed.strip_prefix("wss://") {
        format!("https://{rest}")
    } else if let Some(rest) = trimmed.strip_prefix("ws://") {
        format!("http://{rest}")
    } else {
        return Err(format!("WebSocket 地址必须以 ws:// 或 wss:// 开头：{raw_url}"));
    };
    let url = Url::parse(&mapped)?;
    let mut stream = open_stream(&url)?;
    let key = base64_encode(&random_bytes(16));
    let host_header = url.host_header();
    let target = url.request_target();
    let req = format!(
        "GET {target} HTTP/1.1\r\nHost: {host_header}\r\nUpgrade: websocket\r\nConnection: Upgrade\r\nSec-WebSocket-Key: {key}\r\nSec-WebSocket-Version: 13\r\nUser-Agent: Prism-1.0\r\n\r\n"
    );
    ws_write_all(&mut stream, req.as_bytes()).map_err(|e| format!("WebSocket 发送握手失败: {e}"))?;
    // 读响应头，允许逐字节读取以保留超出的帧数据
    let mut raw = Vec::new();
    let mut tmp = [0u8; 1];
    loop {
        match stream.read(&mut tmp) {
            Ok(0) => return Err("WebSocket 握手时连接被关闭".into()),
            Ok(_) => {
                raw.push(tmp[0]);
                if raw.len() > 65536 { return Err("WebSocket 握手响应头过大".into()); }
                if raw.ends_with(b"\r\n\r\n") { break; }
            }
            Err(e) => return Err(format!("WebSocket 读握手响应失败: {e}")),
        }
    }
    let head = String::from_utf8_lossy(&raw);
    let status_line = head.lines().next().unwrap_or("");
    if !status_line.contains(" 101 ") {
        return Err(format!("WebSocket 握手被拒绝：{status_line}"));
    }
    let expected = base64_encode(&crate::pkg::sha1(format!("{key}258EAFA5-E914-47DA-95CA-C5AB0DC85B11").as_bytes()));
    let mut accept = String::new();
    for line in head.lines() {
        if let Some((k, v)) = line.split_once(':') {
            if k.trim().eq_ignore_ascii_case("sec-websocket-accept") {
                accept = v.trim().to_string();
            }
        }
    }
    if !accept.is_empty() && accept != expected {
        return Err("WebSocket 握手校验失败：Sec-WebSocket-Accept 不匹配".into());
    }
    set_stream_timeout(&stream, Some(Duration::from_millis(150)));
    let (tx, rx) = mpsc::channel::<WsOut>();
    let events: Arc<Mutex<Vec<WsEvent>>> = Arc::new(Mutex::new(vec![WsEvent::Open]));
    let events_bg = events.clone();
    std::thread::spawn(move || {
        let mut parser = WsParser::new(Vec::new());
        let mut closed_sent = false;
        let mut read_buf = [0u8; 4096];
        loop {
            // 发送队列里的消息
            while let Ok(msg) = rx.try_recv() {
                let is_close = matches!(msg, WsOut::Close);
                let frame = match msg {
                    WsOut::Text(s) => encode_client_frame(1, s.as_bytes()),
                    WsOut::Binary(v) => encode_client_frame(2, &v),
                    WsOut::Close => encode_client_frame(8, &1000u16.to_be_bytes()),
                };
                if let Err(e) = ws_write_all(&mut stream, &frame) {
                    if is_close { return; }
                    events_bg.lock().unwrap_or_else(|e| e.into_inner()).push(WsEvent::Error(e.to_string()));
                    break;
                }
                if is_close {
                    events_bg.lock().unwrap_or_else(|e| e.into_inner()).push(WsEvent::Closed { code: 1000, clean: true });
                    return;
                }
            }
            // 尝试解析已有缓冲
            while let Some((op, payload)) = parser.next_frame() {
                match op {
                    1 => events_bg.lock().unwrap_or_else(|e| e.into_inner()).push(WsEvent::Text(String::from_utf8_lossy(&payload).to_string())),
                    2 => events_bg.lock().unwrap_or_else(|e| e.into_inner()).push(WsEvent::Binary(payload)),
                    8 => {
                        let code = if payload.len() >= 2 { u16::from_be_bytes([payload[0], payload[1]]) } else { 1000 };
                        let _ = ws_write_all(&mut stream, &encode_client_frame(8, &code.to_be_bytes()));
                        events_bg.lock().unwrap_or_else(|e| e.into_inner()).push(WsEvent::Closed { code, clean: true });
                        return;
                    }
                    9 => { let _ = ws_write_all(&mut stream, &encode_client_frame(10, &payload)); }
                    10 => {}
                    _ => {}
                }
            }
            match stream.read(&mut read_buf) {
                Ok(0) => {
                    if !closed_sent {
                        events_bg.lock().unwrap_or_else(|e| e.into_inner()).push(WsEvent::Closed { code: 1006, clean: false });
                        closed_sent = true;
                    }
                    return;
                }
                Ok(n) => parser.buf.extend_from_slice(&read_buf[..n]),
                Err(e) if e.kind() == std::io::ErrorKind::WouldBlock || e.kind() == std::io::ErrorKind::TimedOut => {}
                Err(e) => {
                    if !closed_sent {
                        events_bg.lock().unwrap_or_else(|e| e.into_inner()).push(WsEvent::Error(e.to_string()));
                        events_bg.lock().unwrap_or_else(|e| e.into_inner()).push(WsEvent::Closed { code: 1006, clean: false });
                        closed_sent = true;
                    }
                    return;
                }
            }
        }
    });
    Ok(WsHandle { tx, events })
}


// ---------------------------------------------------------------- EventSource / SSE（P4）
// 自研流式 HTTP 读取：解析 text/event-stream 的 event/data/id 行，后台线程持续读取。

#[derive(Clone, Debug)]
pub enum SseEvent {
    Open,
    Message { data: String, event: String, last_id: String },
    Error(String),
}

#[derive(Clone)]
pub struct SseHandle {
    stop: Arc<AtomicBool>,
    events: Arc<Mutex<Vec<SseEvent>>>,
}

impl SseHandle {
    pub fn poll(&self) -> Vec<SseEvent> {
        let mut g = self.events.lock().unwrap_or_else(|e| e.into_inner());
        std::mem::take(&mut *g)
    }
    pub fn close(&self) {
        self.stop.store(true, Ordering::SeqCst);
    }
}

pub fn sse_connect(raw_url: &str) -> Result<SseHandle, String> {
    let trimmed = raw_url.trim();
    if !(trimmed.starts_with("http://") || trimmed.starts_with("https://")) {
        return Err(format!("EventSource 地址必须是 http:// 或 https://：{raw_url}"));
    }
    let url = Url::parse(trimmed)?;
    let stream = open_stream(&url)?;
    let req = format!(
        "GET {} HTTP/1.1\r\nHost: {}\r\nAccept: text/event-stream\r\nCache-Control: no-cache\r\nConnection: keep-alive\r\nUser-Agent: Prism-1.0\r\n\r\n",
        url.request_target(), url.host_header()
    );
    // 写请求
    let mut stream = stream;
    stream.write_all(req.as_bytes()).map_err(|e| format!("EventSource 发送请求失败: {e}"))?;
    let _ = stream.flush();
    // 读响应头
    let mut raw = Vec::new();
    let mut b = [0u8; 1];
    loop {
        match stream.read(&mut b) {
            Ok(0) => return Err("EventSource 连接在响应头前关闭".into()),
            Ok(_) => {
                raw.push(b[0]);
                if raw.len() > 65536 { return Err("EventSource 响应头过大".into()); }
                if raw.ends_with(b"\r\n\r\n") { break; }
            }
            Err(e) => return Err(format!("EventSource 读响应头失败: {e}")),
        }
    }
    let head = String::from_utf8_lossy(&raw);
    let status = head.lines().next().unwrap_or("");
    if !status.contains(" 200 ") {
        return Err(format!("EventSource 请求失败：{status}"));
    }
    set_stream_timeout(&stream, Some(Duration::from_millis(150)));
    let stop = Arc::new(AtomicBool::new(false));
    let stop_bg = stop.clone();
    let events: Arc<Mutex<Vec<SseEvent>>> = Arc::new(Mutex::new(vec![SseEvent::Open]));
    let events_bg = events.clone();
    std::thread::spawn(move || {
        let mut buf: Vec<u8> = Vec::new();
        let mut data_lines: Vec<String> = Vec::new();
        let mut event_type = String::new();
        let mut last_id = String::new();
        let mut chunk = [0u8; 2048];
        loop {
            if stop_bg.load(Ordering::SeqCst) { return; }
            // 解析完整行
            loop {
                let Some(nl) = buf.iter().position(|&c| c == b'\n') else { break };
                let mut line_bytes: Vec<u8> = buf.drain(..=nl).collect();
                line_bytes.pop(); // \n
                if line_bytes.last() == Some(&b'\r') { line_bytes.pop(); }
                let line = String::from_utf8_lossy(&line_bytes).to_string();
                if line.is_empty() {
                    if !data_lines.is_empty() {
                        let data = data_lines.join("\n");
                        data_lines.clear();
                        let ev = if event_type.is_empty() { "message".to_string() } else { event_type.clone() };
                        event_type.clear();
                        events_bg.lock().unwrap_or_else(|e| e.into_inner()).push(SseEvent::Message {
                            data, event: ev, last_id: last_id.clone(),
                        });
                    } else {
                        event_type.clear();
                    }
                    continue;
                }
                if line.starts_with(':') { continue; }
                let (field, value) = match line.split_once(':') {
                    Some((f, v)) => (f, v.strip_prefix(' ').unwrap_or(v)),
                    None => (line.as_str(), ""),
                };
                match field {
                    "data" => data_lines.push(value.to_string()),
                    "event" => event_type = value.to_string(),
                    "id" => last_id = value.to_string(),
                    "retry" => {}
                    _ => {}
                }
            }
            match stream.read(&mut chunk) {
                Ok(0) => {
                    events_bg.lock().unwrap_or_else(|e| e.into_inner()).push(SseEvent::Error("EventSource 连接已关闭".into()));
                    return;
                }
                Ok(n) => buf.extend_from_slice(&chunk[..n]),
                Err(e) if e.kind() == std::io::ErrorKind::WouldBlock || e.kind() == std::io::ErrorKind::TimedOut => {}
                Err(e) => {
                    events_bg.lock().unwrap_or_else(|e| e.into_inner()).push(SseEvent::Error(e.to_string()));
                    return;
                }
            }
        }
    });
    Ok(SseHandle { stop, events })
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

/// P3：带 JSON Accept 头/可选 Bearer token 的 GET（用于更新检查 API）。
pub fn fetch_github_json(url: &str, token: Option<&str>) -> Result<Response, String> {
    let u = Url::parse(url)?;
    let mut headers = vec![
        ("Accept".to_string(), "application/vnd.github+json".to_string()),
        ("User-Agent".to_string(), "Prism-1.0".to_string()),
        ("X-GitHub-Api-Version".to_string(), "2022-11-28".to_string()),
    ];
    if let Some(t) = token.filter(|t| !t.trim().is_empty()) {
        headers.push(("Authorization".to_string(), format!("Bearer {}", t.trim())));
    }
    fetch_request(&u, "GET", None, None, &headers, None, false, 5)
}

/// P6：下载 Release 资产（可带 token；跨主机重定向时自动去掉 Authorization）。
pub fn fetch_asset(url: &str, token: Option<&str>) -> Result<Response, String> {
    let mut cur = Url::parse(url)?;
    let mut auth = token.filter(|t| !t.trim().is_empty()).map(|t| format!("Bearer {}", t.trim()));
    for _hop in 0..8 {
        let mut headers = vec![
            ("Accept".to_string(), "application/octet-stream".to_string()),
            ("User-Agent".to_string(), "Prism-1.0".to_string()),
            ("X-GitHub-Api-Version".to_string(), "2022-11-28".to_string()),
        ];
        if let Some(a) = &auth {
            headers.push(("Authorization".to_string(), a.clone()));
        }
        let resp = fetch_once(&cur, None, "GET", None, &headers, false)?;
        if matches!(resp.status, 301 | 302 | 303 | 307 | 308) {
            if let Some(loc) = resp.header("location").map(|s| s.to_string()) {
                let next = cur.resolve(&loc).ok_or_else(|| "更新包重定向地址无效".to_string())?;
                if next.host != cur.host {
                    auth = None;
                }
                cur = next;
                continue;
            }
        }
        return Ok(resp);
    }
    Err("更新包重定向次数过多".into())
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
        // P10：记录服务器通告的 alt-svc（h3=...），下次同主机请求优先走 HTTP/3
        note_alt_svc(&current, &resp.headers);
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

// ---------------------------------------------------------------- P10：alt-svc / HTTP/3 选择

struct AltSvcEntry {
    port: u16,
    host_override: Option<String>,
    expires: std::time::Instant,
}

fn alt_svc_cache() -> &'static std::sync::Mutex<std::collections::HashMap<String, AltSvcEntry>> {
    static C: std::sync::OnceLock<std::sync::Mutex<std::collections::HashMap<String, AltSvcEntry>>> =
        std::sync::OnceLock::new();
    C.get_or_init(|| std::sync::Mutex::new(std::collections::HashMap::new()))
}

fn h3_fail_cache() -> &'static std::sync::Mutex<std::collections::HashMap<String, std::time::Instant>> {
    static C: std::sync::OnceLock<std::sync::Mutex<std::collections::HashMap<String, std::time::Instant>>> =
        std::sync::OnceLock::new();
    C.get_or_init(|| std::sync::Mutex::new(std::collections::HashMap::new()))
}

/// 解析响应的 `alt-svc` 头。只认 h3 / h3-29 这类 HTTP/3 协议标识，且不跨主机。
fn note_alt_svc(url: &Url, headers: &[(String, String)]) {
    for (k, v) in headers {
        if !k.eq_ignore_ascii_case("alt-svc") {
            continue;
        }
        let key = format!("{}:{}", url.host, url.port);
        for item in v.split(',') {
            let item = item.trim();
            let Some((proto, rest)) = item.split_once('=') else { continue };
            let proto = proto.trim();
            if proto != "h3" && !proto.starts_with("h3-") {
                continue;
            }
            let val = rest.split(';').next().unwrap_or("").trim().trim_matches('"');
            if val.is_empty() || val.eq_ignore_ascii_case("clear") {
                continue;
            }
            // val 形如 ":443" 或 "host:443"（IPv6 可能是 "[::1]:443"）
            let (host_override, port) = match val.rsplit_once(':') {
                Some((h, p)) => {
                    let Ok(port) = p.parse::<u16>() else { continue };
                    let h = h.trim().trim_start_matches('[').trim_end_matches(']');
                    (if h.is_empty() || h.eq_ignore_ascii_case(&url.host) { None } else { Some(h.to_string()) }, port)
                }
                None => (None, 443),
            };
            let mut ma = 86400u64;
            for part in item.split(';').skip(1) {
                let part = part.trim();
                if let Some(rest) = part.strip_prefix("ma=") {
                    if let Ok(n) = rest.trim().parse::<u64>() {
                        ma = n.clamp(1, 7 * 86400);
                    }
                }
            }
            if let Ok(mut c) = alt_svc_cache().lock() {
                c.insert(
                    key.clone(),
                    AltSvcEntry { port, host_override, expires: std::time::Instant::now() + std::time::Duration::from_secs(ma) },
                );
            }
            return;
        }
    }
}

/// 判断本次请求要不要尝试 HTTP/3；返回 (连接主机, 端口)。
fn h3_candidate(url: &Url) -> Option<(String, u16)> {
    if let Ok(v) = std::env::var("PRISM_HTTP3") {
        if v == "0" || v.eq_ignore_ascii_case("off") {
            return None;
        }
    }
    let host = url.host.clone();
    // 显式主机列表：PRISM_HTTP3_HOSTS=example.com,foo.bar:8443
    if let Ok(list) = std::env::var("PRISM_HTTP3_HOSTS") {
        for ent in list.split(',').map(|x| x.trim()).filter(|x| !x.is_empty()) {
            let (h, p) = match ent.rsplit_once(':') {
                Some((h, p)) => (h.trim(), p.trim().parse::<u16>().unwrap_or(443)),
                None => (ent, 443),
            };
            if h.eq_ignore_ascii_case(&host) {
                return Some((host, p));
            }
        }
    }
    let key = format!("{}:{}", url.host, url.port);
    let forced = std::env::var("PRISM_HTTP3").map(|v| v == "1" || v.eq_ignore_ascii_case("on")).unwrap_or(false);
    // 最近 60 秒内失败过的主机不反复重试
    if let Ok(fc) = h3_fail_cache().lock() {
        if let Some(t) = fc.get(&key) {
            if t.elapsed() < std::time::Duration::from_secs(60) {
                return None;
            }
        }
    }
    if forced {
        return Some((host, url.port));
    }
    if let Ok(cache) = alt_svc_cache().lock() {
        if let Some(e) = cache.get(&key) {
            if e.expires > std::time::Instant::now() {
                let h = e.host_override.clone().unwrap_or_else(|| host.clone());
                return Some((h, e.port));
            }
        }
    }
    None
}

fn note_h3_failure(key: &str) {
    if let Ok(mut c) = h3_fail_cache().lock() {
        c.insert(key.to_string(), std::time::Instant::now());
    }
}

fn fetch_once_h3(
    url: &Url,
    want: Option<&str>,
    method: &str,
    body: Option<&[u8]>,
    headers: &[(String, String)],
    send_cookies: bool,
    h3_host: &str,
    h3_port: u16,
) -> Result<Response, String> {
    let mut hdrs: Vec<(String, String)> = headers.to_vec();
    fn has(h: &[(String, String)], n: &str) -> bool {
        h.iter().any(|(k, _)| k.eq_ignore_ascii_case(n))
    }
    if !has(&hdrs, "accept") {
        hdrs.push((
            "accept".into(),
            want.unwrap_or("text/html,application/xhtml+xml,text/plain;q=0.9,*/*;q=0.8").to_string(),
        ));
    }
    if !has(&hdrs, "accept-encoding") {
        hdrs.push(("accept-encoding".into(), "gzip".into()));
    }
    if send_cookies {
        let ck = cookie_header_for_url(url);
        if !ck.is_empty() && !has(&hdrs, "cookie") {
            hdrs.push(("cookie".into(), ck));
        }
    }
    let t_h3 = std::time::Instant::now();
    let r = crate::http3::request(
        h3_host,
        h3_port,
        method,
        &url.scheme,
        &url.host_header(),
        &url.request_target(),
        &hdrs,
        body,
        std::time::Duration::from_secs(20),
    )?;
    if std::env::var("PRISM_H3_DEBUG").is_ok() {
        eprintln!("[h3] {} {} → {} ({} B, {:?})", method, url.display(), r.status, r.body.len(), t_h3.elapsed());
    }
    let mut out_headers: Vec<(String, String)> = Vec::new();
    for (k, v) in r.headers {
        let low = k.to_ascii_lowercase();
        if low == "set-cookie" {
            store_set_cookie(url, &v);
        }
        out_headers.push((low, v));
    }
    let mut resp_body = r.body;
    let encoding = out_headers
        .iter()
        .find(|(k, _)| k == "content-encoding")
        .map(|(_, v)| v.to_ascii_lowercase())
        .unwrap_or_default();
    if encoding.contains("gzip") {
        if let Some(g) = gunzip(&resp_body) {
            resp_body = g;
        }
    } else if encoding.contains("deflate") {
        if let Ok(d) = crate::deflate::zlib_decompress(&resp_body) {
            resp_body = d;
        } else if let Ok(d) = inflate(&resp_body) {
            resp_body = d;
        }
    }
    Ok(Response { status: r.status, headers: out_headers, body: resp_body, url: url.clone() })
}

#[cfg(test)]
pub(crate) fn note_alt_svc_for_test(url: &Url, headers: &[(String, String)]) {
    note_alt_svc(url, headers);
}

#[cfg(test)]
pub(crate) fn h3_candidate_for_test(url: &Url) -> Option<(String, u16)> {
    h3_candidate(url)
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
    // P10：HTTP/3（QUIC）。PRISM_HTTP3=0 关闭；=1 对所有 https 强制优先尝试；
    // 未设置时仅在缓存了服务器的 alt-svc: h3 通告（或 PRISM_HTTP3_HOSTS 指定）时尝试；
    // 任何失败都自动回退到 TCP 的 HTTP/2 / HTTP/1.1。
    if url.scheme == "https" {
        if let Some((h3_host, h3_port)) = h3_candidate(url) {
            match fetch_once_h3(url, want, method, body, headers, send_cookies, &h3_host, h3_port) {
                Ok(r) => {
                    note_alt_svc(url, &r.headers);
                    return Ok(r);
                }
                Err(e) => {
                    note_h3_failure(&format!("{}:{}", url.host, url.port));
                    if std::env::var("PRISM_H3_DEBUG").is_ok() {
                        eprintln!("[h3] {} {} 失败，回退 TCP: {e}", method, url.display());
                    }
                }
            }
        }
    }
    let mut stream = open_stream(url)?;
    let open_ms = t_open.elapsed().as_millis();
    // P6：服务器通过 ALPN 选中 h2 → 走自研 HTTP/2 客户端（否则继续 HTTP/1.1）
    if stream.is_h2() {
        return fetch_once_h2(url, want, method, body, headers, send_cookies, &mut stream);
    }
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

/// P6：在已经协商为 h2 的 TLS 连接上完成一次请求（含 Cookie、gzip/deflate 解压）。
fn fetch_once_h2(
    url: &Url,
    want: Option<&str>,
    method: &str,
    body: Option<&[u8]>,
    headers: &[(String, String)],
    send_cookies: bool,
    stream: &mut Stream,
) -> Result<Response, String> {
    let mut hdrs: Vec<(String, String)> = Vec::new();
    let mut has_ct = false;
    let mut has_cl = false;
    for (k, v) in headers {
        if k.eq_ignore_ascii_case("content-type") { has_ct = true; }
        if k.eq_ignore_ascii_case("content-length") { has_cl = true; }
        hdrs.push((k.clone(), v.clone()));
    }
    if let Some(b) = body {
        if !has_ct {
            hdrs.push(("content-type".into(), "application/x-www-form-urlencoded".into()));
        }
        if !has_cl {
            hdrs.push(("content-length".into(), b.len().to_string()));
        }
    }
    hdrs.push(("user-agent".into(), "Prism/1.0 (+Onyx; pure-rust engine)".into()));
    hdrs.push((
        "accept".into(),
        want.unwrap_or("text/html,application/xhtml+xml,text/plain;q=0.9,*/*;q=0.8").to_string(),
    ));
    hdrs.push(("accept-encoding".into(), "gzip".into()));
    if send_cookies {
        let ck = cookie_header_for_url(url);
        if !ck.is_empty() {
            hdrs.push(("cookie".into(), ck));
        }
    }
    let t_h2 = std::time::Instant::now();
    let r = crate::http2::request(
        stream,
        method,
        &url.scheme,
        &url.host_header(),
        &url.request_target(),
        &hdrs,
        body,
    )?;
    if std::env::var("PRISM_H2_DEBUG").is_ok() {
        eprintln!("[h2] {} {} → {} ({} B, {:?})", method, url.display(), r.status, r.body.len(), t_h2.elapsed());
    }
    let mut out_headers: Vec<(String, String)> = Vec::new();
    for (k, v) in r.headers {
        let low = k.to_ascii_lowercase();
        if low == "set-cookie" {
            store_set_cookie(url, &v);
        }
        out_headers.push((low, v));
    }
    let mut resp_body = r.body;
    let encoding = out_headers
        .iter()
        .find(|(k, _)| k == "content-encoding")
        .map(|(_, v)| v.to_ascii_lowercase())
        .unwrap_or_default();
    if encoding.contains("gzip") {
        if let Some(g) = gunzip(&resp_body) {
            resp_body = g;
        }
    } else if encoding.contains("deflate") {
        if let Ok(d) = crate::deflate::zlib_decompress(&resp_body) {
            resp_body = d;
        } else if let Ok(d) = inflate(&resp_body) {
            resp_body = d;
        }
    }
    Ok(Response { status: r.status, headers: out_headers, body: resp_body, url: url.clone() })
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
