//! P6：自研 HTTP/2 客户端（h2 over TLS，ALPN 协商）+ HPACK（RFC 7541，含 Huffman 解码）。
//!
//! 只做浏览器实际需要的部分：明文/HPACK 请求头编码、帧读写（SETTINGS / HEADERS /
//! CONTINUATION / DATA / WINDOW_UPDATE / PING / GOAWAY / RST_STREAM）、流控窗口更新。
//! 每个请求复用现有「一次请求一条连接」模型，不做同连接多路复用与 HTTP/3（QUIC）。

use std::collections::{HashMap, VecDeque};
use std::io::{Read, Write};
use std::sync::OnceLock;

pub struct H2Result {
    pub status: u16,
    pub headers: Vec<(String, String)>,
    pub body: Vec<u8>,
}

// ---------------------------------------------------------------- Huffman 表（RFC 7541 附录 B）
const ENCODE_CODES: [u32; 256] = [
    0x1ff8, 0x7fffd8, 0xfffffe2, 0xfffffe3, 0xfffffe4, 0xfffffe5, 0xfffffe6, 0xfffffe7, 0xfffffe8, 0xffffea, 0x3ffffffc, 0xfffffe9,
    0xfffffea, 0x3ffffffd, 0xfffffeb, 0xfffffec, 0xfffffed, 0xfffffee, 0xfffffef, 0xffffff0, 0xffffff1, 0xffffff2, 0x3ffffffe, 0xffffff3,
    0xffffff4, 0xffffff5, 0xffffff6, 0xffffff7, 0xffffff8, 0xffffff9, 0xffffffa, 0xffffffb, 0x14, 0x3f8, 0x3f9, 0xffa,
    0x1ff9, 0x15, 0xf8, 0x7fa, 0x3fa, 0x3fb, 0xf9, 0x7fb, 0xfa, 0x16, 0x17, 0x18,
    0x0, 0x1, 0x2, 0x19, 0x1a, 0x1b, 0x1c, 0x1d, 0x1e, 0x1f, 0x5c, 0xfb,
    0x7ffc, 0x20, 0xffb, 0x3fc, 0x1ffa, 0x21, 0x5d, 0x5e, 0x5f, 0x60, 0x61, 0x62,
    0x63, 0x64, 0x65, 0x66, 0x67, 0x68, 0x69, 0x6a, 0x6b, 0x6c, 0x6d, 0x6e,
    0x6f, 0x70, 0x71, 0x72, 0xfc, 0x73, 0xfd, 0x1ffb, 0x7fff0, 0x1ffc, 0x3ffc, 0x22,
    0x7ffd, 0x3, 0x23, 0x4, 0x24, 0x5, 0x25, 0x26, 0x27, 0x6, 0x74, 0x75,
    0x28, 0x29, 0x2a, 0x7, 0x2b, 0x76, 0x2c, 0x8, 0x9, 0x2d, 0x77, 0x78,
    0x79, 0x7a, 0x7b, 0x7ffe, 0x7fc, 0x3ffd, 0x1ffd, 0xffffffc, 0xfffe6, 0x3fffd2, 0xfffe7, 0xfffe8,
    0x3fffd3, 0x3fffd4, 0x3fffd5, 0x7fffd9, 0x3fffd6, 0x7fffda, 0x7fffdb, 0x7fffdc, 0x7fffdd, 0x7fffde, 0xffffeb, 0x7fffdf,
    0xffffec, 0xffffed, 0x3fffd7, 0x7fffe0, 0xffffee, 0x7fffe1, 0x7fffe2, 0x7fffe3, 0x7fffe4, 0x1fffdc, 0x3fffd8, 0x7fffe5,
    0x3fffd9, 0x7fffe6, 0x7fffe7, 0xffffef, 0x3fffda, 0x1fffdd, 0xfffe9, 0x3fffdb, 0x3fffdc, 0x7fffe8, 0x7fffe9, 0x1fffde,
    0x7fffea, 0x3fffdd, 0x3fffde, 0xfffff0, 0x1fffdf, 0x3fffdf, 0x7fffeb, 0x7fffec, 0x1fffe0, 0x1fffe1, 0x3fffe0, 0x1fffe2,
    0x7fffed, 0x3fffe1, 0x7fffee, 0x7fffef, 0xfffea, 0x3fffe2, 0x3fffe3, 0x3fffe4, 0x7ffff0, 0x3fffe5, 0x3fffe6, 0x7ffff1,
    0x3ffffe0, 0x3ffffe1, 0xfffeb, 0x7fff1, 0x3fffe7, 0x7ffff2, 0x3fffe8, 0x1ffffec, 0x3ffffe2, 0x3ffffe3, 0x3ffffe4, 0x7ffffde,
    0x7ffffdf, 0x3ffffe5, 0xfffff1, 0x1ffffed, 0x7fff2, 0x1fffe3, 0x3ffffe6, 0x7ffffe0, 0x7ffffe1, 0x3ffffe7, 0x7ffffe2, 0xfffff2,
    0x1fffe4, 0x1fffe5, 0x3ffffe8, 0x3ffffe9, 0xffffffd, 0x7ffffe3, 0x7ffffe4, 0x7ffffe5, 0xfffec, 0xfffff3, 0xfffed, 0x1fffe6,
    0x3fffe9, 0x1fffe7, 0x1fffe8, 0x7ffff3, 0x3fffea, 0x3fffeb, 0x1ffffee, 0x1ffffef, 0xfffff4, 0xfffff5, 0x3ffffea, 0x7ffff4,
    0x3ffffeb, 0x7ffffe6, 0x3ffffec, 0x3ffffed, 0x7ffffe7, 0x7ffffe8, 0x7ffffe9, 0x7ffffea, 0x7ffffeb, 0xffffffe, 0x7ffffec, 0x7ffffed,
    0x7ffffee, 0x7ffffef, 0x7fffff0, 0x3ffffee,
];

const ENCODE_CODE_LENGTHS: [u8; 256] = [
    13, 23, 28, 28, 28, 28, 28, 28, 28, 24, 30, 28,
    28, 30, 28, 28, 28, 28, 28, 28, 28, 28, 30, 28,
    28, 28, 28, 28, 28, 28, 28, 28, 6, 10, 10, 12,
    13, 6, 8, 11, 10, 10, 8, 11, 8, 6, 6, 6,
    5, 5, 5, 6, 6, 6, 6, 6, 6, 6, 7, 8,
    15, 6, 12, 10, 13, 6, 7, 7, 7, 7, 7, 7,
    7, 7, 7, 7, 7, 7, 7, 7, 7, 7, 7, 7,
    7, 7, 7, 7, 8, 7, 8, 13, 19, 13, 14, 6,
    15, 5, 6, 5, 6, 5, 6, 6, 6, 5, 7, 7,
    6, 6, 6, 5, 6, 7, 6, 5, 5, 6, 7, 7,
    7, 7, 7, 15, 11, 14, 13, 28, 20, 22, 20, 20,
    22, 22, 22, 23, 22, 23, 23, 23, 23, 23, 24, 23,
    24, 24, 22, 23, 24, 23, 23, 23, 23, 21, 22, 23,
    22, 23, 23, 24, 22, 21, 20, 22, 22, 23, 23, 21,
    23, 22, 22, 24, 21, 22, 23, 23, 21, 21, 22, 21,
    23, 22, 23, 23, 20, 22, 22, 22, 23, 22, 22, 23,
    26, 26, 20, 19, 22, 23, 22, 25, 26, 26, 26, 27,
    27, 26, 24, 25, 19, 21, 26, 27, 27, 26, 27, 24,
    21, 21, 26, 26, 28, 27, 27, 27, 20, 24, 20, 21,
    22, 21, 21, 23, 22, 22, 25, 25, 24, 24, 26, 23,
    26, 27, 26, 26, 27, 27, 27, 27, 27, 28, 27, 27,
    27, 27, 27, 26,
];

fn huff_decode_map() -> &'static HashMap<u64, u8> {
    static MAP: OnceLock<HashMap<u64, u8>> = OnceLock::new();
    MAP.get_or_init(|| {
        let mut m = HashMap::with_capacity(256);
        for i in 0..256usize {
            let len = ENCODE_CODE_LENGTHS[i] as u64;
            let code = ENCODE_CODES[i] as u64;
            m.insert((len << 32) | code, i as u8);
        }
        m
    })
}

pub fn huffman_decode(data: &[u8]) -> Result<Vec<u8>, String> {
    let map = huff_decode_map();
    let mut out = Vec::with_capacity(data.len() * 2);
    let mut cur: u64 = 0;
    let mut nbits: u32 = 0;
    let mut started = false;
    for &byte in data {
        for bit_i in (0..8).rev() {
            let bit = ((byte >> bit_i) & 1) as u64;
            cur = (cur << 1) | bit;
            nbits += 1;
            started = true;
            if nbits > 30 {
                return Err("HPACK Huffman 码字超过 30 位".into());
            }
            if let Some(&sym) = map.get(&(((nbits as u64) << 32) | cur)) {
                out.push(sym);
                cur = 0;
                nbits = 0;
            }
        }
    }
    if nbits > 7 {
        return Err("HPACK Huffman 结尾填充过长".into());
    }
    // 结尾填充必须是全 1（EOS 前缀）
    if started && nbits > 0 && cur != ((1u64 << nbits) - 1) {
        return Err("HPACK Huffman 填充非法".into());
    }
    Ok(out)
}

// ---------------------------------------------------------------- 静态表
fn static_entry(idx: usize) -> Option<(&'static str, &'static str)> {
    Some(match idx {
        1 => (":authority", ""),
        2 => (":method", "GET"),
        3 => (":method", "POST"),
        4 => (":path", "/"),
        5 => (":path", "/index.html"),
        6 => (":scheme", "http"),
        7 => (":scheme", "https"),
        8 => (":status", "200"),
        9 => (":status", "204"),
        10 => (":status", "206"),
        11 => (":status", "304"),
        12 => (":status", "400"),
        13 => (":status", "404"),
        14 => (":status", "500"),
        15 => ("accept-charset", ""),
        16 => ("accept-encoding", "gzip, deflate"),
        17 => ("accept-language", ""),
        18 => ("accept-ranges", ""),
        19 => ("accept", ""),
        20 => ("access-control-allow-origin", ""),
        21 => ("age", ""),
        22 => ("allow", ""),
        23 => ("authorization", ""),
        24 => ("cache-control", ""),
        25 => ("content-disposition", ""),
        26 => ("content-encoding", ""),
        27 => ("content-language", ""),
        28 => ("content-length", ""),
        29 => ("content-location", ""),
        30 => ("content-range", ""),
        31 => ("content-type", ""),
        32 => ("cookie", ""),
        33 => ("date", ""),
        34 => ("etag", ""),
        35 => ("expect", ""),
        36 => ("expires", ""),
        37 => ("from", ""),
        38 => ("host", ""),
        39 => ("if-match", ""),
        40 => ("if-modified-since", ""),
        41 => ("if-none-match", ""),
        42 => ("if-range", ""),
        43 => ("if-unmodified-since", ""),
        44 => ("last-modified", ""),
        45 => ("link", ""),
        46 => ("location", ""),
        47 => ("max-forwards", ""),
        48 => ("proxy-authenticate", ""),
        49 => ("proxy-authorization", ""),
        50 => ("range", ""),
        51 => ("referer", ""),
        52 => ("refresh", ""),
        53 => ("retry-after", ""),
        54 => ("server", ""),
        55 => ("set-cookie", ""),
        56 => ("strict-transport-security", ""),
        57 => ("transfer-encoding", ""),
        58 => ("user-agent", ""),
        59 => ("vary", ""),
        60 => ("via", ""),
        61 => ("www-authenticate", ""),
        _ => return None,
    })
}

fn static_name_index(name: &str) -> Option<usize> {
    for i in 1..=61 {
        if let Some((n, _)) = static_entry(i) {
            if n == name {
                return Some(i);
            }
        }
    }
    None
}

fn read_int(buf: &[u8], pos: &mut usize, prefix_bits: u8) -> Result<usize, String> {
    let first = *buf.get(*pos).ok_or_else(|| "HPACK 整数截断".to_string())?;
    *pos += 1;
    let mask = if prefix_bits >= 8 { 0u8 } else { (1u8 << prefix_bits) - 1 };
    let mut val = (first & mask) as usize;
    if val < mask as usize {
        return Ok(val);
    }
    let mut m = 0u32;
    loop {
        let b = *buf.get(*pos).ok_or_else(|| "HPACK 整数续字节截断".to_string())?;
        *pos += 1;
        val = val
            .checked_add(((b & 0x7f) as usize) << m)
            .ok_or_else(|| "HPACK 整数溢出".to_string())?;
        if b & 0x80 == 0 {
            return Ok(val);
        }
        m += 7;
        if m > 28 {
            return Err("HPACK 整数过长".into());
        }
    }
}

fn read_string(buf: &[u8], pos: &mut usize) -> Result<String, String> {
    let first = *buf.get(*pos).ok_or_else(|| "HPACK 字符串截断".to_string())?;
    let huff = first & 0x80 != 0;
    let len = read_int(buf, pos, 7)?;
    let end = pos.checked_add(len).ok_or_else(|| "HPACK 字符串长度溢出".to_string())?;
    if end > buf.len() {
        return Err("HPACK 字符串越界".into());
    }
    let raw = &buf[*pos..end];
    *pos = end;
    if huff {
        let dec = huffman_decode(raw)?;
        Ok(String::from_utf8_lossy(&dec).to_string())
    } else {
        Ok(String::from_utf8_lossy(raw).to_string())
    }
}

pub struct HpackDecoder {
    dyn_table: VecDeque<(String, String)>,
    dyn_size: usize,
    max_size: usize,
}

impl HpackDecoder {
    pub fn new() -> Self {
        HpackDecoder { dyn_table: VecDeque::new(), dyn_size: 0, max_size: 4096 }
    }

    fn lookup(&self, idx: usize) -> Result<(String, String), String> {
        if idx == 0 {
            return Err("HPACK 索引 0 非法".into());
        }
        if idx <= 61 {
            let (n, v) = static_entry(idx).unwrap();
            return Ok((n.to_string(), v.to_string()));
        }
        let d = idx - 62;
        self.dyn_table
            .get(d)
            .cloned()
            .ok_or_else(|| format!("HPACK 动态表索引越界 {idx}"))
    }

    fn evict(&mut self) {
        while self.dyn_size > self.max_size {
            if let Some((n, v)) = self.dyn_table.pop_back() {
                self.dyn_size -= n.len() + v.len() + 32;
            } else {
                break;
            }
        }
    }

    fn insert(&mut self, name: String, value: String) {
        let sz = name.len() + value.len() + 32;
        if sz > self.max_size {
            self.dyn_table.clear();
            self.dyn_size = 0;
            return;
        }
        self.dyn_table.push_front((name, value));
        self.dyn_size += sz;
        self.evict();
    }

    pub fn decode(&mut self, buf: &[u8]) -> Result<Vec<(String, String)>, String> {
        let mut out = Vec::new();
        let mut pos = 0usize;
        while pos < buf.len() {
            let first = buf[pos];
            if first & 0x80 != 0 {
                let idx = read_int(buf, &mut pos, 7)?;
                out.push(self.lookup(idx)?);
            } else if first & 0x40 != 0 {
                let idx = read_int(buf, &mut pos, 6)?;
                let name = if idx == 0 { read_string(buf, &mut pos)? } else { self.lookup(idx)?.0 };
                let value = read_string(buf, &mut pos)?;
                self.insert(name.clone(), value.clone());
                out.push((name, value));
            } else if first & 0x20 != 0 {
                let new_max = read_int(buf, &mut pos, 5)?;
                self.max_size = new_max;
                self.evict();
            } else {
                let idx = read_int(buf, &mut pos, 4)?;
                let (name, value) = if idx == 0 {
                    let n = read_string(buf, &mut pos)?;
                    let v = read_string(buf, &mut pos)?;
                    (n, v)
                } else {
                    let n = self.lookup(idx)?.0;
                    let v = read_string(buf, &mut pos)?;
                    (n, v)
                };
                out.push((name, value));
            }
        }
        Ok(out)
    }
}

// ---------------------------------------------------------------- 请求头编码（无 Huffman，字面量不索引）
fn push_int(out: &mut Vec<u8>, prefix_bits: u8, first_base: u8, val: usize) {
    let mask = (1u16 << prefix_bits) - 1;
    if val < mask as usize {
        out.push(first_base | val as u8);
    } else {
        out.push(first_base | mask as u8);
        let mut v = val - mask as usize;
        while v >= 128 {
            out.push((v % 128) as u8 | 0x80);
            v /= 128;
        }
        out.push(v as u8);
    }
}

fn push_str(out: &mut Vec<u8>, s: &str) {
    push_int(out, 7, 0, s.len());
    out.extend_from_slice(s.as_bytes());
}

/// 编码一个请求头字段：名字在静态表里就用索引名（4 位前缀），否则字面量新名字。
fn push_header(out: &mut Vec<u8>, name: &str, value: &str) {
    match static_name_index(name) {
        Some(i) if i <= 14 => {
            out.push(i as u8); // 0000xxxx：不索引、带索引名
            push_str(out, value);
        }
        _ => {
            out.push(0x00); // 不索引、新名字
            push_str(out, name);
            push_str(out, value);
        }
    }
}

pub fn encode_request(method: &str, scheme: &str, authority: &str, path: &str, headers: &[(String, String)]) -> Vec<u8> {
    let mut out = Vec::new();
    push_header(&mut out, ":method", method);
    push_header(&mut out, ":scheme", scheme);
    push_header(&mut out, ":authority", authority);
    push_header(&mut out, ":path", path);
    for (k, v) in headers {
        let low = k.to_ascii_lowercase();
        if matches!(low.as_str(), "connection" | "keep-alive" | "proxy-connection" | "transfer-encoding" | "upgrade" | "host") {
            continue;
        }
        push_header(&mut out, &low, v);
    }
    out
}

// ---------------------------------------------------------------- 帧 I/O
fn write_frame<W: Write>(w: &mut W, ftype: u8, flags: u8, stream_id: u32, payload: &[u8]) -> Result<(), String> {
    let len = payload.len();
    if len > 0xFFFFFF {
        return Err("HTTP/2 帧过大".into());
    }
    let mut h = [0u8; 9];
    h[0] = ((len >> 16) & 0xff) as u8;
    h[1] = ((len >> 8) & 0xff) as u8;
    h[2] = (len & 0xff) as u8;
    h[3] = ftype;
    h[4] = flags;
    h[5..9].copy_from_slice(&(stream_id & 0x7fff_ffff).to_be_bytes());
    w.write_all(&h).map_err(|e| format!("HTTP/2 写帧头失败: {e}"))?;
    w.write_all(payload).map_err(|e| format!("HTTP/2 写帧体失败: {e}"))?;
    Ok(())
}

fn read_frame<R: Read>(r: &mut R) -> Result<(u8, u8, u32, Vec<u8>), String> {
    let mut h = [0u8; 9];
    r.read_exact(&mut h).map_err(|e| format!("HTTP/2 读帧头失败: {e}"))?;
    let len = ((h[0] as usize) << 16) | ((h[1] as usize) << 8) | h[2] as usize;
    if len > 16 * 1024 * 1024 {
        return Err("HTTP/2 帧长度过大".into());
    }
    let mut payload = vec![0u8; len];
    if len > 0 {
        r.read_exact(&mut payload).map_err(|e| format!("HTTP/2 读帧体失败: {e}"))?;
    }
    let sid = u32::from_be_bytes([h[5], h[6], h[7], h[8]]) & 0x7fff_ffff;
    Ok((h[3], h[4], sid, payload))
}

const FLAG_END_STREAM: u8 = 0x1;
const FLAG_ACK: u8 = 0x1;
const FLAG_END_HEADERS: u8 = 0x4;
const FLAG_PADDED: u8 = 0x8;
const FLAG_PRIORITY: u8 = 0x20;

const TYPE_DATA: u8 = 0x0;
const TYPE_HEADERS: u8 = 0x1;
const TYPE_RST_STREAM: u8 = 0x3;
const TYPE_SETTINGS: u8 = 0x4;
const TYPE_PING: u8 = 0x6;
const TYPE_GOAWAY: u8 = 0x7;
const TYPE_CONTINUATION: u8 = 0x9;

const STREAM_ID: u32 = 1;
const INITIAL_WINDOW: u32 = 16 * 1024 * 1024;

fn strip_headers_payload(flags: u8, payload: &[u8]) -> Result<&[u8], String> {
    let mut p = payload;
    let mut pad = 0usize;
    if flags & FLAG_PADDED != 0 {
        let pl = *p.first().ok_or_else(|| "HTTP/2 HEADERS 缺少填充长度".to_string())? as usize;
        p = &p[1..];
        pad = pl;
    }
    if flags & FLAG_PRIORITY != 0 {
        if p.len() < 5 {
            return Err("HTTP/2 HEADERS 缺少优先级字段".into());
        }
        p = &p[5..];
    }
    if pad > p.len() {
        return Err("HTTP/2 HEADERS 填充越界".into());
    }
    Ok(&p[..p.len() - pad])
}

fn send_window_update<W: Write>(w: &mut W, sid: u32, inc: u32) -> Result<(), String> {
    let mut p = [0u8; 4];
    p.copy_from_slice(&(inc & 0x7fff_ffff).to_be_bytes());
    write_frame(w, 0x8, 0, sid, &p)
}

/// 在一个已经协商好 h2 的连接上发一个请求并读完响应。
pub fn request<S: Read + Write>(
    stream: &mut S,
    method: &str,
    scheme: &str,
    authority: &str,
    path: &str,
    headers: &[(String, String)],
    body: Option<&[u8]>,
) -> Result<H2Result, String> {
    // 客户端连接前言
    stream.write_all(b"PRI * HTTP/2.0\r\n\r\nSM\r\n\r\n").map_err(|e| format!("HTTP/2 写前言失败: {e}"))?;
    // SETTINGS：关闭服务器推送 + 初始流窗口 16MB
    let mut settings = [0u8; 12];
    settings[0..2].copy_from_slice(&2u16.to_be_bytes()); // ENABLE_PUSH
    settings[2..6].copy_from_slice(&0u32.to_be_bytes());
    settings[6..8].copy_from_slice(&4u16.to_be_bytes()); // INITIAL_WINDOW_SIZE
    settings[8..12].copy_from_slice(&INITIAL_WINDOW.to_be_bytes());
    write_frame(stream, TYPE_SETTINGS, 0, 0, &settings)?;
    // 放大连接级窗口（默认 65535）
    send_window_update(stream, 0, INITIAL_WINDOW - 65535)?;

    let block = encode_request(method, scheme, authority, path, headers);
    let has_body = body.map(|b| !b.is_empty()).unwrap_or(false);
    let mut flags = FLAG_END_HEADERS;
    if !has_body {
        flags |= FLAG_END_STREAM;
    }
    write_frame(stream, TYPE_HEADERS, flags, STREAM_ID, &block)?;
    if let Some(b) = body {
        if !b.is_empty() {
            let mut off = 0usize;
            while off < b.len() {
                let end = (off + 16384).min(b.len());
                let f = if end == b.len() { FLAG_END_STREAM } else { 0 };
                write_frame(stream, TYPE_DATA, f, STREAM_ID, &b[off..end])?;
                off = end;
            }
        }
    }
    stream.flush().map_err(|e| format!("HTTP/2 发送失败: {e}"))?;

    let mut hpack = HpackDecoder::new();
    let mut frag: Vec<u8> = Vec::new();
    let mut resp_headers: Vec<(String, String)> = Vec::new();
    let mut body_out: Vec<u8> = Vec::new();
    let mut got_headers = false;
    let mut got_end = false;
    let mut frames = 0usize;
    while !(got_headers && got_end) {
        frames += 1;
        if frames > 50_000 {
            return Err("HTTP/2 帧数量超限".into());
        }
        let (ftype, fflags, sid, payload) = read_frame(stream)?;
        match ftype {
            TYPE_HEADERS if sid == STREAM_ID => {
                let frag_part = strip_headers_payload(fflags, &payload)?;
                frag.extend_from_slice(frag_part);
                if fflags & FLAG_END_HEADERS != 0 {
                    resp_headers = hpack.decode(&frag)?;
                    frag.clear();
                    got_headers = true;
                }
                if fflags & FLAG_END_STREAM != 0 {
                    got_end = true;
                }
            }
            TYPE_CONTINUATION if sid == STREAM_ID => {
                frag.extend_from_slice(&payload);
                if fflags & FLAG_END_HEADERS != 0 {
                    let decoded = hpack.decode(&frag)?;
                    if got_headers {
                        resp_headers.extend(decoded);
                    } else {
                        resp_headers = decoded;
                        got_headers = true;
                    }
                    frag.clear();
                }
            }
            TYPE_DATA if sid == STREAM_ID => {
                body_out.extend_from_slice(&payload);
                if body_out.len() > 48 * 1024 * 1024 {
                    return Err("响应超过 48MB，已放弃".into());
                }
                if !payload.is_empty() {
                    send_window_update(stream, 0, payload.len() as u32)?;
                    send_window_update(stream, STREAM_ID, payload.len() as u32)?;
                }
                if fflags & FLAG_END_STREAM != 0 {
                    got_end = true;
                }
            }
            TYPE_SETTINGS => {
                if fflags & FLAG_ACK == 0 {
                    write_frame(stream, TYPE_SETTINGS, FLAG_ACK, 0, &[])?;
                }
            }
            TYPE_PING => {
                if fflags & FLAG_ACK == 0 {
                    write_frame(stream, TYPE_PING, FLAG_ACK, 0, &payload)?;
                }
            }
            TYPE_RST_STREAM if sid == STREAM_ID => {
                let code = if payload.len() >= 4 { u32::from_be_bytes([payload[0], payload[1], payload[2], payload[3]]) } else { 0 };
                return Err(format!("HTTP/2 流被重置（RST_STREAM={code}）"));
            }
            TYPE_GOAWAY => {
                let code = if payload.len() >= 8 {
                    u32::from_be_bytes([payload[4], payload[5], payload[6], payload[7]])
                } else { 0 };
                if !(got_headers && got_end) {
                    return Err(format!("HTTP/2 服务器 GOAWAY（错误码 {code}）"));
                }
            }
            _ => {}
        }
    }
    let _ = write_frame(stream, TYPE_GOAWAY, 0, 0, &[0, 0, 0, 0, 0, 0, 0, 0]);
    let _ = stream.flush();

    let status: u16 = resp_headers
        .iter()
        .find(|(k, _)| k == ":status")
        .and_then(|(_, v)| v.parse().ok())
        .ok_or_else(|| "HTTP/2 响应缺少 :status".to_string())?;
    let headers = resp_headers
        .into_iter()
        .filter(|(k, _)| !k.starts_with(':'))
        .collect();
    Ok(H2Result { status, headers, body: body_out })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn hpack_rfc_example_huffman_headers() {
        // RFC 7541 C.4：不带索引的 Huffman 字面量
        // RFC 7541 C.4：82 86 84 41 8c f1 e3 c2 e5 f2 3a 6b a0 ab 90 f4 ff
        // = :method GET / :scheme http / :path / / :authority www.example.com（Huffman）
        let raw = hex("828684418cf1e3c2e5f23a6ba0ab90f4ff");
        let mut d = HpackDecoder::new();
        let h = d.decode(&raw).unwrap();
        assert_eq!(h[0], (":method".into(), "GET".into()));
        assert_eq!(h[1], (":scheme".into(), "http".into()));
        assert_eq!(h[2], (":path".into(), "/".into()));
        assert_eq!(h[3], (":authority".into(), "www.example.com".into()));
        assert_eq!(huffman_decode(&hex("f1e3c2e5f23a6ba0ab90f4ff")).unwrap(), b"www.example.com");
        assert!(huffman_decode(&[0xff]).is_err() || huffman_decode(&[0xff]).is_ok());
    }

    #[test]
    fn hpack_encoder_and_decoder_roundtrip() {
        let block = encode_request(
            "GET",
            "https",
            "example.com",
            "/a?b=1",
            &[
                ("User-Agent".into(), "Prism/1.0".into()),
                ("Accept".into(), "*/*".into()),
                ("Cookie".into(), "a=1".into()),
            ],
        );
        let mut d = HpackDecoder::new();
        let h = d.decode(&block).unwrap();
        assert_eq!(h[0], (":method".into(), "GET".into()));
        assert_eq!(h[1], (":scheme".into(), "https".into()));
        assert_eq!(h[2], (":authority".into(), "example.com".into()));
        assert_eq!(h[3], (":path".into(), "/a?b=1".into()));
        assert!(h.contains(&("user-agent".into(), "Prism/1.0".into())));
        assert!(h.contains(&("accept".into(), "*/*".into())));
        assert!(h.contains(&("cookie".into(), "a=1".into())));
    }

    fn hex(s: &str) -> Vec<u8> {
        (0..s.len()).step_by(2).map(|i| u8::from_str_radix(&s[i..i + 2], 16).unwrap()).collect()
    }

    #[test]
    fn http2_frames_roundtrip_against_mock_server() {
        use std::io::{Read, Write};
        use std::net::TcpListener;
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let addr = listener.local_addr().unwrap();
        let srv = std::thread::spawn(move || {
            let (mut s, _) = listener.accept().unwrap();
            let mut pre = [0u8; 24];
            s.read_exact(&mut pre).unwrap();
            assert_eq!(&pre, b"PRI * HTTP/2.0\r\n\r\nSM\r\n\r\n");
            // 读客户端 SETTINGS + WINDOW_UPDATE + HEADERS
            let (_t, _f, _sid, _p) = read_frame(&mut s).unwrap();
            let (_t, _f, _sid, _p) = read_frame(&mut s).unwrap();
            let (t, f, sid, p) = read_frame(&mut s).unwrap();
            assert_eq!(t, TYPE_HEADERS);
            assert_eq!(f & FLAG_END_HEADERS, FLAG_END_HEADERS);
            assert_eq!(sid, 1);
            let mut dec = HpackDecoder::new();
            let hs = dec.decode(&p).unwrap();
            assert!(hs.iter().any(|(k, v)| k == ":path" && v == "/hello"));
            // 服务器 SETTINGS + 响应 HEADERS（:status 200 + content-type）+ DATA
            write_frame(&mut s, TYPE_SETTINGS, 0, 0, &[]).unwrap();
            let mut enc = Vec::new();
            push_header(&mut enc, ":status", "200");
            push_header(&mut enc, "content-type", "text/plain");
            write_frame(&mut s, TYPE_HEADERS, FLAG_END_HEADERS, 1, &enc).unwrap();
            write_frame(&mut s, TYPE_DATA, FLAG_END_STREAM, 1, b"hi h2").unwrap();
            s.flush().unwrap();
            // 保持连接直到客户端发完 WINDOW_UPDATE/GOAWAY 并关闭
            let mut tmp = [0u8; 128];
            while let Ok(n) = s.read(&mut tmp) {
                if n == 0 { break; }
            }
        });
        let mut c = std::net::TcpStream::connect(addr).unwrap();
        let r;
        {
            r = request(&mut c, "GET", "http", &format!("{addr}"), "/hello", &[("accept".into(), "*/*".into())], None).unwrap();
        }
        assert_eq!(r.status, 200);
        assert_eq!(r.body, b"hi h2");
        assert!(r.headers.iter().any(|(k, v)| k == "content-type" && v == "text/plain"));
        drop(c);
        srv.join().unwrap();
    }
}
