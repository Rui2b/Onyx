//! 分发与安装包（全部自己写，没有任何打包工具的 crate）
//!
//! * `gzip`  —— RFC1952：10 字节头 + raw deflate + CRC32 + ISIZE
//! * `tar`   —— ustar 512 字节头 + 数据块
//! * `ar`    —— `!<arch>\n` + 60 字节成员头（Debian 包的外层）
//! * `cpio`  —— odc（`070707`，ASCII 字段）格式，macOS `Payload` 用的是它
//! * `xar`   —— macOS `.pkg` 的外层容器：28 字节头 + zlib(TOC) + heap
//! * `sha1`  —— xar 的 TOC 与归档校验用
//!
//! 之所以自己写：`.deb` / `.pkg` 都是公开格式，逐字节拼出来才能保证「没有第三方
//! 打包器」这条底线。生成器同时在 `--inspect-pkg` 里有一份解析器，做往返自检。

use crate::deflate;

// ---------------------------------------------------------------- gzip

/// gzip（RFC1952）：头 10 字节 + raw deflate + CRC32 + 原始长度
pub fn gzip(data: &[u8]) -> Vec<u8> {
    let mut out = Vec::with_capacity(data.len() / 3 + 64);
    out.extend_from_slice(&[0x1f, 0x8b, 0x08, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x03]);
    out.extend_from_slice(&deflate::deflate(data));
    out.extend_from_slice(&deflate::crc32(data).to_le_bytes());
    out.extend_from_slice(&(data.len() as u32).to_le_bytes());
    out
}

pub fn gunzip(data: &[u8]) -> Result<Vec<u8>, String> {
    if data.len() < 18 || data[0] != 0x1f || data[1] != 0x8b {
        return Err("不是 gzip".into());
    }
    if data[2] != 8 {
        return Err(format!("不支持的 gzip 压缩方法 {}", data[2]));
    }
    let flg = data[3];
    let mut i = 10usize;
    if flg & 0x04 != 0 {
        // FEXTRA
        if i + 2 > data.len() {
            return Err("gzip FEXTRA 截断".into());
        }
        let xlen = u16::from_le_bytes([data[i], data[i + 1]]) as usize;
        i += 2 + xlen;
    }
    for bit in [0x08u8, 0x10] {
        if flg & bit != 0 {
            while i < data.len() && data[i] != 0 {
                i += 1;
            }
            i += 1;
        }
    }
    if flg & 0x02 != 0 {
        i += 2; // FHCRC
    }
    if i >= data.len() {
        return Err("gzip 头截断".into());
    }
    deflate::inflate(&data[i..])
}

// ---------------------------------------------------------------- sha1

pub fn sha1(data: &[u8]) -> [u8; 20] {
    let mut h: [u32; 5] = [0x6745_2301, 0xEFCD_AB89, 0x98BA_DCFE, 0x1032_5476, 0xC3D2_E1F0];
    let bit_len = (data.len() as u64) * 8;
    let mut msg = data.to_vec();
    msg.push(0x80);
    while msg.len() % 64 != 56 {
        msg.push(0);
    }
    msg.extend_from_slice(&bit_len.to_be_bytes());
    for chunk in msg.chunks(64) {
        let mut w = [0u32; 80];
        for (i, w_i) in w.iter_mut().take(16).enumerate() {
            *w_i = u32::from_be_bytes([
                chunk[i * 4],
                chunk[i * 4 + 1],
                chunk[i * 4 + 2],
                chunk[i * 4 + 3],
            ]);
        }
        for i in 16..80 {
            w[i] = (w[i - 3] ^ w[i - 8] ^ w[i - 14] ^ w[i - 16]).rotate_left(1);
        }
        let (mut a, mut b, mut c, mut d, mut e) = (h[0], h[1], h[2], h[3], h[4]);
        for (i, w_i) in w.iter().enumerate() {
            let (f, k) = match i {
                0..=19 => ((b & c) | ((!b) & d), 0x5A82_7999u32),
                20..=39 => (b ^ c ^ d, 0x6ED9_EBA1),
                40..=59 => ((b & c) | (b & d) | (c & d), 0x8F1B_BCDC),
                _ => (b ^ c ^ d, 0xCA62_C1D6),
            };
            let t = a
                .rotate_left(5)
                .wrapping_add(f)
                .wrapping_add(e)
                .wrapping_add(k)
                .wrapping_add(*w_i);
            e = d;
            d = c;
            c = b.rotate_left(30);
            b = a;
            a = t;
        }
        h[0] = h[0].wrapping_add(a);
        h[1] = h[1].wrapping_add(b);
        h[2] = h[2].wrapping_add(c);
        h[3] = h[3].wrapping_add(d);
        h[4] = h[4].wrapping_add(e);
    }
    let mut out = [0u8; 20];
    for (i, v) in h.iter().enumerate() {
        out[i * 4..i * 4 + 4].copy_from_slice(&v.to_be_bytes());
    }
    out
}

pub fn hex(bytes: &[u8]) -> String {
    let mut s = String::with_capacity(bytes.len() * 2);
    for b in bytes {
        s.push_str(&format!("{b:02x}"));
    }
    s
}

// ---------------------------------------------------------------- tar

/// 一个待打包的文件
#[derive(Clone, Debug)]
pub struct File {
    /// 归档内路径（不带前导 `/`）
    pub name: String,
    /// 0644 / 0755 之类
    pub mode: u32,
    pub data: Vec<u8>,
}

impl File {
    pub fn new(name: &str, mode: u32, data: Vec<u8>) -> Self {
        Self { name: name.into(), mode, data }
    }
}

fn tar_header(name: &str, mode: u32, size: usize, mtime: u64) -> [u8; 512] {
    let mut h = [0u8; 512];
    let put = |h: &mut [u8; 512], off: usize, s: &[u8]| h[off..off + s.len()].copy_from_slice(s);
    // 名字超 100 字节时塞进 ustar 的 prefix 字段
    let (prefix, base) = if name.len() > 100 {
        match name[..name.len() - 100].rfind('/') {
            Some(cut) => (&name[..cut], &name[cut + 1..]),
            None => ("", name),
        }
    } else {
        ("", name)
    };
    put(&mut h, 0, base.as_bytes());
    put(&mut h, 100, format!("{mode:07o}\0").as_bytes());
    put(&mut h, 108, b"0000000\0");
    put(&mut h, 116, b"0000000\0");
    put(&mut h, 124, format!("{size:011o}\0").as_bytes());
    put(&mut h, 136, format!("{mtime:011o}\0").as_bytes());
    put(&mut h, 148, b"        "); // 校验和先填空格
    put(&mut h, 156, b"0"); // 普通文件
    put(&mut h, 257, b"ustar\0");
    put(&mut h, 263, b"00");
    put(&mut h, 265, b"root\0");
    put(&mut h, 297, b"root\0");
    if !prefix.is_empty() {
        put(&mut h, 345, prefix.as_bytes());
    }
    let sum: u32 = h.iter().map(|b| *b as u32).sum();
    put(&mut h, 148, format!("{sum:06o}\0 ").as_bytes());
    h
}

/// ustar 归档（未压缩）
pub fn tar(files: &[File], mtime: u64) -> Vec<u8> {
    let mut out = Vec::new();
    for f in files {
        out.extend_from_slice(&tar_header(&f.name, f.mode, f.data.len(), mtime));
        out.extend_from_slice(&f.data);
        let pad = (512 - f.data.len() % 512) % 512;
        out.extend(std::iter::repeat_n(0u8, pad));
    }
    out.extend(std::iter::repeat_n(0u8, 1024)); // 两个全零块结尾
    out
}

// ---------------------------------------------------------------- ar (.deb 外层)

/// System V / BSD 通用的 `ar` 归档：`!<arch>\n` + 若干 60 字节头 + 数据
pub fn ar(members: &[(String, Vec<u8>)]) -> Vec<u8> {
    let mut out = b"!<arch>\n".to_vec();
    for (name, data) in members {
        // BSD/GNU 长名：`#1/<len>` 并把真名放进数据开头
        if name.len() > 15 {
            let real = format!("{name}/");
            let hdr_name = format!("#1/{}", real.len());
            out.extend_from_slice(&ar_header(&hdr_name, real.len() + data.len()));
            out.extend_from_slice(real.as_bytes());
        } else {
            out.extend_from_slice(&ar_header(&format!("{name}/"), data.len()));
        }
        out.extend_from_slice(data);
        if data.len() % 2 == 1 {
            out.push(b'\n');
        }
    }
    out
}

fn ar_header(name: &str, size: usize) -> [u8; 60] {
    let mut h = [b' '; 60];
    let put = |h: &mut [u8; 60], off: usize, s: &str| {
        let b = s.as_bytes();
        h[off..off + b.len()].copy_from_slice(b);
    };
    put(&mut h, 0, name);
    put(&mut h, 16, "0"); // mtime
    put(&mut h, 28, "0"); // uid
    put(&mut h, 34, "0"); // gid
    put(&mut h, 40, "100644");
    put(&mut h, 48, &size.to_string());
    h[58] = b'`';
    h[59] = b'\n';
    h
}

// ---------------------------------------------------------------- cpio (odc)

/// cpio newc（`070701`）归档：macOS Installer 的 `Payload` 认这个格式，外层再 gzip。
pub fn cpio_odc(files: &[File], mtime: u32) -> Vec<u8> {
    // 严格对齐 macOS pkgbuild 产出的 odc（070707）格式：
    //  - 全部字段为八进制 ASCII，头长 76 字节
    //  - 名字含结尾 NUL，并按偶数长度补齐；数据后不补齐
    //  - 必须带文件类型位（目录 040000 / 普通文件 100000），否则 pkgutil 报 bad file format
    //  - 先列目录条目（".", "./usr", ...），再列文件
    //  - 整包末尾补到 512 边界，以 TRAILER!!! 收尾
    fn oct(out: &mut Vec<u8>, v: u64, width: usize) {
        out.extend_from_slice(format!("{:0width$o}", v, width = width).as_bytes());
    }
    fn entry(out: &mut Vec<u8>, name: &str, mode: u32, ino: u64, mtime: u32, data: &[u8]) {
        let mut nm = name.as_bytes().to_vec();
        nm.push(0);
        if nm.len() % 2 == 1 {
            nm.push(0);
        }
        out.extend_from_slice(b"070707");
        oct(out, 0, 6); // dev
        oct(out, ino % 0o1000000, 6);
        oct(out, mode as u64, 6);
        oct(out, 0, 6); // uid
        oct(out, 0, 6); // gid
        oct(out, if mode & 0o40000 != 0 { 3 } else { 1 }, 6); // nlink
        oct(out, 0, 6); // rdev
        oct(out, mtime as u64, 11);
        oct(out, nm.len() as u64, 6);
        oct(out, data.len() as u64, 11);
        out.extend_from_slice(&nm);
        out.extend_from_slice(data);
    }
    // 目录去重：从每个文件路径推出所有父目录
    let mut dirs: Vec<String> = Vec::new();
    for f in files {
        let parts: Vec<&str> = f.name.split('/').collect();
        let mut cur = String::new();
        if !dirs.iter().any(|d| d == ".") {
            dirs.push(".".to_string());
        }
        for (i, seg) in parts.iter().enumerate() {
            if i + 1 == parts.len() {
                break;
            }
            if i > 0 {
                cur.push('/');
            }
            cur.push_str(seg);
            let d = format!("./{}", cur);
            if !dirs.iter().any(|x| *x == d) {
                dirs.push(d);
            }
        }
    }
    dirs.sort_by_key(|d| (d.matches('/').count(), d.clone()));
    let mut out = Vec::new();
    let mut ino = 0u64;
    for d in &dirs {
        ino += 1;
        entry(&mut out, d, 0o040755, ino, mtime, b"");
    }
    for f in files {
        ino += 1;
        let name = format!("./{}", f.name);
        let mode = if f.mode & 0o170000 != 0 { f.mode } else { f.mode | 0o100000 };
        entry(&mut out, &name, mode, ino, mtime, &f.data);
    }
    ino += 1;
    entry(&mut out, "TRAILER!!!", 0, ino, mtime, b"");
    while out.len() % 512 != 0 {
        out.push(0);
    }
    out
}

/// 解析 cpio（newc `070701` 与 odc `070707` 都支持），返回 (名字, 模式, 内容)
pub fn cpio_list(data: &[u8]) -> Result<Vec<(String, u32, Vec<u8>)>, String> {
    let mut out = Vec::new();
    let mut i = 0usize;
    while i + 6 <= data.len() {
        let magic = &data[i..i + 6];
        if magic == b"070701" || magic == b"070702" {
            if i + 110 > data.len() {
                break;
            }
            let f = |k: usize| -> u64 {
                let a = i + 6 + k * 8;
                u64::from_str_radix(std::str::from_utf8(&data[a..a + 8]).unwrap_or("0"), 16)
                    .unwrap_or(0)
            };
            let mode = f(1) as u32;
            let size = f(6) as usize;
            let namesz = f(11) as usize;
            let nstart = i + 110;
            if nstart + namesz > data.len() {
                break;
            }
            let name = String::from_utf8_lossy(&data[nstart..nstart + namesz - 1])
                .trim_end_matches('\0')
                .to_string();
            let mut body = nstart + namesz;
            while body % 4 != 0 {
                body += 1;
            }
            let end = body + size;
            if end > data.len() {
                break;
            }
            if name == "TRAILER!!!" {
                break;
            }
            out.push((name, mode, data[body..end].to_vec()));
            i = end;
            while i % 4 != 0 {
                i += 1;
            }
        } else if magic == b"070707" {
            if i + 76 > data.len() {
                break;
            }
            let num = |a: usize, b: usize| -> u64 {
                std::str::from_utf8(&data[a..b])
                    .ok()
                    .and_then(|s| u64::from_str_radix(s, 8).ok())
                    .unwrap_or(0)
            };
            let mode = num(i + 18, i + 24) as u32;
            let namesz = num(i + 59, i + 65) as usize;
            let size = num(i + 65, i + 76) as usize;
            let nstart = i + 76;
            if nstart + namesz > data.len() {
                break;
            }
            let name = String::from_utf8_lossy(&data[nstart..nstart + namesz - 1])
                .trim_end_matches('\0')
                .to_string();
            let body = nstart + namesz;
            let end = body + size;
            if end > data.len() {
                break;
            }
            if name == "TRAILER!!!" {
                break;
            }
            out.push((name, mode, data[body..end].to_vec()));
            i = end;
        } else {
            return Err(format!("cpio magic 不认识: {:?}", String::from_utf8_lossy(magic)));
        }
    }
    Ok(out)
}

// ---------------------------------------------------------------- xar (.pkg 外层)

fn xml_escape(s: &str) -> String {
    s.replace('&', "&amp;").replace('<', "&lt;").replace('>', "&gt;")
}

/// 生成 macOS flat package（`.pkg`）：xar 容器 + zlib(TOC) + 载荷
///
/// 目录结构：`Distribution`（安装器脚本 XML）、`PackageInfo`、`Payload`（cpio.gz）。
/// 注意：macOS 的 `Installer.app` 还会读 `Bom`（Apple 私有的二进制索引格式），这里
/// 不生成 BOM —— `pkgutil --expand` / `xar -tf` 能完整展开与校验，真机安装需要
/// macOS 侧补 BOM。这一点写在 README 里，不装作能装。
pub fn xar(files: &[(String, Vec<u8>)]) -> Vec<u8> {
    // heap 布局：[TOC 校验和 20 字节] + 各文件数据（全局平铺，offset 连续）
    let mut heap: Vec<u8> = Vec::new();
    // name, off, 存放长度, 原始长度, 是否压缩, archived sha1, extracted sha1
    let mut entries: Vec<(String, usize, usize, usize, bool, String, String)> = Vec::new();
    for (name, data) in files {
        // 全部原样存放：Payload 自身已是 gzip(cpio)，Distribution/PackageInfo 是纯 XML，Bom 是二进制
        let off = heap.len();
        heap.extend_from_slice(data);
        entries.push((
            name.clone(),
            off,
            data.len(),
            data.len(),
            true,
            hex(&sha1(data)),
            hex(&sha1(data)),
        ));
    }

    let mut toc = String::new();
    toc.push_str("<?xml version=\"1.0\" encoding=\"UTF-8\"?>\n<xar>\n <toc>\n");
    toc.push_str("  <creation-time>2026-01-01T00:00:00</creation-time>\n");
    toc.push_str("  <checksum style=\"sha1\">\n   <offset>0</offset>\n   <size>20</size>\n  </checksum>\n");

    let mut next_id = 1;
    // 先输出顶层文件（不含 '/'），再把 "a/b" 归到目录 a 下
    let tops: Vec<&(String, usize, usize, usize, bool, String, String)> =
        entries.iter().filter(|e| !e.0.contains('/')).collect();
    for (name, off, clen, raw_len, _raw, asha, esha) in tops {
        toc.push_str(&format!("  <file id=\"{next_id}\">\n   <data>\n"));
        toc.push_str(&format!(
            "    <length>{raw_len}</length>\n    <offset>{}</offset>\n    <size>{clen}</size>\n",
            off + 20
        ));
        toc.push_str(&format!(
            "    <extracted-checksum style=\"sha1\">{esha}</extracted-checksum>\n    <archived-checksum style=\"sha1\">{asha}</archived-checksum>\n   </data>\n"
        ));
        toc.push_str("   <mode>0644</mode>\n   <uid>0</uid>\n   <gid>0</gid>\n   <mtime>2026-01-01T00:00:00Z</mtime>\n   <type>file</type>\n");
        toc.push_str(&format!("   <name>{}</name>\n  </file>\n", xml_escape(name)));
        next_id += 1;
    }
    // 目录：按第一段名字分组，目录条目里嵌套子条目（xar 的层级就是 XML 嵌套）
    let mut dirs: Vec<String> = Vec::new();
    for e in entries.iter() {
        if let Some((d, _)) = e.0.split_once('/') {
            if !dirs.iter().any(|x| x == d) {
                dirs.push(d.to_string());
            }
        }
    }
    for d in dirs {
        toc.push_str(&format!("  <file id=\"{next_id}\">\n   <mode>0755</mode>\n   <uid>0</uid>\n   <gid>0</gid>\n   <mtime>2026-01-01T00:00:00Z</mtime>\n   <type>directory</type>\n   <name>{}</name>\n", xml_escape(&d)));
        next_id += 1;
        for (name, off, clen, raw_len, _raw, asha, esha) in entries.iter() {
            let (dn, leaf) = match name.split_once('/') {
                Some(v) => v,
                None => continue,
            };
            if dn != d {
                continue;
            }
            toc.push_str(&format!("   <file id=\"{next_id}\">\n    <data>\n"));
            toc.push_str(&format!(
                "     <length>{raw_len}</length>\n     <offset>{}</offset>\n     <size>{clen}</size>\n",
                off + 20
            ));
            toc.push_str(&format!(
                "     <extracted-checksum style=\"sha1\">{esha}</extracted-checksum>\n     <archived-checksum style=\"sha1\">{asha}</archived-checksum>\n    </data>\n"
            ));
            toc.push_str("    <mode>0644</mode>\n    <uid>0</uid>\n    <gid>0</gid>\n    <mtime>2026-01-01T00:00:00Z</mtime>\n    <type>file</type>\n");
            toc.push_str(&format!("    <name>{}</name>\n   </file>\n", xml_escape(leaf)));
            next_id += 1;
        }
        toc.push_str("  </file>\n");
    }
    toc.push_str(" </toc>\n</xar>\n");
    let toc_bytes = toc.into_bytes();
    let toc_comp = deflate::zlib_compress(&toc_bytes);
    let mut final_heap = Vec::with_capacity(heap.len() + 20);
    // 校验块是「压缩后的 TOC」的 sha1（对着 macOS 自带 xar 生成的包核实过）
    final_heap.extend_from_slice(&sha1(&toc_comp));
    final_heap.extend_from_slice(&heap);
    let mut out = Vec::with_capacity(28 + toc_comp.len() + final_heap.len());
    out.extend_from_slice(b"xar!");
    out.extend_from_slice(&28u16.to_be_bytes());
    out.extend_from_slice(&1u16.to_be_bytes());
    out.extend_from_slice(&(toc_comp.len() as u64).to_be_bytes());
    out.extend_from_slice(&(toc_bytes.len() as u64).to_be_bytes());
    out.extend_from_slice(&1u32.to_be_bytes());
    out.extend_from_slice(&toc_comp);
    out.extend_from_slice(&final_heap);
    out
}

/// 读回 xar：返回 (文件列表, TOC XML)。用于 `--inspect-pkg` 的往返自检。
pub fn xar_list(data: &[u8]) -> Result<(Vec<(String, Vec<u8>)>, String), String> {
    if data.len() < 28 || &data[..4] != b"xar!" {
        return Err("不是 xar".into());
    }
    let hsz = u16::from_be_bytes([data[4], data[5]]) as usize;
    let ver = u16::from_be_bytes([data[6], data[7]]);
    if ver != 1 {
        return Err(format!("xar 版本 {ver}"));
    }
    let toc_len = u64::from_be_bytes(data[8..16].try_into().unwrap()) as usize;
    let heap_off = hsz + toc_len;
    let toc = deflate::zlib_decompress(&data[hsz..heap_off]).map_err(|e| format!("TOC: {e}"))?;
    let xml = String::from_utf8_lossy(&toc).to_string();
    let mut files = Vec::new();
    // TOC 里的层级是 XML 嵌套：目录条目包着子条目。按 `<file id=` 的出现位置切片，
    // 每个切片只处理自己这一段，目录段（没有 <data>）自然被跳过。
    let marks: Vec<usize> = xml.match_indices("<file id=").map(|(i, _)| i).collect();
    let mut cur_dir = String::new();
    for (k, &pos) in marks.iter().enumerate() {
        let seg_end = marks.get(k + 1).copied().unwrap_or(xml.len());
        let seg = &xml[pos..seg_end];
        // 深度：该条目之前未闭合的 <file> 个数
        let before = &xml[..pos];
        let depth = before.matches("<file ").count() as i64 - before.matches("</file>").count() as i64;
        if !seg.contains("<data>") {
            if depth <= 0 {
                cur_dir = field(seg, "name").unwrap_or_default();
            }
            continue;
        }
        if depth <= 0 {
            cur_dir.clear();
        }
        let leaf = field(seg, "name").unwrap_or_default();
        let name = if !cur_dir.is_empty() { format!("{cur_dir}/{leaf}") } else { leaf };
        let off: usize = field(seg, "offset").and_then(|s| s.parse().ok()).unwrap_or(0);
        let size: usize = field(seg, "size").and_then(|s| s.parse().ok()).unwrap_or(0);
        let start = heap_off + off;
        let end = (start + size).min(data.len());
        if start > data.len() {
            return Err("heap 越界".into());
        }
        let raw = if seg.contains("<encoding") {
            gunzip(&data[start..end]).map_err(|e| format!("{name}: {e}"))?
        } else {
            data[start..end].to_vec()
        };
        files.push((name, raw));
    }
    Ok((files, xml))
}

fn field(xml: &str, tag: &str) -> Option<String> {
    let open = format!("<{tag}");
    let p = xml.find(&open)?;
    let after = &xml[p..];
    let gt = after.find('>')?;
    let close = after.find(&format!("</{tag}>"))?;
    Some(after[gt + 1..close].trim().to_string())
}

// ---------------------------------------------------------------- P6：从安装包反向取出二进制（自更新用）

fn ar_members(data: &[u8]) -> Result<Vec<(String, Vec<u8>)>, String> {
    if !data.starts_with(b"!<arch>\n") {
        return Err("不是 ar 归档".into());
    }
    let mut out = Vec::new();
    let mut i = 8usize;
    while i + 60 <= data.len() {
        let hdr = &data[i..i + 60];
        if &hdr[58..60] != b"`\n" {
            return Err("ar 成员头损坏".into());
        }
        let raw_name = String::from_utf8_lossy(&hdr[0..16]).trim().to_string();
        let size: usize = String::from_utf8_lossy(&hdr[48..58]).trim().parse().map_err(|_| "ar 成员大小非法".to_string())?;
        let body_start = i + 60;
        let body_end = body_start.checked_add(size).ok_or("ar 大小溢出")?;
        if body_end > data.len() {
            return Err("ar 成员越界".into());
        }
        let (name, body) = if let Some(len_s) = raw_name.strip_prefix("#1/") {
            let len: usize = len_s.parse().unwrap_or(0);
            if len > size {
                return Err("ar 长名越界".into());
            }
            let n = String::from_utf8_lossy(&data[body_start..body_start + len]).trim_end_matches('\0').to_string();
            (n, data[body_start + len..body_end].to_vec())
        } else {
            (raw_name.trim_end_matches('/').to_string(), data[body_start..body_end].to_vec())
        };
        out.push((name, body));
        i = body_end + (size % 2);
    }
    Ok(out)
}

/// 读 ustar tar（文件名 / 大小 / 内容）；只做读取，不校验 checksum。
fn tar_list(data: &[u8]) -> Result<Vec<(String, Vec<u8>)>, String> {
    let mut out = Vec::new();
    let mut i = 0usize;
    while i + 512 <= data.len() {
        let h = &data[i..i + 512];
        if h.iter().all(|&b| b == 0) {
            break;
        }
        let cstr = |a: usize, b: usize| -> String {
            let s = &h[a..b];
            let end = s.iter().position(|&c| c == 0).unwrap_or(s.len());
            String::from_utf8_lossy(&s[..end]).to_string()
        };
        let name = cstr(0, 100);
        let size = usize::from_str_radix(cstr(124, 136).trim(), 8).unwrap_or(0);
        let prefix = cstr(345, 500);
        let full = if prefix.is_empty() { name } else { format!("{prefix}/{name}") };
        let body_start = i + 512;
        let body_end = body_start + size;
        if body_end > data.len() {
            return Err("tar 条目越界".into());
        }
        let ty = h[156];
        if ty == b'0' || ty == 0 {
            out.push((full, data[body_start..body_end].to_vec()));
        }
        i = body_start + ((size + 511) / 512) * 512;
    }
    Ok(out)
}

/// 从 macOS `.pkg` 里取出 `usr/local/bin/prism` 二进制。
pub fn extract_binary_from_pkg(data: &[u8]) -> Result<Vec<u8>, String> {
    let (files, _) = xar_list(data)?;
    let payload = files
        .iter()
        .find(|(n, _)| n.ends_with("Payload"))
        .ok_or_else(|| "pkg 内缺少 Payload".to_string())?
        .1
        .clone();
    let raw = gunzip(&payload)?;
    let entries = cpio_list(&raw)?;
    for (name, _mode, body) in entries {
        let n = name.trim_start_matches("./");
        if n == "usr/local/bin/prism" || n == "usr/bin/prism" || n == "bin/prism" {
            return Ok(body);
        }
    }
    Err("pkg 的 Payload 里没有 usr/local/bin/prism".into())
}

/// 从 Debian `.deb`（ar + data.tar.gz）里取出 `/usr/bin/prism` 二进制。
pub fn extract_binary_from_deb(data: &[u8]) -> Result<Vec<u8>, String> {
    let members = ar_members(data)?;
    let (name, raw) = members
        .iter()
        .find(|(n, _)| n.starts_with("data.tar"))
        .ok_or_else(|| "deb 内缺少 data.tar*".to_string())?;
    let tar_bytes = if name.ends_with(".gz") || !name.ends_with(".tar") {
        gunzip(raw)?
    } else {
        raw.clone()
    };
    for (path, body) in tar_list(&tar_bytes)? {
        let n = path.trim_start_matches("./");
        if n == "usr/bin/prism" || n == "usr/local/bin/prism" {
            return Ok(body);
        }
    }
    Err("deb 的 data.tar 里没有 usr/bin/prism".into())
}

// ---------------------------------------------------------------- 上层：三种分发

pub const APP_ID: &str = "prism";
pub const VERSION: &str = "1.0";

/// `install.sh`：把二进制与桌面项装到 `$PREFIX`，`--uninstall` 反装
pub fn install_script(prefix: &str) -> String {
    format!(
        r##"#!/bin/sh
# Prism / Onyx 安装脚本（由引擎自己生成，无第三方打包器参与）
set -eu
PREFIX="${{PREFIX:-{prefix}}}"
BIN="$PREFIX/bin/prism"
APPS="$PREFIX/share/applications"
ICONS="$PREFIX/share/icons/hicolor/128x128/apps"
DOCS="$PREFIX/share/doc/prism"

if [ "${{1:-}}" = "--uninstall" ]; then
  rm -f "$BIN" "$APPS/prism.desktop" "$ICONS/prism.png"
  rm -rf "$DOCS"
  echo "已卸载 Prism（$PREFIX）"
  exit 0
fi

here=$(cd "$(dirname "$0")" && pwd)
bin="$here/prism"
[ -f "$bin" ] || bin="$here/usr/bin/prism"
[ -f "$bin" ] || {{ echo "找不到 prism 二进制" >&2; exit 1; }}

mkdir -p "$PREFIX/bin" "$APPS" "$ICONS" "$DOCS"
install -m 0755 "$bin" "$BIN"
[ -f "$here/prism.desktop" ] && install -m 0644 "$here/prism.desktop" "$APPS/prism.desktop"
[ -f "$here/prism.png" ] && install -m 0644 "$here/prism.png" "$ICONS/prism.png"
[ -f "$here/README.md" ] && install -m 0644 "$here/README.md" "$DOCS/README.md"
command -v update-desktop-database >/dev/null 2>&1 && update-desktop-database "$APPS" || true
echo "已安装：$BIN"
echo "用法：prism <网址或本地 HTML> [--gui]"
"##
    )
}

/// `.desktop` 桌面项
pub fn desktop_entry() -> String {
    "[Desktop Entry]\nType=Application\nName=Prism\nGenericName=Web Browser\nComment=自研内核（Onyx）浏览器\nExec=prism %u\nIcon=prism\nTerminal=false\nCategories=Network;WebBrowser;\nMimeType=text/html;x-scheme-handler/http;x-scheme-handler/https;\nStartupNotify=true\n".to_string()
}

/// 128×128 PNG 图标（打包、桌面项与文档用）。
pub fn icon_png() -> Vec<u8> {
    icon_png_sized(128)
}

/// 任意尺寸的 Prism 图标：直接按官方 `Prism.svg`（34×34 viewBox）的描边几何
/// 做距离场采样与超采样抗锯齿；透明底、深色线条，与 SVG 源保持一致。
pub fn icon_png_sized(size: usize) -> Vec<u8> {
    use crate::png::Bitmap;
    const SCALE: f32 = 128.0 / 34.0;
    let seg_dist = |px: f32, py: f32, ax: f32, ay: f32, bx: f32, by: f32| -> f32 {
        let vx = bx - ax;
        let vy = by - ay;
        let wx = px - ax;
        let wy = py - ay;
        let len2 = vx * vx + vy * vy;
        let t = if len2 > 0.0 { ((wx * vx + wy * vy) / len2).clamp(0.0, 1.0) } else { 0.0 };
        let dx = wx - t * vx;
        let dy = wy - t * vy;
        (dx * dx + dy * dy).sqrt()
    };
    // viewBox 坐标系里、translate(0.2 2) 之后的线段：(ax, ay, bx, by, stroke-width)
    let strokes: [(f32, f32, f32, f32, f32); 7] = [
        (13.5, 4.5, 24.5, 25.5, 2.5),
        (24.5, 25.5, 2.5, 25.5, 2.5),
        (2.5, 25.5, 13.5, 4.5, 2.5),
        (0.8, 20.0, 8.2, 20.0, 2.1),
        (20.2, 20.0, 32.8, 13.5, 2.1),
        (20.2, 20.0, 32.8, 20.0, 2.1),
        (20.2, 20.0, 32.8, 26.5, 2.1),
    ];
    let sample = |fx: f32, fy: f32| -> bool {
        // fx/fy 为 128×128 画布坐标，换回 viewBox 坐标（减去 g transform）
        let x = fx / SCALE - 0.2;
        let y = fy / SCALE - 2.0;
        strokes
            .iter()
            .any(|&(ax, ay, bx, by, w)| seg_dist(x, y, ax, ay, bx, by) <= w * 0.5)
    };
    let ss: usize = if size < 64 { 3 } else { 2 };
    let k = 128.0f32 / size as f32;
    let mut img = Bitmap::new(size, size, [10, 10, 10, 0]);
    for y in 0..size {
        for x in 0..size {
            let mut hit = 0u32;
            for sy in 0..ss {
                for sx in 0..ss {
                    let fx = (x as f32 + (sx as f32 + 0.5) / ss as f32) * k;
                    let fy = (y as f32 + (sy as f32 + 0.5) / ss as f32) * k;
                    if sample(fx, fy) {
                        hit += 1;
                    }
                }
            }
            let o = (y * size + x) * 4;
            img.data[o] = 10;
            img.data[o + 1] = 10;
            img.data[o + 2] = 10;
            img.data[o + 3] = if hit == 0 { 0 } else { (255 * hit / (ss * ss) as u32) as u8 };
        }
    }
    crate::png::encode(&img)
}

/// `.icns`（Finder/Dock 用的图标容器，自己按苹果的布局手写）：
/// 8 字节头 `icns` + 总长（大端），之后每项 = 4 字节类型 + 4 字节大端长度（含 8 字节头）+ PNG 数据。
/// 放 16/32/128/256/512 五个尺寸，Retina 下 Dock 用 256 那档。
pub fn icon_icns() -> Vec<u8> {
    let entries: [(&[u8; 4], usize); 5] = [
        (b"icp4", 16),
        (b"icp5", 32),
        (b"ic07", 128),
        (b"ic08", 256),
        (b"ic09", 512),
    ];
    let mut body = Vec::new();
    for (tag, sz) in entries {
        let png = icon_png_sized(sz);
        body.extend_from_slice(tag);
        body.extend_from_slice(&((png.len() + 8) as u32).to_be_bytes());
        body.extend_from_slice(&png);
    }
    let mut out = Vec::with_capacity(8 + body.len());
    out.extend_from_slice(b"icns");
    out.extend_from_slice(&((8 + body.len()) as u32).to_be_bytes());
    out.extend_from_slice(&body);
    out
}


/// Windows `.ico`：每个条目直接塞 PNG（Vista 起支持），透明底新 Prism 图标。
pub fn icon_ico() -> Vec<u8> {
    let sizes = [16usize, 32, 48, 64, 128, 256];
    let pngs: Vec<Vec<u8>> = sizes.iter().map(|&s| icon_png_sized(s)).collect();
    let mut out = Vec::new();
    out.extend_from_slice(&0u16.to_le_bytes()); // reserved
    out.extend_from_slice(&1u16.to_le_bytes()); // type 1 = icon
    out.extend_from_slice(&(sizes.len() as u16).to_le_bytes());
    let mut offset = 6 + 16 * sizes.len();
    for (i, &sz) in sizes.iter().enumerate() {
        let png = &pngs[i];
        out.push(if sz >= 256 { 0 } else { sz as u8 });
        out.push(if sz >= 256 { 0 } else { sz as u8 });
        out.push(0); // palette
        out.push(0); // reserved
        out.extend_from_slice(&1u16.to_le_bytes()); // planes
        out.extend_from_slice(&32u16.to_le_bytes()); // bpp
        out.extend_from_slice(&(png.len() as u32).to_le_bytes());
        out.extend_from_slice(&(offset as u32).to_le_bytes());
        offset += png.len();
    }
    for png in pngs {
        out.extend_from_slice(&png);
    }
    out
}

fn zip_push16(v: &mut Vec<u8>, x: u16) {
    v.extend_from_slice(&x.to_le_bytes());
}
fn zip_push32(v: &mut Vec<u8>, x: u32) {
    v.extend_from_slice(&x.to_le_bytes());
}

/// 纯手写 ZIP（单盘、无加密；UTF-8 文件名；deflate 比原文件小就用 method 8，否则 store）
fn zip_files(files: &[(String, Vec<u8>)]) -> Vec<u8> {
    const DOS_DATE: u16 = ((2027 - 1980) << 9) | (1 << 5) | 1;
    let mut out: Vec<u8> = Vec::new();
    let mut central: Vec<u8> = Vec::new();
    for (name, data) in files {
        let name_b = name.as_bytes();
        let crc = crate::deflate::crc32(data);
        let comp = crate::deflate::deflate(data);
        let (method, body): (u16, &[u8]) = if comp.len() < data.len() { (8, &comp) } else { (0, data) };
        let offset = out.len() as u32;
        zip_push32(&mut out, 0x0403_4b50);
        zip_push16(&mut out, 20);
        zip_push16(&mut out, 0x0800);
        zip_push16(&mut out, method);
        zip_push16(&mut out, 0);
        zip_push16(&mut out, DOS_DATE);
        zip_push32(&mut out, crc);
        zip_push32(&mut out, body.len() as u32);
        zip_push32(&mut out, data.len() as u32);
        zip_push16(&mut out, name_b.len() as u16);
        zip_push16(&mut out, 0);
        out.extend_from_slice(name_b);
        out.extend_from_slice(body);

        zip_push32(&mut central, 0x0201_4b50);
        zip_push16(&mut central, 20);
        zip_push16(&mut central, 20);
        zip_push16(&mut central, 0x0800);
        zip_push16(&mut central, method);
        zip_push16(&mut central, 0);
        zip_push16(&mut central, DOS_DATE);
        zip_push32(&mut central, crc);
        zip_push32(&mut central, body.len() as u32);
        zip_push32(&mut central, data.len() as u32);
        zip_push16(&mut central, name_b.len() as u16);
        zip_push16(&mut central, 0);
        zip_push16(&mut central, 0);
        zip_push16(&mut central, 0);
        zip_push16(&mut central, 0);
        zip_push32(&mut central, 0);
        zip_push32(&mut central, offset);
        central.extend_from_slice(name_b);
    }
    let cd_offset = out.len() as u32;
    out.extend_from_slice(&central);
    zip_push32(&mut out, 0x0605_4b50);
    zip_push16(&mut out, 0);
    zip_push16(&mut out, 0);
    zip_push16(&mut out, files.len() as u16);
    zip_push16(&mut out, files.len() as u16);
    zip_push32(&mut out, central.len() as u32);
    zip_push32(&mut out, cd_offset);
    zip_push16(&mut out, 0);
    out
}

/// Windows 便携包：prism.exe + 图标 + README + 安装/卸载批处理，解压即用。
pub fn build_win_zip(binary: &[u8], version: &str, arch: &str, readme: &str) -> Vec<u8> {
    let readme_win = format!(
        "Prism {version} for Windows ({arch})\r\n\
\r\n\
解压后双击 prism.exe 即可启动浏览器，不需要额外的运行库。\r\n\
也可以运行 install.bat 安装到当前用户目录并在开始菜单创建快捷方式，\r\n\
卸载运行 uninstall.bat。\r\n\
\r\n\
快捷键：Ctrl+L 地址栏，Ctrl+T 新标签，Ctrl+W 关闭标签，Ctrl+Tab 切换，\r\n\
Ctrl+1..9 直达标签，Alt+← 后退，Alt+→ 前进，Ctrl+D 书签，Ctrl+S 保存页面，\r\n\
Ctrl+J 下载列表，Esc 退出。\r\n\
\r\n\
命令行：prism.exe <网址或本地 HTML> --gui   打开窗口\r\n\
        prism.exe <网址或本地 HTML> --out shot.png   无窗口渲染截图\r\n"
    );
    let install_bat = "@echo off\r\nsetlocal\r\nset \"DEST=%LOCALAPPDATA%\\Programs\\Prism\"\r\nif not exist \"%DEST%\" mkdir \"%DEST%\"\r\ncopy /Y \"%~dp0prism.exe\" \"%DEST%\\prism.exe\" >nul\r\ncopy /Y \"%~dp0prism.ico\" \"%DEST%\\prism.ico\" >nul\r\npowershell -NoProfile -Command \"$s=(New-Object -ComObject WScript.Shell).CreateShortcut([Environment]::GetFolderPath('Programs')+'\\Prism.lnk'); $s.TargetPath='%DEST%\\prism.exe'; $s.WorkingDirectory='%DEST%'; $s.IconLocation='%DEST%\\prism.exe,0'; $s.Save()\"\r\necho Prism installed to %DEST%\r\npause\r\n";
    let uninstall_bat = "@echo off\r\nsetlocal\r\nset \"DEST=%LOCALAPPDATA%\\Programs\\Prism\"\r\ndel /Q \"%APPDATA%\\Microsoft\\Windows\\Start Menu\\Programs\\Prism.lnk\" >nul 2>&1\r\nif exist \"%DEST%\" rmdir /S /Q \"%DEST%\"\r\necho Prism removed.\r\npause\r\n";
    let files = vec![
        ("Prism/prism.exe".to_string(), binary.to_vec()),
        ("Prism/prism.ico".to_string(), icon_ico()),
        ("Prism/README.md".to_string(), readme.as_bytes().to_vec()),
        ("Prism/README-Windows.txt".to_string(), readme_win.into_bytes()),
        ("Prism/install.bat".to_string(), install_bat.as_bytes().to_vec()),
        ("Prism/uninstall.bat".to_string(), uninstall_bat.as_bytes().to_vec()),
    ];
    zip_files(&files)
}

/// 当前主机的 Debian 架构名
pub fn host_deb_arch() -> &'static str {
    match std::env::consts::ARCH {
        "x86_64" => "amd64",
        "aarch64" => "arm64",
        "x86" => "i386",
        "arm" => "armhf",
        other => other,
    }
}

/// 构建 `.deb`：`!<arch>` 里三个成员 —— debian-binary、control.tar.gz、data.tar.gz
pub fn build_deb(binary: &[u8], version: &str) -> Vec<u8> {
    build_deb_arch(binary, version, host_deb_arch())
}

pub fn build_deb_arch(binary: &[u8], version: &str, arch: &str) -> Vec<u8> {
    let desktop = desktop_entry();
    let icon = icon_png();
    // amd64 包是动态链接 glibc 的版本；arm64 包是静态 musl，只运行期 dlopen libX11
    let deps = if arch == "amd64" { "libc6 (>= 2.31), libx11-6" } else { "libx11-6" };
    let mut control_files = vec![File::new(
        "control",
        0o644,
        format!(
            "Package: prism\nVersion: {version}\nSection: web\nPriority: optional\nArchitecture: {arch}\nMaintainer: Onyx Engine <noreply@example.com>\nInstalled-Size: {}\nDepends: {deps}\nDescription: Prism —— 自研内核（Onyx）浏览器\n 全部用 Rust 从零写的浏览器：自己的 HTTP、HTML、CSS、布局、字体、\n 图片编解码、JS 引擎与 X11/Win32 窗口，唯一第三方是 TLS。\n"
                , binary.len() / 1024
        )
        .into_bytes(),
    )];
    let mut data_files = vec![
        File::new("usr/bin/prism", 0o755, binary.to_vec()),
        File::new("usr/share/applications/prism.desktop", 0o644, desktop.into_bytes()),
        File::new("usr/share/icons/hicolor/128x128/apps/prism.png", 0o644, icon),
    ];
    let md5_like = format!("{}  usr/bin/prism\n", hex(&sha1(binary)));
    control_files.push(File::new("md5sums", 0o644, md5_like.into_bytes()));
    let mtime = 1767225600u64; // 2026-01-01
    let control_tar = tar(&control_files, mtime);
    let data_tar = tar(&data_files, mtime);
    data_files.clear();
    ar(&[
        ("debian-binary".to_string(), b"2.0\n".to_vec()),
        ("control.tar.gz".to_string(), gzip(&control_tar)),
        ("data.tar.gz".to_string(), gzip(&data_tar)),
    ])
}

/// 构建 `.pkg`：xar{ Distribution, PackageInfo, Payload(cpio.gz) }
pub fn build_pkg(binary: &[u8], version: &str, bom: Option<&[u8]>) -> Vec<u8> {
    let payload_files = vec![
        File::new("usr/local/bin/prism", 0o755, binary.to_vec()),
        File::new("usr/local/share/applications/prism.desktop", 0o644, desktop_entry().into_bytes()),
    ];
    // xar 条目原样存放，Payload 直接给 cpio（newc）本体
    let payload = gzip(&cpio_odc(&payload_files, 1767225600));
    let dist = format!(
        r#"<?xml version="1.0" encoding="utf-8"?>
<installer-gui-script minSpecVersion="2">
  <title>Prism {version}</title>
  <organization>com.onyx.prism</organization>
  <domains enable_localSystem="true"/>
  <options customize="never" require-scripts="false" rootVolumeOnly="true"/>
  <choices-outline><line choice="default"><line choice="prism"/></line></choices-outline>
  <choice id="default"/>
  <choice id="prism" visible="false"><pkg-ref id="com.onyx.prism"/></choice>
  <pkg-ref id="com.onyx.prism" version="{version}" onConclusion="none">#prism.pkg</pkg-ref>
</installer-gui-script>
"#
    );
    let pkginfo = format!(
        "<?xml version=\"1.0\" encoding=\"utf-8\"?>\n<pkg-info format-version=\"2\" identifier=\"com.onyx.prism\" version=\"{version}\" install-location=\"/\" auth=\"root\">\n  <payload numberOfFiles=\"{}\" installKBytes=\"{}\"/>\n  <bundle-version/>\n</pkg-info>\n",
        2,
        binary.len() / 1024 + 1
    );
    let mut entries = vec![
        ("Distribution".to_string(), dist.into_bytes()),
        ("prism.pkg/PackageInfo".to_string(), pkginfo.into_bytes()),
        ("prism.pkg/Payload".to_string(), payload),
    ];
    // Bom 是 macOS Installer 用来核对文件清单的二进制索引。它没有公开规范，
    // 由 macOS 自带的 mkbom(8) 生成后通过 --bom 传入；没有 Bom 的包只能被
    // pkgutil --expand 展开，不能在 Installer 里安装。
    if let Some(b) = bom {
        entries.push(("prism.pkg/Bom".to_string(), b.to_vec()));
    }
    xar(&entries)
}

/// 供 `--make-pkg` 自动生成 Bom 用：把 payload 里的文件原样落盘到一个临时根目录，
/// 让 macOS 的 `mkbom <root> <bom>` 能按同样的大小/权限/路径生成文件索引
pub fn write_payload_root(root: &std::path::Path, binary: &[u8]) -> std::io::Result<()> {
    #[cfg(unix)]
    use std::os::unix::fs::PermissionsExt;
    let bin = root.join("usr/local/bin/prism");
    let desktop = root.join("usr/local/share/applications/prism.desktop");
    if let Some(p) = bin.parent() {
        std::fs::create_dir_all(p)?;
    }
    if let Some(p) = desktop.parent() {
        std::fs::create_dir_all(p)?;
    }
    std::fs::write(&bin, binary)?;
    std::fs::write(&desktop, desktop_entry())?;
    #[cfg(unix)]
    {
        std::fs::set_permissions(&bin, std::fs::Permissions::from_mode(0o755))?;
        std::fs::set_permissions(&desktop, std::fs::Permissions::from_mode(0o644))?;
    }
    Ok(())
}

/// 便携 tar.gz：prism + prism.desktop + prism.png + README + install.sh
pub fn build_tarball(binary: &[u8], readme: &str) -> Vec<u8> {
    let files = vec![
        File::new("prism/prism", 0o755, binary.to_vec()),
        File::new("prism/prism.desktop", 0o644, desktop_entry().into_bytes()),
        File::new("prism/prism.png", 0o644, icon_png()),
        File::new("prism/README.md", 0o644, readme.as_bytes().to_vec()),
        File::new("prism/install.sh", 0o755, install_script("/usr/local").into_bytes()),
    ];
    gzip(&tar(&files, 1767225600))
}

#[cfg(test)]
mod pkg_tests {
    use super::*;

    #[test]
    fn sha1_known_answers() {
        assert_eq!(hex(&sha1(b"")), "da39a3ee5e6b4b0d3255bfef95601890afd80709");
        assert_eq!(hex(&sha1(b"abc")), "a9993e364706816aba3e25717850c26c9cd0d89d");
        let long = vec![b'a'; 1000];
        assert_eq!(hex(&sha1(&long)), "291e9a6c66994949b57ba5e650361e98fc36b1ba");
    }

    #[test]
    fn gzip_roundtrip() {
        let data = b"prism onyx 1.0 \x00\x01\x02 repeated repeated repeated".to_vec();
        let gz = gzip(&data);
        assert_eq!(&gz[..2], &[0x1f, 0x8b]);
        assert_eq!(gunzip(&gz).unwrap(), data);
    }

    #[test]
    fn cpio_roundtrip() {
        let files = vec![
            File::new("usr/bin/prism", 0o755, b"#!/bin/sh\necho hi\n".to_vec()),
            File::new("etc/empty", 0o644, Vec::new()),
        ];
        let raw = cpio_odc(&files, 1767225600);
        assert_eq!(&raw[..6], b"070707");
        assert_eq!(raw.len() % 512, 0);
        let back = cpio_list(&raw).unwrap();
        // 目录条目 "." "./usr" "./usr/bin" "./etc" + 两个文件
        assert_eq!(back.len(), 6);
        assert_eq!(back[0].0, ".");
        assert_eq!(back[0].1 & 0o170000, 0o040000);
        let bin = back.iter().find(|f| f.0 == "./usr/bin/prism").unwrap();
        assert_eq!(bin.1 & 0o170000, 0o100000);
        assert_eq!(bin.1 & 0o777, 0o755);
        assert_eq!(bin.2, b"#!/bin/sh\necho hi\n");
        assert!(back.iter().any(|f| f.0 == "./etc/empty" && f.2.is_empty()));
    }

    #[test]
    fn xar_roundtrip() {
        let files = vec![
            ("Distribution".to_string(), b"<installer-gui-script/>".to_vec()),
            ("prism.pkg/Payload".to_string(), gzip(&cpio_odc(&[File::new("a", 0o644, b"x".to_vec())], 1))),
        ];
        let pkg = xar(&files);
        assert_eq!(&pkg[..4], b"xar!");
        let (back, xml) = xar_list(&pkg).unwrap();
        assert!(xml.contains("<name>prism.pkg</name>"));
        assert!(xml.contains("<name>Payload</name>"));
        assert_eq!(back.len(), 2);
        assert_eq!(back[0].0, "Distribution");
        assert_eq!(back[1].0, "prism.pkg/Payload");
        assert_eq!(back[1].1, files[1].1);
        let inner = cpio_list(&gunzip(&back[1].1).unwrap()).unwrap();
        assert!(inner.iter().any(|f| f.0 == "./a"));
    }

    #[test]
    fn tar_layout_is_ustar() {
        let t = tar(&[File::new("prism/prism", 0o755, vec![7u8; 700])], 1767225600);
        assert_eq!(&t[257..262], b"ustar");
        assert_eq!(t.len(), 512 + 1024 + 1024); // 头 + 2 块数据 + 两个结尾块
        let name = &t[..7];
        assert_eq!(name, b"prism/p");
        // 校验和字段应等于「空格填满」后的字节和
        let mut copy = [0u8; 512];
        copy.copy_from_slice(&t[..512]);
        for b in copy.iter_mut().skip(148).take(8) {
            *b = b' ';
        }
        let sum: u32 = copy.iter().map(|b| *b as u32).sum();
        let field: String = t[148..156]
            .iter()
            .filter(|b| b.is_ascii_digit())
            .map(|b| *b as char)
            .collect();
        assert_eq!(u32::from_str_radix(&field, 8).unwrap(), sum);
    }

    #[test]
    fn deb_has_ar_magic_and_three_members() {
        let deb = build_deb(b"fake-binary", APP_ID);
        assert_eq!(&deb[..8], b"!<arch>\n");
        let mut count = 0;
        let mut i = 8;
        while i + 60 <= deb.len() {
            let hdr = std::str::from_utf8(&deb[i..i + 60]).unwrap();
            let size: usize = hdr[48..58].trim().parse().unwrap_or(0);
            count += 1;
            i += 60 + size + (size % 2);
        }
        assert_eq!(count, 3, "debian-binary + control.tar.gz + data.tar.gz");
        assert_eq!(icon_png().len() > 500, true, "图标应该是非空 PNG");
        let icns = icon_icns();
        assert_eq!(&icns[..4], b"icns", "icns 魔数");
        let total = u32::from_be_bytes([icns[4], icns[5], icns[6], icns[7]]) as usize;
        assert_eq!(total, icns.len(), "icns 头里的大端总长要等于文件长度");
        for tag in [b"icp4", b"icp5", b"ic07", b"ic08", b"ic09"] {
            assert!(icns.windows(4).any(|w| w == tag), "缺 {} 条目", String::from_utf8_lossy(tag));
        }
    }
}


// ---------- macOS 应用包（.app） ----------

/// `Info.plist`：让 Finder / LaunchServices 认这是一个应用
pub fn info_plist(version: &str) -> String {
    format!(
        r#"<?xml version="1.0" encoding="UTF-8"?>
<!DOCTYPE plist PUBLIC "-//Apple//DTD PLIST 1.0//EN" "http://www.apple.com/DTDs/PropertyList-1.0.dtd">
<plist version="1.0">
<dict>
    <key>CFBundleName</key><string>Prism</string>
    <key>CFBundleDisplayName</key><string>Prism</string>
    <key>CFBundleIdentifier</key><string>com.onyx.prism</string>
    <key>CFBundleExecutable</key><string>prism</string>
    <key>CFBundlePackageType</key><string>APPL</string>
    <key>CFBundleSignature</key><string>????</string>
    <key>CFBundleShortVersionString</key><string>{version}</string>
    <key>CFBundleVersion</key><string>{version}</string>
    <key>CFBundleInfoDictionaryVersion</key><string>6.0</string>
    <key>CFBundleIconFile</key><string>prism</string>
    <key>LSMinimumSystemVersion</key><string>11.0</string>
    <key>NSHighResolutionCapable</key><true/>
    <key>NSPrincipalClass</key><string>NSApplication</string>
    <key>NSSupportsAutomaticGraphicsSwitching</key><true/>
</dict>
</plist>
"#
    )
}

/// 在 `dir`（应当是 `Prism.app`）里铺出 `Contents/MacOS/prism` + `Info.plist`
pub fn build_app(dir: &std::path::Path, binary: &[u8], version: &str) -> Result<(), String> {
    let macos = dir.join("Contents").join("MacOS");
    let res = dir.join("Contents").join("Resources");
    std::fs::create_dir_all(&macos).map_err(|e| format!("建 {} 失败: {e}", macos.display()))?;
    std::fs::create_dir_all(&res).map_err(|e| format!("建 {} 失败: {e}", res.display()))?;
    let exe = macos.join("prism");
    std::fs::write(&exe, binary).map_err(|e| format!("写 {} 失败: {e}", exe.display()))?;
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        let _ = std::fs::set_permissions(&exe, std::fs::Permissions::from_mode(0o755));
    }
    let plist = dir.join("Contents").join("Info.plist");
    std::fs::write(&plist, info_plist(version)).map_err(|e| format!("写 {} 失败: {e}", plist.display()))?;
    let icns = res.join("prism.icns");
    std::fs::write(&icns, icon_icns()).map_err(|e| format!("写 {} 失败: {e}", icns.display()))?;
    Ok(())
}

#[cfg(test)]
mod p6_tests {
    use super::*;

    #[test]
    fn p6_extract_binary_roundtrip_from_pkg_and_deb() {
        let bin = b"\x7fELF-fake-prism-binary-payload-1234567890".to_vec();
        let pkg = build_pkg(&bin, "1.0", None);
        let got = extract_binary_from_pkg(&pkg).unwrap();
        assert_eq!(got, bin, "从 pkg 取回的二进制应与打包输入一致");
        let deb = build_deb_arch(&bin, "1.0", "amd64");
        let got2 = extract_binary_from_deb(&deb).unwrap();
        assert_eq!(got2, bin, "从 deb 取回的二进制应与打包输入一致");
        assert!(extract_binary_from_deb(b"not-a-deb").is_err());
        assert!(extract_binary_from_pkg(b"not-a-pkg").is_err());
    }
}
