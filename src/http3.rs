//! HTTP/3 客户端（自研 QUIC v1 传输 + HTTP/3 帧 + QPACK 静态表解码）。
//!
//! P10：TLS 1.3 握手与密钥派生交给 rustls 的 QUIC 接口（`rustls::quic`），
//! 其余全部自己实现：QUIC 变量长整数、Initial/Handshake/1-RTT 加解密与包头保护、
//! CRYPTO/STREAM/ACK 等帧、多流重组、PTO 重传、HTTP/3 控制流与 SETTINGS、
//! QPACK 字段节编码（静态表 + 字面量）与解码（静态表 + 字面量 + Huffman）。

use std::collections::{BTreeMap, HashMap};
use std::net::{ToSocketAddrs, UdpSocket};
use std::sync::Arc;
use std::time::{Duration, Instant};

use crate::hpack_tables::{HUFFMAN, QPACK_STATIC};

pub struct H3Response {
    pub status: u16,
    pub headers: Vec<(String, String)>,
    pub body: Vec<u8>,
    pub protocol: &'static str,
}

// ------------------------------------------------------------------ varint

pub fn put_varint(out: &mut Vec<u8>, v: u64) {
    if v < (1 << 6) {
        out.push(v as u8);
    } else if v < (1 << 14) {
        out.push(0x40 | (v >> 8) as u8);
        out.push(v as u8);
    } else if v < (1 << 30) {
        out.push(0x80 | (v >> 24) as u8);
        out.push((v >> 16) as u8);
        out.push((v >> 8) as u8);
        out.push(v as u8);
    } else {
        out.push(0xc0 | (v >> 56) as u8);
        for s in (0..7).rev() {
            out.push((v >> (s * 8)) as u8);
        }
    }
}

fn get_varint(b: &[u8], pos: &mut usize) -> Option<u64> {
    let first = *b.get(*pos)?;
    let len = 1usize << (first >> 6);
    if *pos + len > b.len() {
        return None;
    }
    let mut v = (first & 0x3f) as u64;
    for i in 1..len {
        v = (v << 8) | b[*pos + i] as u64;
    }
    *pos += len;
    Some(v)
}

// ------------------------------------------------------------------ Huffman / QPACK

fn huff_tree() -> &'static Vec<[i32; 2]> {
    static TREE: std::sync::OnceLock<Vec<[i32; 2]>> = std::sync::OnceLock::new();
    TREE.get_or_init(|| {
        // 叶子直接挂在父节点的边指针上（负值 = -(符号+1)），不额外占一位
        let mut nodes: Vec<[i32; 2]> = vec![[0, 0]];
        for (sym, &(code, len)) in HUFFMAN.iter().enumerate() {
            if len == 0 {
                continue;
            }
            let mut node = 0usize;
            for i in (0..len).rev() {
                let bit = ((code >> i) & 1) as usize;
                let leaf = -(sym as i32 + 1);
                if i == 0 {
                    if nodes[node][bit] == 0 {
                        nodes[node][bit] = leaf;
                    }
                } else {
                    let c = nodes[node][bit];
                    if c == 0 {
                        nodes.push([0, 0]);
                        let idx = nodes.len() as i32;
                        nodes[node][bit] = idx;
                        node = idx as usize - 1;
                    } else if c > 0 {
                        node = c as usize - 1;
                    } else {
                        break;
                    }
                }
            }
        }
        nodes
    })
}

fn huff_decode(data: &[u8]) -> Result<Vec<u8>, String> {
    let t = huff_tree();
    let mut out = Vec::new();
    let mut node = 0usize;
    let mut depth = 0usize;
    let mut pending = false;
    for &byte in data {
        for i in (0..8).rev() {
            let bit = ((byte >> i) & 1) as usize;
            let c = t[node][bit];
            if c == 0 {
                return Err("huffman: invalid code".into());
            }
            if c < 0 {
                let sym = (-c - 1) as u32;
                if sym == 256 {
                    return Err("huffman: EOS symbol in string".into());
                }
                out.push(sym as u8);
                node = 0;
                depth = 0;
                pending = false;
            } else {
                node = (c - 1) as usize;
                depth += 1;
                pending = true;
                if depth > 30 {
                    return Err("huffman: code too long".into());
                }
            }
        }
    }
    // 末尾只允许全 1 的填充（<=7 位），这里宽容地忽略未闭合路径
    let _ = pending;
    Ok(out)
}

fn qpack_int(data: &[u8], pos: &mut usize, prefix: u8) -> Option<u64> {
    let first = *data.get(*pos)? as u64;
    let mask = (1u64 << prefix) - 1;
    let mut v = first & mask;
    *pos += 1;
    if v < mask {
        return Some(v);
    }
    let mut shift = 0u32;
    loop {
        let b = *data.get(*pos)? as u64;
        *pos += 1;
        v = v.checked_add((b & 0x7f) << shift)?;
        if b & 0x80 == 0 {
            break;
        }
        shift += 7;
        if shift > 56 {
            return None;
        }
    }
    Some(v)
}

fn qpack_put_int(out: &mut Vec<u8>, prefix: u8, high: u8, mut v: u64) {
    let mask = (1u64 << prefix) - 1;
    if v < mask {
        out.push(high | v as u8);
        return;
    }
    out.push(high | mask as u8);
    v -= mask;
    while v >= 128 {
        out.push(((v as u8) & 0x7f) | 0x80);
        v >>= 7;
    }
    out.push(v as u8);
}

fn qpack_put_str(out: &mut Vec<u8>, s: &[u8]) {
    qpack_put_int(out, 7, 0, s.len() as u64);
    out.extend_from_slice(s);
}

fn qpack_put_literal(out: &mut Vec<u8>, name: &str, value: &str) {
    // Literal Field Line with Literal Name: 001 N H NameLen(3+)；名字长度是 3 位前缀
    let nb = name.as_bytes();
    qpack_put_int(out, 3, 0x20, nb.len() as u64);
    out.extend_from_slice(nb);
    qpack_put_str(out, value.as_bytes());
}

fn qpack_string(data: &[u8], pos: &mut usize) -> Option<String> {
    let h = (*data.get(*pos)? & 0x80) != 0;
    let len = qpack_int(data, pos, 7)? as usize;
    if *pos + len > data.len() {
        return None;
    }
    let raw = &data[*pos..*pos + len];
    *pos += len;
    if h {
        let d = huff_decode(raw).ok()?;
        Some(String::from_utf8_lossy(&d).into_owned())
    } else {
        Some(String::from_utf8_lossy(raw).into_owned())
    }
}

/// 解码「字面量名字」形式里的名字：3 位前缀长度 + 0x08 位的 Huffman 标记。
fn qpack_name_string(data: &[u8], pos: &mut usize) -> Option<String> {
    let h = (*data.get(*pos)? & 0x08) != 0;
    let len = qpack_int(data, pos, 3)? as usize;
    if *pos + len > data.len() {
        return None;
    }
    let raw = &data[*pos..*pos + len];
    *pos += len;
    if h {
        let d = huff_decode(raw).ok()?;
        Some(String::from_utf8_lossy(&d).into_owned())
    } else {
        Some(String::from_utf8_lossy(raw).into_owned())
    }
}

/// 解码 QPACK 字段节（只支持静态表 + 字面量；动态表在协商容量为 0 时不会出现）。
pub fn qpack_decode_section(data: &[u8]) -> Result<Vec<(String, String)>, String> {
    let mut pos = 0usize;
    let ric = qpack_int(data, &mut pos, 8).ok_or("qpack: bad field section prefix")?;
    let delta = qpack_int(data, &mut pos, 7).ok_or("qpack: bad field section prefix")?;
    if ric != 0 {
        return Err(format!("qpack: dynamic table required (insert count {ric})"));
    }
    let _ = delta;
    let mut out = Vec::new();
    while pos < data.len() {
        let b = data[pos];
        if b & 0x80 != 0 {
            // Indexed Field Line: 1 T Index(6+)
            let t = (b & 0x40) != 0;
            let idx = qpack_int(data, &mut pos, 6).ok_or("qpack: bad index")? as usize;
            if !t {
                return Err("qpack: dynamic table index".into());
            }
            let (n, v) = *QPACK_STATIC.get(idx).ok_or("qpack: static index out of range")?;
            out.push((n.to_string(), v.to_string()));
        } else if b & 0xC0 == 0x40 {
            // Literal Field Line with Name Reference: 01 N T NameIndex(4+)
            let t = (b & 0x10) != 0;
            let idx = qpack_int(data, &mut pos, 4).ok_or("qpack: bad name index")? as usize;
            if !t {
                return Err("qpack: dynamic name reference".into());
            }
            let (n, _) = *QPACK_STATIC.get(idx).ok_or("qpack: static index out of range")?;
            let v = qpack_string(data, &mut pos).ok_or("qpack: bad value string")?;
            out.push((n.to_string(), v));
        } else if b & 0xE0 == 0x20 {
            // Literal Field Line with Literal Name: 001 N H NameLen(3+)
            // 名字长度是 3 位前缀，H 位在 0x08；值字符串才是 7 位前缀、H 位在 0x80
            let n = qpack_name_string(data, &mut pos).ok_or("qpack: bad name string")?;
            let v = qpack_string(data, &mut pos).ok_or("qpack: bad value string")?;
            out.push((n, v));
        } else {
            return Err(format!("qpack: unsupported field line pattern {b:#04x}"));
        }
    }
    Ok(out)
}

// ------------------------------------------------------------------ stream reassembly

#[derive(Default)]
struct StreamBuf {
    data: Vec<u8>,
    chunks: BTreeMap<u64, Vec<u8>>,
    fin_at: Option<u64>,
}

impl StreamBuf {
    fn insert(&mut self, off: u64, bytes: &[u8], fin: bool) {
        if fin {
            self.fin_at = Some(off + bytes.len() as u64);
        }
        if off > self.data.len() as u64 {
            self.chunks.entry(off).or_insert_with(|| bytes.to_vec());
            return;
        }
        let end = off + bytes.len() as u64;
        if end > self.data.len() as u64 {
            let skip = (self.data.len() as u64 - off) as usize;
            self.data.extend_from_slice(&bytes[skip..]);
        }
        loop {
            let next = self.data.len() as u64;
            let k = match self.chunks.range(..=next).next() {
                Some((&k, _)) => k,
                None => break,
            };
            let v = self.chunks.remove(&k).unwrap();
            let v_end = k + v.len() as u64;
            if v_end > self.data.len() as u64 {
                let skip = (self.data.len() as u64 - k) as usize;
                self.data.extend_from_slice(&v[skip..]);
            }
        }
    }

    fn complete(&self) -> bool {
        self.fin_at.map(|f| self.data.len() as u64 >= f).unwrap_or(false)
    }
}

// ------------------------------------------------------------------ QUIC connection

#[derive(Clone, Copy, PartialEq)]
enum UniKind {
    Control,
    QpackEnc,
    QpackDec,
    Ignore,
}

struct Conn {
    sock: UdpSocket,
    dcid: Vec<u8>,
    scid: Vec<u8>,
    tls: rustls::quic::ClientConnection,
    keys: [Option<rustls::quic::Keys>; 3],
    pn: [u64; 3],
    largest_rx: [Option<u64>; 3],
    recv_pns: [Vec<u64>; 3],
    ack_pending: [bool; 3],
    crypto_buf: [Vec<u8>; 3],
    crypto_chunks: [BTreeMap<u64, Vec<u8>>; 3],
    tls_fed: [usize; 3],
    crypto_out: [Vec<u8>; 3],
    crypto_sent: [usize; 3],
    streams: HashMap<u64, StreamBuf>,
    stream0_parsed: usize,
    resp_headers: Option<(u16, Vec<(String, String)>)>,
    trailers: Vec<(String, String)>,
    resp_body: Vec<u8>,
    handshake_done: bool,
    request_sent: bool,
    request_stream_payload: Vec<u8>,
    request_sid: u64,
    uni_kinds: HashMap<u64, UniKind>,
    uni_cursor: HashMap<u64, usize>,
    path_resp: Vec<[u8; 8]>,
    goaway: bool,
    server_settings: Vec<(u64, u64)>,
    debug: bool,
    datagrams_rx: usize,
    datagrams_tx: usize,
}

fn decode_pn(trunc: u64, pn_len: usize, largest: Option<u64>) -> u64 {
    let expected = match largest {
        Some(l) => l + 1,
        None => 0,
    };
    let bits = (pn_len * 8) as u32;
    if bits >= 64 {
        return trunc;
    }
    let window = 1u64 << bits;
    let half = window / 2;
    let mask = window - 1;
    let mut cand = (expected & !mask) | (trunc & mask);
    if cand + half <= expected && cand < (1u64 << 62) - window {
        cand += window;
    } else if cand > expected + half && cand >= window {
        cand -= window;
    }
    cand
}

/// 用一组方向密钥解密一个 QUIC 包，返回 (包号, 明文负载)。
fn decrypt_packet(
    keys: &rustls::quic::Keys,
    packet: &[u8],
    pn_offset: usize,
    largest: Option<u64>,
) -> Result<(u64, Vec<u8>), String> {
    if pn_offset >= packet.len() {
        return Err("QUIC 包太短".into());
    }
    let first_raw = packet[0];
    if pn_offset + 4 > packet.len() {
        return Err("QUIC 包头被截断".into());
    }
    let sample_start = pn_offset + 4;
    if sample_start + 16 > packet.len() {
        return Err("QUIC 包太短，取不到包头保护样本".into());
    }
    let mut sample = [0u8; 16];
    sample.copy_from_slice(&packet[sample_start..sample_start + 16]);
    let mut first = first_raw;
    // 包号长度本身也受包头保护：必须按 4 字节缓冲区解掩码，
    // 再从解掩码后的首字节读出真实包号长度（1..=4）。
    let mut pnb = [0u8; 4];
    pnb.copy_from_slice(&packet[pn_offset..pn_offset + 4]);
    keys.remote
        .header
        .decrypt_in_place(&sample, &mut first, &mut pnb)
        .map_err(|e| format!("QUIC 包头保护解密失败: {e}"))?;
    let pn_len = (first & 0x03) as usize + 1;
    if pn_offset + pn_len > packet.len() {
        return Err("QUIC 包头被截断".into());
    }
    let mut trunc = 0u64;
    for &b in &pnb[..pn_len] {
        trunc = (trunc << 8) | b as u64;
    }
    let pn = decode_pn(trunc, pn_len, largest);
    let mut aad = packet[..pn_offset].to_vec();
    aad[0] = first;
    aad.extend_from_slice(&pnb[..pn_len]);
    let mut payload = packet[pn_offset + pn_len..].to_vec();
    let plain = keys
        .remote
        .packet
        .decrypt_in_place(pn, &aad, &mut payload)
        .map_err(|e| format!("QUIC 负载解密失败: {e}"))?;
    Ok((pn, plain.to_vec()))
}

fn transport_params(scid: &[u8]) -> Vec<u8> {
    fn param(out: &mut Vec<u8>, id: u64, val: &[u8]) {
        put_varint(out, id);
        put_varint(out, val.len() as u64);
        out.extend_from_slice(val);
    }
    fn vint(out: &mut Vec<u8>, id: u64, v: u64) {
        let mut b = Vec::new();
        put_varint(&mut b, v);
        param(out, id, &b);
    }
    let mut out = Vec::new();
    vint(&mut out, 0x01, 30_000); // max_idle_timeout
    vint(&mut out, 0x03, 1350); // max_udp_payload_size
    vint(&mut out, 0x04, 32 * 1024 * 1024); // initial_max_data
    vint(&mut out, 0x05, 8 * 1024 * 1024); // initial_max_stream_data_bidi_local
    vint(&mut out, 0x06, 1024 * 1024); // initial_max_stream_data_bidi_remote
    vint(&mut out, 0x07, 1024 * 1024); // initial_max_stream_data_uni
    vint(&mut out, 0x08, 64); // initial_max_streams_bidi
    vint(&mut out, 0x09, 64); // initial_max_streams_uni
    vint(&mut out, 0x0b, 25); // max_ack_delay
    param(&mut out, 0x0c, &[]); // disable_active_migration
    vint(&mut out, 0x0e, 4); // active_connection_id_limit
    param(&mut out, 0x0f, scid); // initial_source_connection_id
    out
}

pub fn h3_client_config() -> Result<Arc<rustls::ClientConfig>, String> {
    static CFG: std::sync::OnceLock<Result<Arc<rustls::ClientConfig>, String>> =
        std::sync::OnceLock::new();
    CFG.get_or_init(|| {
        let mut roots = rustls::RootCertStore::empty();
        roots.extend(webpki_roots::TLS_SERVER_ROOTS.iter().cloned());
        crate::net::load_system_roots(&mut roots);
        let mut cfg = rustls::ClientConfig::builder_with_protocol_versions(&[&rustls::version::TLS13])
            .with_root_certificates(roots)
            .with_no_client_auth();
        cfg.alpn_protocols = vec![b"h3".to_vec()];
        Ok(Arc::new(cfg))
    })
    .clone()
}

impl Conn {
    fn new(host: &str, port: u16, debug: bool) -> Result<Conn, String> {
        let cfg = h3_client_config()?;
        let suite = cfg.check_quic().map_err(|e| format!("TLS 配置不支持 QUIC: {e}"))?;
        let mut rng = [0u8; 16];
        ring::rand::SecureRandom::fill(&ring::rand::SystemRandom::new(), &mut rng)
            .map_err(|_| "随机数生成失败".to_string())?;
        let dcid = rng[..8].to_vec();
        let scid = rng[8..].to_vec();
        let keys = rustls::quic::Keys::initial(
            rustls::quic::Version::V1,
            suite.suite,
            suite.quic,
            &dcid,
            rustls::Side::Client,
        );
        let name = rustls::pki_types::ServerName::try_from(host.to_owned())
            .map_err(|e| format!("SNI 名称非法 {host}: {e}"))?;
        let params = transport_params(&scid);
        let tls = rustls::quic::ClientConnection::new(cfg, rustls::quic::Version::V1, name, params)
            .map_err(|e| format!("QUIC TLS 初始化失败: {e}"))?;
        let addr = (host, port)
            .to_socket_addrs()
            .map_err(|e| format!("DNS 解析失败 {host}: {e}"))?
            .next()
            .ok_or_else(|| format!("DNS 无结果 {host}"))?;
        let bind = if addr.is_ipv4() { "0.0.0.0:0" } else { "[::]:0" };
        let sock = UdpSocket::bind(bind).map_err(|e| format!("UDP 绑定失败: {e}"))?;
        sock.connect(addr).map_err(|e| format!("UDP connect 失败: {e}"))?;
        let _ = sock.set_read_timeout(Some(Duration::from_millis(20)));
        let mut c = Conn {
            sock,
            dcid,
            scid,
            tls,
            keys: [Some(keys), None, None],
            pn: [0; 3],
            largest_rx: [None; 3],
            recv_pns: [Vec::new(), Vec::new(), Vec::new()],
            ack_pending: [false; 3],
            crypto_buf: [Vec::new(), Vec::new(), Vec::new()],
            crypto_chunks: [BTreeMap::new(), BTreeMap::new(), BTreeMap::new()],
            tls_fed: [0; 3],
            crypto_out: [Vec::new(), Vec::new(), Vec::new()],
            crypto_sent: [0; 3],
            streams: HashMap::new(),
            stream0_parsed: 0,
            resp_headers: None,
            trailers: Vec::new(),
            resp_body: Vec::new(),
            handshake_done: false,
            request_sent: false,
            request_stream_payload: Vec::new(),
            request_sid: 0,
            uni_kinds: HashMap::new(),
            uni_cursor: HashMap::new(),
            path_resp: Vec::new(),
            goaway: false,
            server_settings: Vec::new(),
            debug,
            datagrams_rx: 0,
            datagrams_tx: 0,
        };
        c.pump_tls()?;
        Ok(c)
    }

    fn level(&self) -> usize {
        if self.keys[2].is_some() {
            2
        } else if self.keys[1].is_some() {
            1
        } else {
            0
        }
    }

    /// 把收到的 CRYPTO 数据喂给 TLS，再把 TLS 要发的握手数据排进对应加密级别。
    fn pump_tls(&mut self) -> Result<(), String> {
        loop {
            let mut changed = false;
            // 把已收到的连续握手字节按 Initial → Handshake → 1-RTT 顺序喂给 TLS
            for sp in 0..3 {
                let have = self.crypto_buf[sp].len();
                if have > self.tls_fed[sp] {
                    let data = self.crypto_buf[sp][self.tls_fed[sp]..have].to_vec();
                    self.tls_fed[sp] = have;
                    let spc = match sp {
                        0 => rustls::quic::Space::Initial,
                        1 => rustls::quic::Space::Handshake,
                        _ => rustls::quic::Space::ApplicationData,
                    };
                    if let Err(e) = self.tls.read_hs_in_space(&data, spc) {
                        let alert = self.tls.alert();
                        return Err(format!("QUIC TLS 握手失败: {e} (alert {:?})", alert));
                    }
                    changed = true;
                }
            }
            let mut out = Vec::new();
            let kc = self.tls.write_hs(&mut out);
            let lvl = self.level();
            if !out.is_empty() {
                self.crypto_out[lvl].extend_from_slice(&out);
                changed = true;
            }
            if let Some(kc) = kc {
                match kc {
                    rustls::quic::KeyChange::Handshake { keys } => self.keys[1] = Some(keys),
                    rustls::quic::KeyChange::OneRtt { keys, .. } => self.keys[2] = Some(keys),
                }
                changed = true;
            }
            if !changed {
                break;
            }
        }
        if !self.handshake_done && self.keys[2].is_some() && !self.tls.is_handshaking() {
            self.handshake_done = true;
            if self.debug {
                eprintln!("[h3] handshake done, alpn={:?}", self.tls.alpn_protocol());
            }
        }
        Ok(())
    }

    fn send_packet(&mut self, space: usize, frames: &[u8], pad_to: usize) -> Result<(), String> {
        let Some(keys) = self.keys[space].as_ref() else {
            return Err(format!("QUIC space {space} has no keys yet"));
        };
        let pn = self.pn[space];
        self.pn[space] += 1;
        let pn_len = 4usize;
        let mut payload = frames.to_vec();
        let mut header = Vec::new();
        match space {
            0 | 1 => {
                let typ = if space == 0 { 0xc0u8 } else { 0xe0u8 };
                header.push(typ | (pn_len as u8 - 1));
                header.extend_from_slice(&1u32.to_be_bytes());
                header.push(self.dcid.len() as u8);
                header.extend_from_slice(&self.dcid);
                header.push(self.scid.len() as u8);
                header.extend_from_slice(&self.scid);
                if space == 0 {
                    put_varint(&mut header, 0); // token 为空
                }
                // 先算长度字段宽度（2 字节或 4 字节）
                let need_len = |plen: usize| -> usize {
                    let len = pn_len + plen + 16;
                    if len < (1 << 14) { 2 } else { 4 }
                };
                let mut lb = need_len(payload.len());
                if pad_to > 0 {
                    let total = header.len() + lb + pn_len + payload.len() + 16;
                    if total < pad_to {
                        payload.resize(payload.len() + (pad_to - total), 0x00);
                        lb = need_len(payload.len());
                    }
                }
                let plen = pn_len + payload.len() + 16;
                put_varint(&mut header, plen as u64);
                let _ = lb;
            }
            _ => {
                header.push(0x40 | (pn_len as u8 - 1));
                header.extend_from_slice(&self.dcid);
            }
        }
        let pn_offset = header.len();
        header.extend_from_slice(&(pn as u32).to_be_bytes());
        let mut enc = payload.clone();
        let tag = keys
            .local
            .packet
            .encrypt_in_place(pn, &header, &mut enc)
            .map_err(|e| format!("QUIC 负载加密失败: {e}"))?;
        let mut full = header.clone();
        full.extend_from_slice(&enc);
        full.extend_from_slice(tag.as_ref());
        let sample_start = pn_offset + 4;
        if sample_start + 16 > full.len() {
            return Err("QUIC 包太短，无法加包头保护".into());
        }
        let mut sample = [0u8; 16];
        sample.copy_from_slice(&full[sample_start..sample_start + 16]);
        let mut first = full[0];
        let mut pnb = [0u8; 4];
        pnb.copy_from_slice(&full[pn_offset..pn_offset + pn_len]);
        keys.local
            .header
            .encrypt_in_place(&sample, &mut first, &mut pnb)
            .map_err(|e| format!("QUIC 包头保护加密失败: {e}"))?;
        full[0] = first;
        full[pn_offset..pn_offset + pn_len].copy_from_slice(&pnb);
        self.sock.send(&full).map_err(|e| format!("QUIC UDP 发送失败: {e}"))?;
        self.datagrams_tx += 1;
        if self.debug {
            eprintln!("[h3] tx space={space} pn={pn} len={} pad={pad_to} frames={:02x?}", full.len(), &frames[..frames.len().min(24)]);
        }
        Ok(())
    }

    /// 发送一段 CRYPTO 帧（offset..），可跨多个包。
    fn send_crypto_range(&mut self, space: usize, from: usize) -> Result<(), String> {
        let data = self.crypto_out[space].clone();
        let mut off = from;
        let chunk = if space == 0 { 1050 } else { 1050 };
        while off < data.len() {
            let end = (off + chunk).min(data.len());
            let mut frames = Vec::new();
            frames.push(0x06u8); // CRYPTO
            put_varint(&mut frames, off as u64);
            put_varint(&mut frames, (end - off) as u64);
            frames.extend_from_slice(&data[off..end]);
            self.send_packet(space, &frames, if space == 0 { 1200 } else { 0 })?;
            off = end;
        }
        if space == 0 && data.is_empty() {
            // 只有 ACK 的 Initial 包也要凑满 1200
        }
        Ok(())
    }

    fn record_pn(&mut self, space: usize, pn: u64) {
        if self.recv_pns[space].contains(&pn) {
            return;
        }
        self.recv_pns[space].push(pn);
        if self.largest_rx[space].map(|l| pn > l).unwrap_or(true) {
            self.largest_rx[space] = Some(pn);
        }
        self.ack_pending[space] = true;
    }

    fn build_ack(&mut self, space: usize) -> Option<Vec<u8>> {
        if !self.ack_pending[space] || self.recv_pns[space].is_empty() {
            return None;
        }
        let mut pns = self.recv_pns[space].clone();
        pns.sort_unstable();
        pns.dedup();
        let largest = *pns.last().unwrap();
        // 从大到小收集连续区间
        let mut ranges: Vec<(u64, u64)> = Vec::new(); // (first_pn, last_pn)
        let mut hi = largest;
        let mut lo = largest;
        for &p in pns.iter().rev().skip(1) {
            if p + 1 == lo {
                lo = p;
            } else {
                ranges.push((lo, hi));
                hi = p;
                lo = p;
            }
        }
        ranges.push((lo, hi));
        let mut f = Vec::new();
        f.push(0x02u8); // ACK
        put_varint(&mut f, largest);
        put_varint(&mut f, 0); // ack delay
        put_varint(&mut f, (ranges.len() - 1) as u64);
        put_varint(&mut f, (ranges[0].1 - ranges[0].0) as u64); // first ack range
        let mut prev_lo = ranges[0].0;
        for r in ranges.iter().skip(1) {
            // gap = prev_lo - r.1 - 2
            let gap = prev_lo - r.1 - 2;
            put_varint(&mut f, gap);
            put_varint(&mut f, (r.1 - r.0) as u64);
            prev_lo = r.0;
        }
        self.ack_pending[space] = false;
        Some(f)
    }

    fn decrypt_in(&mut self, space: usize, packet: &[u8], pn_offset: usize) -> Result<Option<(u64, Vec<u8>)>, String> {
        let (pn, plain) = {
            let Some(keys) = self.keys[space].as_ref() else {
                return Ok(None);
            };
            decrypt_packet(keys, packet, pn_offset, self.largest_rx[space])?
        };
        Ok(Some((pn, plain)))
    }

    fn on_datagram(&mut self, data: &[u8]) -> Result<(), String> {
        self.datagrams_rx += 1;
        if self.debug {
            eprintln!("[h3] dgram len={} head={:02x?}", data.len(), &data[..data.len().min(24)]);
        }
        let mut off = 0usize;
        while off < data.len() {
            // RFC 9000 §14.1：携带 Initial 包的数据报末尾的全 0 字节是填充，不是新包
            if off > 0 && data[off] == 0 && data[off..].iter().all(|&b| b == 0) {
                break;
            }
            let first = data[off];
            if first & 0x80 != 0 {
                if off + 7 > data.len() {
                    break;
                }
                let first = data[off];
                let mut p = off + 1;
                let ver = u32::from_be_bytes([data[p], data[p + 1], data[p + 2], data[p + 3]]);
                p += 4;
                if ver == 0 {
                    return Err("QUIC 服务器要求版本协商".into());
                }
                if ver != 1 {
                    return Err(format!("不支持的 QUIC 版本 {ver:#x}"));
                }
                if p >= data.len() {
                    break;
                }
                let dlen = data[p] as usize;
                p += 1;
                if p + dlen > data.len() {
                    break;
                }
                let dcid: Vec<u8> = data[p..p + dlen].to_vec();
                p += dlen;
                if p >= data.len() {
                    break;
                }
                let slen = data[p] as usize;
                p += 1;
                if p + slen > data.len() {
                    break;
                }
                let scid = data[p..p + slen].to_vec();
                p += slen;
                // 服务器在第一个长头包里给出它的源连接 ID，之后的客户端包都以它为 DCID
                if !scid.is_empty() && scid != self.dcid {
                    self.dcid = scid;
                }
                let ptype = (first & 0x30) >> 4;
                if ptype == 3 {
                    return Err("QUIC Retry 暂不支持".into());
                }
                if ptype == 0 {
                    let Some(tlen) = get_varint(data, &mut p) else { break };
                    p += tlen as usize;
                    if p > data.len() {
                        break;
                    }
                }
                let Some(plen) = get_varint(data, &mut p) else { break };
                let plen = plen as usize;
                let pn_off = p;
                let end = p + plen;
                if end > data.len() {
                    break;
                }
                let space = match ptype {
                    0 => Some(0usize),
                    2 => Some(1usize),
                    1 => None, // 0-RTT：没有密钥，跳过
                    _ => None,
                };
                let _ = dcid;
                if let Some(space) = space {
                    self.handle_packet(space, &data[off..end], pn_off - off)?;
                }
                off = end;
            } else {
                let pn_off = off + 1 + self.scid.len();
                if pn_off >= data.len() {
                    break;
                }
                self.handle_packet(2, &data[off..], pn_off - off)?;
                off = data.len();
            }
        }
        Ok(())
    }

    fn handle_packet(&mut self, space: usize, packet: &[u8], pn_offset: usize) -> Result<(), String> {
        if self.keys[space].is_none() {
            return Ok(());
        }
        let dec = match self.decrypt_in(space, packet, pn_offset) {
            Ok(v) => v,
            Err(e) => {
                if self.debug {
                    eprintln!("[h3] decrypt fail space={space} len={} first={:#04x} pn_off={} head={:02x?}", packet.len(), packet[0], pn_offset, &packet[..packet.len().min(24)]);
                }
                return Err(e);
            }
        };
        let Some((pn, plain)) = dec else {
            return Ok(());
        };
        let dup = self.recv_pns[space].contains(&pn);
        self.record_pn(space, pn);
        if self.debug {
            eprintln!("[h3] rx space={space} pn={pn} plain={} dup={dup}", plain.len());
        }
        if dup {
            return Ok(());
        }
        self.handle_frames(space, &plain)?;
        self.pump_tls()?;
        Ok(())
    }

    fn crypto_insert(&mut self, space: usize, off: u64, data: &[u8]) {
        let cur = self.crypto_buf[space].len() as u64;
        if off == cur {
            self.crypto_buf[space].extend_from_slice(data);
            loop {
                let next = self.crypto_buf[space].len() as u64;
                let k = match self.crypto_chunks[space].range(..=next).next() {
                    Some((&k, _)) => k,
                    None => break,
                };
                let v = self.crypto_chunks[space].remove(&k).unwrap();
                let v_end = k + v.len() as u64;
                if v_end > self.crypto_buf[space].len() as u64 {
                    let skip = (self.crypto_buf[space].len() as u64 - k) as usize;
                    self.crypto_buf[space].extend_from_slice(&v[skip..]);
                }
            }
        } else if off > cur {
            self.crypto_chunks[space].entry(off).or_insert_with(|| data.to_vec());
        }
    }

    fn handle_frames(&mut self, space: usize, plain: &[u8]) -> Result<(), String> {
        let mut pos = 0usize;
        let trunc = || "QUIC 帧被截断".to_string();
        while pos < plain.len() {
            let ftype = get_varint(plain, &mut pos).ok_or_else(trunc)?;
            match ftype {
                0x00 | 0x01 => {}
                0x02 | 0x03 => {
                    let _ = get_varint(plain, &mut pos).ok_or_else(trunc)?;
                    let _ = get_varint(plain, &mut pos).ok_or_else(trunc)?;
                    let rc = get_varint(plain, &mut pos).ok_or_else(trunc)?;
                    let _ = get_varint(plain, &mut pos).ok_or_else(trunc)?;
                    for _ in 0..rc {
                        let _ = get_varint(plain, &mut pos).ok_or_else(trunc)?;
                        let _ = get_varint(plain, &mut pos).ok_or_else(trunc)?;
                    }
                    if ftype == 0x03 {
                        for _ in 0..3 {
                            let _ = get_varint(plain, &mut pos).ok_or_else(trunc)?;
                        }
                    }
                }
                0x04 => {
                    let sid = get_varint(plain, &mut pos).ok_or_else(trunc)?;
                    let code = get_varint(plain, &mut pos).ok_or_else(trunc)?;
                    let _ = get_varint(plain, &mut pos).ok_or_else(trunc)?;
                    if sid == self.request_sid {
                        return Err(format!("服务器重置了 HTTP/3 请求流（错误码 {code}）"));
                    }
                }
                0x05 => {
                    let _ = get_varint(plain, &mut pos).ok_or_else(trunc)?;
                    let _ = get_varint(plain, &mut pos).ok_or_else(trunc)?;
                }
                0x06 => {
                    let off = get_varint(plain, &mut pos).ok_or_else(trunc)?;
                    let len = get_varint(plain, &mut pos).ok_or_else(trunc)? as usize;
                    if pos + len > plain.len() {
                        return Err(trunc());
                    }
                    let data = plain[pos..pos + len].to_vec();
                    pos += len;
                    self.crypto_insert(space, off, &data);
                }
                0x07 => {
                    let len = get_varint(plain, &mut pos).ok_or_else(trunc)? as usize;
                    if pos + len > plain.len() {
                        return Err(trunc());
                    }
                    pos += len;
                }
                0x08..=0x0f => {
                    let fin = ftype & 1 != 0;
                    let has_len = ftype & 2 != 0;
                    let has_off = ftype & 4 != 0;
                    let sid = get_varint(plain, &mut pos).ok_or_else(trunc)?;
                    let off = if has_off { get_varint(plain, &mut pos).ok_or_else(trunc)? } else { 0 };
                    let len = if has_len {
                        get_varint(plain, &mut pos).ok_or_else(trunc)? as usize
                    } else {
                        plain.len() - pos
                    };
                    if pos + len > plain.len() {
                        return Err(trunc());
                    }
                    let data = plain[pos..pos + len].to_vec();
                    pos += len;
                    self.stream_insert(sid, off, &data, fin)?;
                }
                0x10 => {
                    let _ = get_varint(plain, &mut pos).ok_or_else(trunc)?;
                }
                0x11 => {
                    let _ = get_varint(plain, &mut pos).ok_or_else(trunc)?;
                    let _ = get_varint(plain, &mut pos).ok_or_else(trunc)?;
                }
                0x12 | 0x13 => {
                    let _ = get_varint(plain, &mut pos).ok_or_else(trunc)?;
                }
                0x14 => {
                    let _ = get_varint(plain, &mut pos).ok_or_else(trunc)?;
                }
                0x15 => {
                    let _ = get_varint(plain, &mut pos).ok_or_else(trunc)?;
                    let _ = get_varint(plain, &mut pos).ok_or_else(trunc)?;
                }
                0x16 | 0x17 => {
                    let _ = get_varint(plain, &mut pos).ok_or_else(trunc)?;
                }
                0x18 => {
                    let _ = get_varint(plain, &mut pos).ok_or_else(trunc)?;
                    let _ = get_varint(plain, &mut pos).ok_or_else(trunc)?;
                    let l = *plain.get(pos).ok_or_else(trunc)? as usize;
                    pos += 1 + l + 16;
                    if pos > plain.len() {
                        return Err(trunc());
                    }
                }
                0x19 => {
                    let _ = get_varint(plain, &mut pos).ok_or_else(trunc)?;
                }
                0x1a => {
                    if pos + 8 > plain.len() {
                        return Err(trunc());
                    }
                    let mut d = [0u8; 8];
                    d.copy_from_slice(&plain[pos..pos + 8]);
                    pos += 8;
                    self.path_resp.push(d);
                }
                0x1b => {
                    if pos + 8 > plain.len() {
                        return Err(trunc());
                    }
                    pos += 8;
                }
                0x1c | 0x1d => {
                    let code = get_varint(plain, &mut pos).ok_or_else(trunc)?;
                    if ftype == 0x1c {
                        let _ = get_varint(plain, &mut pos).ok_or_else(trunc)?;
                    }
                    let rlen = get_varint(plain, &mut pos).ok_or_else(trunc)? as usize;
                    if pos + rlen > plain.len() {
                        return Err(trunc());
                    }
                    let reason = String::from_utf8_lossy(&plain[pos..pos + rlen]).into_owned();
                    return Err(format!("QUIC 连接被服务器关闭（错误码 {code}）：{reason}"));
                }
                0x1e => {}
                0x30 | 0x31 => {
                    let len = if ftype == 0x31 {
                        get_varint(plain, &mut pos).ok_or_else(trunc)? as usize
                    } else {
                        plain.len() - pos
                    };
                    if pos + len > plain.len() {
                        return Err(trunc());
                    }
                    pos += len;
                }
                other => {
                    return Err(format!("不支持的 QUIC 帧类型 {other:#x}"));
                }
            }
        }
        Ok(())
    }

    fn stream_insert(&mut self, sid: u64, off: u64, data: &[u8], fin: bool) -> Result<(), String> {
        self.streams.entry(sid).or_default().insert(off, data, fin);
        if sid == self.request_sid {
            self.parse_response_stream()?;
        } else if sid & 0x03 == 0x02 {
            // 服务器发起的单向流（bidi 流编号低两位为 0/1，单向为 2/3）
        } else {
            self.handle_uni(sid)?;
        }
        Ok(())
    }

    fn handle_uni(&mut self, sid: u64) -> Result<(), String> {
        if !self.uni_kinds.contains_key(&sid) {
            let data = match self.streams.get(&sid) {
                Some(s) => s.data.clone(),
                None => return Ok(()),
            };
            let mut p = 0usize;
            let Some(ty) = get_varint(&data, &mut p) else {
                return Ok(());
            };
            let kind = match ty {
                0x00 => UniKind::Control,
                0x01 => UniKind::Ignore,
                0x02 => UniKind::QpackEnc,
                0x03 => UniKind::QpackDec,
                _ => UniKind::Ignore,
            };
            self.uni_kinds.insert(sid, kind);
            self.uni_cursor.insert(sid, p);
        }
        let kind = *self.uni_kinds.get(&sid).unwrap();
        if kind != UniKind::Control {
            return Ok(());
        }
        loop {
            let mut cursor = *self.uni_cursor.get(&sid).unwrap_or(&0);
            let Some(st) = self.streams.get(&sid) else { break };
            if cursor >= st.data.len() {
                break;
            }
            let mut p = cursor;
            let Some(ftype) = get_varint(&st.data, &mut p) else { break };
            let Some(flen) = get_varint(&st.data, &mut p) else { break };
            let flen = flen as usize;
            if p + flen > st.data.len() {
                break;
            }
            let payload = st.data[p..p + flen].to_vec();
            cursor = p + flen;
            if ftype == 0x04 {
                let mut q = 0usize;
                while q < payload.len() {
                    let Some(id) = get_varint(&payload, &mut q) else { break };
                    let Some(v) = get_varint(&payload, &mut q) else { break };
                    self.server_settings.push((id, v));
                }
                if self.debug {
                    eprintln!("[h3] server SETTINGS {:?}", self.server_settings);
                }
            }
            self.uni_cursor.insert(sid, cursor);
        }
        Ok(())
    }

    fn parse_response_stream(&mut self) -> Result<(), String> {
        loop {
            let (ftype, payload) = {
                let Some(st) = self.streams.get(&self.request_sid) else { break };
                if self.stream0_parsed >= st.data.len() {
                    break;
                }
                let mut p = self.stream0_parsed;
                let Some(ftype) = get_varint(&st.data, &mut p) else { break };
                let Some(flen) = get_varint(&st.data, &mut p) else { break };
                let flen = flen as usize;
                if p + flen > st.data.len() {
                    break;
                }
                let payload = st.data[p..p + flen].to_vec();
                self.stream0_parsed = p + flen;
                (ftype, payload)
            };
            match ftype {
                0x00 => self.resp_body.extend_from_slice(&payload),
                0x01 => {
                    let h = qpack_decode_section(&payload).map_err(|e| format!("HTTP/3 响应头解码失败: {e}"))?;
                    match &self.resp_headers {
                        Some((code, _)) if *code >= 200 => self.trailers.extend(h),
                        _ => {
                            let code = h
                                .iter()
                                .find(|(k, _)| k == ":status")
                                .and_then(|(_, v)| v.trim().parse::<u16>().ok())
                                .ok_or("HTTP/3 响应缺少 :status")?;
                            if code >= 200 {
                                self.resp_headers = Some((code, h));
                            } else if self.debug {
                                eprintln!("[h3] interim response {code}");
                            }
                        }
                    }
                }
                0x03 => {}
                0x04 => return Err("HTTP/3 协议错误：请求流上出现 SETTINGS".into()),
                0x05 => {}
                0x07 => self.goaway = true,
                _ => {}
            }
        }
        Ok(())
    }

    fn send_stream_data(&mut self, sid: u64, data: &[u8], fin: bool) -> Result<(), String> {
        let chunk = 1000usize;
        let mut off = 0usize;
        loop {
            let end = (off + chunk).min(data.len());
            let last = end >= data.len();
            let mut frames = Vec::new();
            if let Some(a) = self.build_ack(2) {
                frames.extend_from_slice(&a);
            }
            // STREAM 帧：带 OFF 位（0x04）才能携带偏移量
            frames.push(0x08 | 0x04 | 0x02 | if fin && last { 0x01 } else { 0x00 });
            put_varint(&mut frames, sid);
            put_varint(&mut frames, off as u64);
            put_varint(&mut frames, (end - off) as u64);
            frames.extend_from_slice(&data[off..end]);
            self.send_packet(2, &frames, 0)?;
            off = end;
            if last {
                break;
            }
        }
        Ok(())
    }

    fn send_h3_request(&mut self, authority: &str) -> Result<(), String> {
        // 控制流（单向流 id 2）：流类型 0x00 + SETTINGS
        let mut ctrl = Vec::new();
        put_varint(&mut ctrl, 0x00);
        let mut settings = Vec::new();
        put_varint(&mut settings, 0x01); // QPACK_MAX_TABLE_CAPACITY
        put_varint(&mut settings, 0); // 不使用动态表
        put_varint(&mut settings, 0x07); // QPACK_BLOCKED_STREAMS
        put_varint(&mut settings, 0);
        put_varint(&mut ctrl, 0x04);
        put_varint(&mut ctrl, settings.len() as u64);
        ctrl.extend_from_slice(&settings);
        let mut frames = Vec::new();
        if let Some(a) = self.build_ack(2) {
            frames.extend_from_slice(&a);
        }
        // STREAM id=2（控制流）：关键单向流不能 FIN（H3_CLOSED_CRITICAL_STREAM）
        frames.push(0x08 | 0x02);
        put_varint(&mut frames, 2);
        put_varint(&mut frames, ctrl.len() as u64);
        frames.extend_from_slice(&ctrl);
        // QPACK encoder (id 6) 与 decoder (id 10) 单向流，只有流类型字节，同样不 FIN
        for (sid, ty) in [(6u64, 0x02u8), (10u64, 0x03u8)] {
            frames.push(0x08 | 0x02);
            put_varint(&mut frames, sid);
            put_varint(&mut frames, 1);
            frames.push(ty);
        }
        let _ = authority;
        self.send_packet(2, &frames, 0)?;
        // 请求流 id 0：HEADERS + 可选 DATA
        let payload = std::mem::take(&mut self.request_stream_payload);
        self.send_stream_data(self.request_sid, &payload, true)?;
        self.request_stream_payload = payload;
        self.request_sent = true;
        Ok(())
    }

    /// 发送所有待发的握手数据 / ACK，握手完成后自动发出 HTTP/3 请求。
    fn service(&mut self, authority: &str) -> Result<(), String> {
        // 先发握手数据（包括客户端的 Handshake Finished），再发 HTTP/3 请求
        for sp in 0..3 {
            if self.keys[sp].is_none() {
                continue;
            }
            let pending = self.crypto_sent[sp] < self.crypto_out[sp].len();
            if pending {
                let from = self.crypto_sent[sp];
                let total = self.crypto_out[sp].len();
                let ack = self.build_ack(sp);
                let data = self.crypto_out[sp][from..(from + 1000).min(total)].to_vec();
                let end = from + data.len();
                let mut frames = Vec::new();
                if let Some(a) = ack {
                    frames.extend_from_slice(&a);
                }
                frames.push(0x06);
                put_varint(&mut frames, from as u64);
                put_varint(&mut frames, data.len() as u64);
                frames.extend_from_slice(&data);
                self.crypto_sent[sp] = end;
                self.send_packet(sp, &frames, if sp == 0 { 1200 } else { 0 })?;
            } else if let Some(a) = self.build_ack(sp) {
                self.send_packet(sp, &a, if sp == 0 { 1200 } else { 0 })?;
            }
        }
        if self.handshake_done && !self.request_sent {
            self.send_h3_request(authority)?;
        }
        if !self.path_resp.is_empty() {
            let items = std::mem::take(&mut self.path_resp);
            let mut frames = Vec::new();
            for d in items {
                frames.push(0x1bu8);
                frames.extend_from_slice(&d);
            }
            if self.keys[2].is_some() {
                self.send_packet(2, &frames, 0)?;
            }
        }
        Ok(())
    }

    fn response_complete(&self) -> bool {
        let complete = self.streams.get(&self.request_sid).map(|s| s.complete()).unwrap_or(false);
        complete && self.resp_headers.is_some()
    }

    fn run(&mut self, authority: &str, timeout: Duration) -> Result<(), String> {
        let start = Instant::now();
        let deadline = start + timeout;
        let mut pto = Duration::from_millis(300);
        let mut pto_at = Instant::now() + pto;
        let mut retries = 0u32;
        self.service(authority)?;
        let mut buf = vec![0u8; 65535];
        loop {
            let now = Instant::now();
            if now >= deadline {
                return Err(format!("HTTP/3 超时（{:?}）", timeout));
            }
            let wait = (deadline - now).min(Duration::from_millis(20));
            let _ = self.sock.set_read_timeout(Some(wait.max(Duration::from_millis(1))));
            match self.sock.recv(&mut buf) {
                Ok(n) => {
                    let data = buf[..n].to_vec();
                    self.on_datagram(&data)?;
                    self.service(authority)?;
                    if self.handshake_done && self.response_complete() {
                        return Ok(());
                    }
                    pto = Duration::from_millis(300);
                    retries = 0;
                    pto_at = Instant::now() + pto;
                }
                Err(e) => {
                    let et = e.kind();
                    if et == std::io::ErrorKind::WouldBlock || et == std::io::ErrorKind::TimedOut || et == std::io::ErrorKind::Interrupted {
                        let now = Instant::now();
                        if now >= pto_at {
                            retries += 1;
                            if retries > 5 {
                                return Err("HTTP/3 无响应（重传 5 次后放弃）".into());
                            }
                            if self.debug {
                                eprintln!("[h3] PTO #{retries} pto={pto:?} hs_done={} sent={}", self.handshake_done, self.request_sent);
                            }
                            if !self.handshake_done {
                                // 重发已产出的握手数据（偏移 0 起）
                                for sp in 0..2 {
                                    if self.keys[sp].is_some() && !self.crypto_out[sp].is_empty() {
                                        let data = self.crypto_out[sp].clone();
                                        let mut off = 0usize;
                                        while off < data.len() {
                                            let end = (off + 1000).min(data.len());
                                            let mut frames = Vec::new();
                                            frames.push(0x06u8);
                                            put_varint(&mut frames, off as u64);
                                            put_varint(&mut frames, (end - off) as u64);
                                            frames.extend_from_slice(&data[off..end]);
                                            self.send_packet(sp, &frames, if sp == 0 { 1200 } else { 0 })?;
                                            off = end;
                                        }
                                    }
                                }
                                self.ack_pending = [false, false, false];
                            } else {
                                let payload = self.request_stream_payload.clone();
                                self.send_stream_data(self.request_sid, &payload, true)?;
                            }
                            pto = (pto * 2).min(Duration::from_secs(3));
                            pto_at = Instant::now() + pto;
                        }
                    } else if et == std::io::ErrorKind::ConnectionRefused {
                        return Err("HTTP/3 UDP 端口不可达（服务器未监听 QUIC）".into());
                    } else {
                        // 例如 ICMP port unreachable 在某些系统上表现为 Other/ConnectionReset
                        return Err(format!("HTTP/3 UDP 接收失败: {e}"));
                    }
                }
            }
        }
    }
}

/// 发起一个 HTTP/3 请求。`headers` 为附加请求头（不含伪头），`body` 可选。
pub fn request(
    host: &str,
    port: u16,
    method: &str,
    scheme: &str,
    authority: &str,
    path: &str,
    headers: &[(String, String)],
    body: Option<&[u8]>,
    timeout: Duration,
) -> Result<H3Response, String> {
    let debug = std::env::var("PRISM_H3_DEBUG").is_ok();
    let t0 = Instant::now();
    let mut c = Conn::new(host, port, debug)?;
    let mut hdrs: Vec<(String, String)> = Vec::new();
    let mut has_ua = false;
    let mut has_accept = false;
    let mut has_ae = false;
    let mut has_ct = false;
    let mut has_cl = false;
    for (k, v) in headers {
        let lk = k.to_ascii_lowercase();
        if lk == "user-agent" { has_ua = true; }
        if lk == "accept" { has_accept = true; }
        if lk == "accept-encoding" { has_ae = true; }
        if lk == "content-type" { has_ct = true; }
        if lk == "content-length" { has_cl = true; }
        if lk == "connection" || lk == "host" || lk == "upgrade" || lk == "keep-alive" || lk == "transfer-encoding" || lk == "proxy-connection" || lk == "te" {
            continue;
        }
        hdrs.push((lk, v.clone()));
    }
    if !has_ua { hdrs.push(("user-agent".into(), "Prism/1.0 (+Onyx; pure-rust engine)".into())); }
    if !has_accept { hdrs.push(("accept".into(), "text/html,application/xhtml+xml,text/plain;q=0.9,*/*;q=0.8".into())); }
    if !has_ae { hdrs.push(("accept-encoding".into(), "gzip".into())); }
    if let Some(b) = body {
        if !has_ct { hdrs.push(("content-type".into(), "application/x-www-form-urlencoded".into())); }
        if !has_cl { hdrs.push(("content-length".into(), b.len().to_string())); }
    }
    let mut qh = Vec::new();
    qh.push(0x00); // Required Insert Count = 0（静态表）
    qh.push(0x00); // Delta Base = 0
    qpack_put_literal(&mut qh, ":method", method);
    qpack_put_literal(&mut qh, ":scheme", scheme);
    qpack_put_literal(&mut qh, ":authority", authority);
    qpack_put_literal(&mut qh, ":path", path);
    for (k, v) in &hdrs {
        qpack_put_literal(&mut qh, k, v);
    }
    let mut payload = Vec::new();
    put_varint(&mut payload, 0x01); // HEADERS
    put_varint(&mut payload, qh.len() as u64);
    payload.extend_from_slice(&qh);
    if let Some(b) = body {
        put_varint(&mut payload, 0x00); // DATA
        put_varint(&mut payload, b.len() as u64);
        payload.extend_from_slice(b);
    }
    c.request_stream_payload = payload;
    c.run(authority, timeout)?;
    let (status, headers) = c.resp_headers.clone().ok_or("HTTP/3 未收到响应头")?;
    let mut out_headers = headers;
    out_headers.extend(c.trailers.clone());
    // 去掉伪头
    let out_headers: Vec<(String, String)> = out_headers
        .into_iter()
        .filter(|(k, _)| !k.starts_with(':'))
        .map(|(k, v)| (k.to_ascii_lowercase(), v))
        .collect();
    if debug {
        eprintln!(
            "[h3] {} {}:{} {} → {} ({} B, {:?}, rx={} tx={})",
            method, host, port, path, status, c.resp_body.len(), t0.elapsed(), c.datagrams_rx, c.datagrams_tx
        );
        let _ = c.goaway;
    }
    Ok(H3Response { status, headers: out_headers, body: c.resp_body.clone(), protocol: "h3" })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn varints_roundtrip() {
        for v in [0u64, 1, 63, 64, 16383, 16384, (1 << 30) - 1, 1 << 30, (1 << 62) - 1] {
            let mut b = Vec::new();
            put_varint(&mut b, v);
            let mut p = 0;
            assert_eq!(get_varint(&b, &mut p), Some(v));
            assert_eq!(p, b.len());
        }
    }

    #[test]
    fn qpack_roundtrip_and_huffman() {
        // 请求头（全字面量）能被自己的解码器读回
        let mut qh = vec![0u8, 0u8];
        qpack_put_literal(&mut qh, ":method", "GET");
        qpack_put_literal(&mut qh, ":path", "/index.html");
        qpack_put_literal(&mut qh, "x-test", "value 123");
        let h = qpack_decode_section(&qh).unwrap();
        assert_eq!(h[0], (":method".into(), "GET".into()));
        assert_eq!(h[1], (":path".into(), "/index.html".into()));
        assert_eq!(h[2], ("x-test".into(), "value 123".into()));

        // RFC 7541 C.4.1: "www.example.com" 的 Huffman 编码
        let enc = [0xf1, 0xe3, 0xc2, 0xe5, 0xf2, 0x3a, 0x6b, 0xa0, 0xab, 0x90, 0xf4, 0xff];
        assert_eq!(huff_decode(&enc).unwrap(), b"www.example.com");

        // 静态表索引：":status 200" 是 25 号
        let idx = QPACK_STATIC.iter().position(|&(n, v)| n == ":status" && v == "200").unwrap() as u64;
        let mut sec = vec![0u8, 0u8];
        qpack_put_int(&mut sec, 6, 0xc0, idx);
        let h = qpack_decode_section(&sec).unwrap();
        assert_eq!(h, vec![(":status".to_string(), "200".to_string())]);

        // 带静态名引用的字面量：:status 404
        let mut sec = vec![0u8, 0u8];
        let st = QPACK_STATIC.iter().position(|&(n, _)| n == ":status").unwrap() as u64;
        qpack_put_int(&mut sec, 4, 0x50, st); // 01 N=0 T=1 NameIndex(4+)
        qpack_put_str(&mut sec, b"404");
        let h = qpack_decode_section(&sec).unwrap();
        assert_eq!(h, vec![(":status".to_string(), "404".to_string())]);
    }

    /// 真起一个 HTTP/3 服务器（aioquic）时的端到端测试：
    /// PRISM_H3_TEST=127.0.0.1:4433 PRISM_CA_FILE=ca.pem cargo test --release http3::tests::live -- --nocapture
    #[test]
    fn live_http3_roundtrip() {
        let Ok(addr) = std::env::var("PRISM_H3_TEST") else {
            eprintln!("skip live_http3_roundtrip: PRISM_H3_TEST not set");
            return;
        };
        let (host, port) = addr.rsplit_once(':').expect("host:port");
        let port: u16 = port.parse().expect("port");
        let auth = addr.clone();
        let to = Duration::from_secs(5);

        // 1) 小响应 + 静态表命名的响应头
        let r = request(host, port, "GET", "https", &auth, "/", &[], None, to).expect("GET /");
        assert_eq!(r.status, 200, "GET / status");
        assert_eq!(String::from_utf8_lossy(&r.body), "hello over http/3 /");
        assert!(r.headers.iter().any(|(k, v)| k == "content-type" && v == "text/plain"), "headers: {:?}", r.headers);

        // 2) 自定义响应头
        let r = request(host, port, "GET", "https", &auth, "/hdr", &[], None, to).expect("GET /hdr");
        assert_eq!(r.status, 200);
        assert_eq!(r.body, b"ok");
        assert!(r.headers.iter().any(|(k, v)| k == "x-the-answer" && v == "42"), "headers: {:?}", r.headers);
        assert!(r.headers.iter().any(|(k, v)| k == "set-cookie" && v == "h3=1; Path=/"), "headers: {:?}", r.headers);

        // 3) 超大响应（64 KiB，多包 + STREAM 分片重组）
        let r = request(host, port, "GET", "https", &auth, "/big", &[], None, to).expect("GET /big");
        assert_eq!(r.status, 200);
        assert_eq!(r.body.len(), 65536, "big body len");
        assert!(r.body.starts_with(b"0123456789abcdef") && r.body.ends_with(b"0123456789abcdef"));

        // 4) POST + 请求体 + 请求头回显
        let r = request(
            host,
            port,
            "POST",
            "https",
            &auth,
            "/echo?x=1",
            &[("content-type".into(), "text/plain".into()), ("x-req".into(), "prism".into())],
            Some(b"hello-body-12345"),
            to,
        )
        .expect("POST /echo");
        assert_eq!(r.status, 200);
        assert_eq!(r.body, b"ECHO:hello-body-12345");
        assert!(r.headers.iter().any(|(k, v)| k == "x-echo-method" && v == "POST"), "headers: {:?}", r.headers);
        assert!(r.headers.iter().any(|(k, v)| k == "x-echo-path" && v == "/echo?x=1"), "headers: {:?}", r.headers);
    }

    /// 经由 net::fetch 的 HTTP/3 集成测试（PRISM_HTTP3=1 强制优先 H3）：
    /// PRISM_H3_TEST=127.0.0.1:4433 PRISM_CA_FILE=ca.pem cargo test --release http3::tests::live_net -- --nocapture
    #[test]
    fn live_net_fetch_http3() {
        let Ok(addr) = std::env::var("PRISM_H3_TEST") else {
            eprintln!("skip live_net_fetch_http3: PRISM_H3_TEST not set");
            return;
        };
        std::env::set_var("PRISM_HTTP3", "1");
        let url = crate::url::Url::parse(&format!("https://{addr}/hdr")).expect("url");
        let r = crate::net::fetch(&url).expect("net::fetch via HTTP/3");
        assert_eq!(r.status, 200);
        assert_eq!(r.body, b"ok");
        assert_eq!(r.header("x-the-answer"), Some("42"), "headers: {:?}", r.headers);
        // alt-svc 缓存表可被解析（这里直接喂一条响应头验证解析不 panic 且可命中）
        std::env::set_var("PRISM_HTTP3", "auto");
        let u2 = crate::url::Url::parse("https://example.invalid/").unwrap();
        crate::net::note_alt_svc_for_test(&u2, &[("alt-svc".into(), "h3=\":8443\"; ma=600".into())]);
        assert_eq!(crate::net::h3_candidate_for_test(&u2), Some(("example.invalid".to_string(), 8443)));
    }

    #[test]
    fn decode_packet_number() {
        assert_eq!(decode_pn(0x10, 2, Some(0x0f)), 0x10);
        assert_eq!(decode_pn(0x00, 2, Some(0xfffe)), 0x10000);
        assert_eq!(decode_pn(0xffff, 2, Some(0x10001)), 0xffff);
    }
}

