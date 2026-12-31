//! WebP 解码：RIFF 容器 + VP8L 无损（+ VP8X/ALPH/ANMF 容器处理）。
//!
//! VP8L 位流约定：普通字段 **LSB 优先**，Huffman 码字 **MSB 优先**。
//! 变换按定义顺序的逆序还原：调色板 → 交叉颜色 → 减法绿 → 预测器。

use crate::png::Bitmap;
use std::collections::HashMap;
use std::sync::{Arc, Mutex, OnceLock};

// ---------------------------------------------------------------- 位读取

struct Bits<'a> {
    d: &'a [u8],
    bit: usize,
}

impl<'a> Bits<'a> {
    fn new(d: &'a [u8]) -> Self {
        Bits { d, bit: 0 }
    }

    fn left(&self) -> usize {
        (self.d.len() * 8).saturating_sub(self.bit)
    }

    fn bit(&mut self) -> Option<u32> {
        let byte = self.bit / 8;
        if byte >= self.d.len() {
            // VP8L 尾部允许补零
            self.bit += 1;
            return Some(0);
        }
        let b = (self.d[byte] >> (self.bit % 8)) & 1;
        self.bit += 1;
        Some(b as u32)
    }

    fn bits(&mut self, n: u32) -> Option<u32> {
        let mut v = 0u32;
        for i in 0..n {
            v |= self.bit()? << i;
        }
        Some(v)
    }
}

// ---------------------------------------------------------------- Huffman

struct Huff {
    nodes: Vec<[i32; 2]>,
    /// 字母表只有一个符号时，码流里不占任何位
    single: Option<u16>,
}

impl Huff {
    /// 依规范码长建树；码字按 MSB 优先插入（与 VP8L 的读法一致）
    fn from_lengths(lens: &[u8]) -> Option<Huff> {
        let max_len = lens.iter().copied().max().unwrap_or(0) as usize;
        let mut nodes: Vec<[i32; 2]> = vec![[0, 0]];
        let nz: Vec<usize> = lens
            .iter()
            .enumerate()
            .filter(|(_, &l)| l > 0)
            .map(|(i, _)| i)
            .collect();
        if max_len == 0 {
            return Some(Huff { nodes, single: None });
        }
        if nz.len() == 1 {
            return Some(Huff { nodes, single: Some(nz[0] as u16) });
        }
        let mut code = 0u32;
        let mut prev_len = 0usize;
        let mut order: Vec<(usize, usize)> = Vec::new();
        for (sym, &l) in lens.iter().enumerate() {
            if l > 0 {
                order.push((sym, l as usize));
            }
        }
        order.sort_by_key(|&(sym, l)| (l, sym));
        let dbg = std::env::var("PRISM_WEBP_CODES").is_ok();
        let mut codes: Vec<(usize, usize, u32)> = Vec::new();
        for (sym, len) in order {
            code <<= len - prev_len;
            prev_len = len;
            if code >= (1u32 << len) {
                if std::env::var("PRISM_WEBP_DEBUG").is_ok() {
                    eprintln!("[webp] 码表溢出 sym={sym} len={len} code={code} lens={lens:?}");
                }
                return None; // 码表不完整
            }
            let mut node = 0usize;
            for i in 0..len {
                let lsb = std::env::var("PRISM_WEBP_LSB").is_ok();
                let b = if lsb {
                    ((code >> i) & 1) as usize
                } else {
                    ((code >> (len - 1 - i)) & 1) as usize
                };
                if i + 1 == len {
                    // 最后一个码位直接挂符号
                    nodes[node][b] = -(sym as i32 + 1);
                    break;
                }
                let n = nodes[node][b];
                if n > 0 {
                    node = n as usize;
                } else if n < 0 {
                    return None; // 前缀冲突
                } else {
                    nodes.push([0, 0]);
                    let idx = nodes.len() - 1;
                    nodes[node][b] = idx as i32;
                    node = idx;
                }
            }
            codes.push((sym, len, code));
            code += 1;
        }
        if dbg {
            eprintln!("[codes] {codes:?}");
        }
        Some(Huff { nodes, single: None })
    }

    fn decode(&self, br: &mut Bits) -> Option<u16> {
        if let Some(s) = self.single {
            return Some(s);
        }
        let mut node = 0usize;
        for _ in 0..16 {
            let b = br.bit()? as usize;
            let n = self.nodes[node][b];
            if n < 0 {
                return Some((-n - 1) as u16);
            }
            if n == 0 {
                return None;
            }
            node = n as usize;
        }
        None
    }
}

fn read_huffman(br: &mut Bits, alphabet: usize) -> Option<Huff> {
    if br.bit()? != 0 {
        let mark = br.bit;
        if dbg_on() {
            eprintln!("[webp] 简易码 alphabet={alphabet} bit={mark}");
        }
        // 简易码：1~2 个符号
        let num = br.bits(1)? + 1;
        let first8 = br.bit()?;
        let s0 = if first8 == 0 { br.bits(1)? } else { br.bits(8)? } as usize;
        let mut lens = vec![0u8; alphabet];
        if s0 >= alphabet {
            return None;
        }
        lens[s0] = 1;
        if dbg_on() {
            eprintln!("[webp]   简易码 num={num} first8={first8} s0={s0} 起始bit={mark} 结束bit={}", br.bit);
        }
        if num == 2 {
            let s1 = br.bits(8)? as usize;
            if dbg_on() {
                eprintln!("[webp]   s1={s1}");
            }
            if s1 >= alphabet {
                return None;
            }
            lens[s1] = 1;
        }
        Huff::from_lengths(&lens)
    } else {
        const ORDER: [usize; 19] =
            [17, 18, 0, 1, 2, 3, 4, 5, 16, 6, 7, 8, 9, 10, 11, 12, 13, 14, 15];
        let num_cl = br.bits(4)? as usize + 4;
        let mut cl_lens = [0u8; 19];
        for i in 0..num_cl.min(19) {
            cl_lens[ORDER[i]] = br.bits(3)? as u8;
        }
        let cl = Huff::from_lengths(&cl_lens)?;
        if dbg_on() {
            eprintln!("[webp] 正常码 alphabet={alphabet} num_cl={num_cl} cl_lens={cl_lens:?}");
        }
        if std::env::var("PRISM_WEBP_DUMP").is_ok() {
            eprintln!("[dump] bit={} cl_lens={:?}", br.bit, cl_lens);
        }
        let mark2 = br.bit;
        let max_symbol = if br.bit()? != 0 {
            let nb = br.bits(3)?;
            let nbits = 2 + 2 * nb;
            let v = 2 + br.bits(nbits)?;
            if dbg_on() {
                eprintln!("[webp]   max_symbol nb={nb} nbits={nbits} v={v} alphabet={alphabet} 起始bit={mark2}");
            }
            v as usize
        } else {
            if dbg_on() {
                eprintln!("[webp]   max_symbol=全表 起始bit={mark2}");
            }
            alphabet
        };
        let mut lens: Vec<u8> = Vec::with_capacity(alphabet);
        let mut prev = 8u8;
        let trace = std::env::var("PRISM_WEBP_TRACE").is_ok();
        let mut shown = 0;
        // max_symbol 限制的是「读多少个码」，而不是「产出多少条码长」（libwebp 语义）
        let mut codes = 0usize;
        while lens.len() < alphabet && codes < max_symbol {
            let sym = match cl.decode(br) {
                Some(v) => v as u32,
                None => {
                    if dbg_on() {
                        eprintln!("[webp] 码长符号解码失败，已收 {} 个", lens.len());
                    }
                    return None;
                }
            };
            match sym {
                0..=15 => {
                    codes += 1;
                    if trace && shown < 12 {
                        eprintln!("[trace] sym={sym} at bit={}", br.bit);
                        shown += 1;
                    }
                    lens.push(sym as u8);
                    if sym != 0 {
                        prev = sym as u8;
                    }
                }
                16 => {
                    codes += 1;
                    let rep = 3 + br.bits(2)? as usize;
                    for _ in 0..rep.min(alphabet.saturating_sub(lens.len())) {
                        lens.push(prev);
                    }
                }
                17 => {
                    codes += 1;
                    let rep = 3 + br.bits(3)? as usize;
                    lens.extend(std::iter::repeat(0u8).take(rep.min(alphabet - lens.len())));
                }
                18 => {
                    codes += 1;
                    let rep = 11 + br.bits(7)? as usize;
                    lens.extend(std::iter::repeat(0u8).take(rep.min(alphabet - lens.len())));
                }
                _ => return None,
            }
        }
        lens.resize(alphabet, 0);
        if dbg_on() {
            let nz: Vec<(usize, u8)> = lens
                .iter()
                .enumerate()
                .filter(|(_, &l)| l > 0)
                .map(|(i, &l)| (i, l))
                .collect();
            eprintln!("[webp] 符号码长 alphabet={alphabet} 非零={nz:?}");
        }
        let h = Huff::from_lengths(&lens);
        if h.is_none() && dbg_on() {
            eprintln!(
                "[webp] Huffman 建树失败 alphabet={alphabet} max_symbol={max_symbol} lens={}",
                lens.len()
            );
        }
        h
    }
}

// ---------------------------------------------------------------- 码值前缀

/// 长度/距离共用前缀码：0..3 → 1..4，其后按 2 的幂分段
fn prefix_value(sym: u32, br: &mut Bits) -> Option<usize> {
    if sym < 4 {
        return Some(sym as usize + 1);
    }
    let extra = (sym - 2) >> 1;
    let offset = (2 + (sym & 1)) << extra;
    Some(offset as usize + br.bits(extra)? as usize + 1)
}

/// 距离码 → 扫描线偏移（规范 3.6.2.2.1）：1..120 走近邻表，其余减 120
const DIST_MAP: [(i32, i32); 120] = [
    (0, 1), (1, 0), (1, 1), (-1, 1), (0, 2), (2, 0), (1, 2), (-1, 2), (2, 1), (-2, 1),
    (2, 2), (-2, 2), (0, 3), (3, 0), (1, 3), (-1, 3), (3, 1), (-3, 1), (2, 3), (-2, 3),
    (3, 2), (-3, 2), (0, 4), (4, 0), (1, 4), (-1, 4), (4, 1), (-4, 1), (3, 3), (-3, 3),
    (2, 4), (-2, 4), (4, 2), (-4, 2), (0, 5), (3, 4), (-3, 4), (4, 3), (-4, 3), (5, 0),
    (1, 5), (-1, 5), (5, 1), (-5, 1), (2, 5), (-2, 5), (5, 2), (-5, 2), (4, 4), (-4, 4),
    (3, 5), (-3, 5), (5, 3), (-5, 3), (0, 6), (6, 0), (1, 6), (-1, 6), (6, 1), (-6, 1),
    (2, 6), (-2, 6), (6, 2), (-6, 2), (4, 5), (-4, 5), (5, 4), (-5, 4), (3, 6), (-3, 6),
    (6, 3), (-6, 3), (0, 7), (7, 0), (1, 7), (-1, 7), (5, 5), (-5, 5), (7, 1), (-7, 1),
    (4, 6), (-4, 6), (6, 4), (-6, 4), (2, 7), (-2, 7), (7, 2), (-7, 2), (3, 7), (-3, 7),
    (7, 3), (-7, 3), (5, 6), (-5, 6), (6, 5), (-6, 5), (8, 0), (4, 7), (-4, 7), (7, 4),
    (-7, 4), (8, 1), (8, 2), (6, 6), (-6, 6), (8, 3), (5, 7), (-5, 7), (7, 5), (-7, 5),
    (8, 4), (6, 7), (-6, 7), (7, 6), (-7, 6), (8, 5), (7, 7), (-7, 7), (8, 6), (8, 7),
];

fn distance_to_offset(code: usize, width: usize) -> usize {
    if code <= 120 {
        let (xi, yi) = DIST_MAP[code - 1];
        let d = xi + yi * width as i32;
        if d < 1 {
            1
        } else {
            d as usize
        }
    } else {
        code - 120
    }
}

// ---------------------------------------------------------------- 图像流

struct Image {
    w: usize,
    h: usize,
    px: Vec<u32>,
}

fn sub_size(size: usize, bits: u32) -> usize {
    (size + (1 << bits) - 1) >> bits
}

fn cache_index(px: u32, bits: u32) -> usize {
    ((0x1e35a7bdu32.wrapping_mul(px)) >> (32 - bits)) as usize
}

fn trace_on() -> bool {
    std::env::var("PRISM_WEBP_TRACE").is_ok()
}

fn dbg_on() -> bool {
    std::env::var("PRISM_WEBP_DEBUG").is_ok()
}

macro_rules! need {
    ($e:expr, $m:expr) => {
        match $e {
            Some(v) => v,
            None => {
                if dbg_on() {
                    eprintln!("[webp] {}", $m);
                }
                return None;
            }
        }
    };
}

/// 一组 5 个 Huffman 表
struct Five {
    g: Huff,
    r: Huff,
    b: Huff,
    a: Huff,
    d: Huff,
}

fn read_five(br: &mut Bits, cache_size: usize) -> Option<Five> {
    let green_alpha = 256 + 24 + cache_size;
    Some(Five {
        g: read_huffman(br, green_alpha)?,
        r: read_huffman(br, 256)?,
        b: read_huffman(br, 256)?,
        a: read_huffman(br, 256)?,
        d: read_huffman(br, 40)?,
    })
}

/// 读一个 «图像流»：变换只在 level0 有；颜色缓存与熵图每层都有
fn read_image_stream(br: &mut Bits, w: usize, h: usize, level0: bool) -> Option<Image> {
    if w == 0 || h == 0 || w > 16384 || h > 16384 {
        return None;
    }
    if !level0 {
        if let Ok(v) = std::env::var("PRISM_WEBP_SHIFT") {
            if let Ok(v) = v.parse::<i32>() {
                br.bit = (br.bit as i32 + v).max(0) as usize;
            }
        }
    }
    let mut cache_bits = 0u32;
    if need!(br.bit(), "缓存标志位截断") != 0 {
        let b = need!(br.bits(4), "缓存位数截断");
        if (1..=11).contains(&b) {
            cache_bits = b;
        }
    }
    let cache_size = if cache_bits > 0 { 1usize << cache_bits } else { 0 };
    if dbg_on() {
        eprintln!("[webp] 图像流 {w}x{h} level0={level0} cache_bits={cache_bits}");
    }

    // 熵图：level0 可能按小块分配多组 Huffman
    let mut huff_bits = 0u32;
    let mut huff_img: Option<Image> = None;
    if level0 && need!(br.bit(), "熵图标志截断") != 0 {
        huff_bits = 2 + need!(br.bits(3), "熵图位数截断");
        let hw = sub_size(w, huff_bits);
        let hh = sub_size(h, huff_bits);
        huff_img = Some(need!(read_image_stream(br, hw, hh, false), "熵图解码失败"));
    }
    let hw = if huff_bits > 0 { sub_size(w, huff_bits) } else { 1 };
    let mut num_groups = 1usize;
    if let Some(img) = &huff_img {
        for px in &img.px {
            let idx = ((ch(*px, 16) << 8) | ch(*px, 8)) as usize;
            num_groups = num_groups.max(idx + 1);
        }
        if num_groups > 4096 {
            num_groups = 4096;
        }
        if dbg_on() {
            let mut nz = 0usize;
            for (i, px) in img.px.iter().enumerate() {
                let idx = ((ch(*px, 16) << 8) | ch(*px, 8)) as usize;
                if idx != 0 {
                    nz += 1;
                    if nz <= 12 {
                        eprintln!("[webp] 熵图非零 (i={i}, x={}, y={}) = {idx}", i % hw, i / hw);
                    }
                }
            }
            eprintln!("[webp] 熵图 {hw}x{} 非零 {nz} 个 / 共 {} ，num_groups={num_groups}", img.h, img.px.len());
        }
    }
    let mut groups: Vec<Five> = Vec::with_capacity(num_groups);
    for gi in 0..num_groups {
        let b0 = br.bit;
        let five = need!(read_five(br, cache_size), "Huffman 组读取失败");
        if dbg_on() {
            eprintln!(
                "[webp] 组{gi} bit {b0}..{} 单符号 g={:?} r={:?} b={:?} a={:?} d={:?}",
                br.bit, five.g.single, five.r.single, five.b.single, five.a.single, five.d.single
            );
        }
        groups.push(five);
    }
    let last = groups.len() - 1;

    let total = w * h;
    let mut out: Vec<u32> = vec![0; total];
    let mut cache: Vec<u32> = vec![0; cache_size];
    let mut pos = 0usize;
    while pos < total {
        let gi = match &huff_img {
            Some(img) => {
                let x = pos % w;
                let y = pos / w;
                let px = img.px[(y >> huff_bits) * hw + (x >> huff_bits)];
                let idx = ((ch(px, 16) << 8) | ch(px, 8)) as usize;
                if idx > last {
                    0
                } else {
                    idx
                }
            }
            None => 0,
        };
        let five = &groups[gi];
        let sym = need!(five.g.decode(br), "像素符号解码失败") as u32;
        if sym < 256 {
            let g = sym;
            let r = need!(five.r.decode(br), "红色符号失败") as u32;
            let b = need!(five.b.decode(br), "蓝色符号失败") as u32;
            let a = need!(five.a.decode(br), "alpha 符号失败") as u32;
            let px = (a << 24) | (r << 16) | (g << 8) | b;
            if std::env::var("PRISM_WEBP_TRACE").is_ok() {
                eprintln!("[pix] pos={pos} g={g} r={r} b={b} a={a} -> {px:#010x}");
            }
            out[pos] = px;
            if cache_bits > 0 {
                cache[cache_index(px, cache_bits)] = px;
            }
            pos += 1;
        } else if sym < 256 + 24 {
            let len = need!(prefix_value(sym - 256, br), "长度前缀失败");
            let dsym = need!(five.d.decode(br), "距离符号失败") as u32;
            let dcode = need!(prefix_value(dsym, br), "距离前缀失败");
            let dist = distance_to_offset(dcode, w);
            if dist > pos {
                if dbg_on() {
                    eprintln!("[webp] 距离 {dist} 超过已解出 {pos}");
                }
                return None;
            }
            let start = pos - dist;
            if trace_on() {
                eprintln!("[copy] pos={pos} len={len} dist={dist}");
            }
            for k in 0..len {
                if pos >= total {
                    break;
                }
                let v = out[start + k];
                out[pos] = v;
                if cache_bits > 0 {
                    cache[cache_index(v, cache_bits)] = v;
                }
                pos += 1;
            }
        } else {
            let idx = (sym - 256 - 24) as usize;
            if idx >= cache_size {
                if dbg_on() {
                    eprintln!("[webp] 缓存索引 {idx} 越界（cache_size={cache_size}）");
                }
                return None;
            }
            let px = cache[idx];
            if trace_on() {
                eprintln!("[cach] pos={pos} idx={idx} px={px:#010x}");
            }
            out[pos] = px;
            if cache_bits > 0 {
                cache[cache_index(px, cache_bits)] = px;
            }
            pos += 1;
        }
    }
    Some(Image { w, h, px: out })
}

// ---------------------------------------------------------------- 像素运算

#[inline]
fn ch(px: u32, shift: u32) -> u32 {
    (px >> shift) & 0xff
}

#[inline]
fn pack(a: u32, r: u32, g: u32, b: u32) -> u32 {
    (a << 24) | (r << 16) | (g << 8) | b
}

/// 逐通道相加（模 256）
fn add_pixels(a: u32, b: u32) -> u32 {
    let mut v = 0u32;
    for s in [0u32, 8, 16, 24] {
        v |= ((ch(a, s) + ch(b, s)) & 0xff) << s;
    }
    v
}

fn average2(a: u32, b: u32) -> u32 {
    let mut v = 0u32;
    for s in [0u32, 8, 16, 24] {
        v |= (((ch(a, s) + ch(b, s)) >> 1) & 0xff) << s;
    }
    v
}

fn select(left: u32, top: u32, top_left: u32) -> u32 {
    let mut pa = 0i32;
    let mut pb = 0i32;
    for s in [0u32, 8, 16, 24] {
        let p = ch(left, s) as i32 + ch(top, s) as i32 - ch(top_left, s) as i32;
        pa += (p - ch(left, s) as i32).abs();
        pb += (p - ch(top, s) as i32).abs();
    }
    if pa < pb {
        left
    } else {
        top
    }
}

fn clamp_add_sub_full(a: u32, b: u32, c: u32) -> u32 {
    let mut v = 0u32;
    for s in [0u32, 8, 16, 24] {
        let x = ch(a, s) as i32 + ch(b, s) as i32 - ch(c, s) as i32;
        v |= (x.clamp(0, 255) as u32) << s;
    }
    v
}

/// 两参版：a + (a - b) / 2，逐通道截断
fn clamp_add_sub_half(a: u32, b: u32) -> u32 {
    let mut v = 0u32;
    for s in [0u32, 8, 16, 24] {
        let x = ch(a, s) as i32 + (ch(a, s) as i32 - ch(b, s) as i32) / 2;
        v |= (x.clamp(0, 255) as u32) << s;
    }
    v
}

fn predict(mode: u32, left: u32, top: u32, top_left: u32, top_right: u32) -> u32 {
    match mode {
        0 => 0xff00_0000,
        1 => left,
        2 => top,
        3 => top_right,
        4 => top_left,
        5 => average2(average2(left, top_right), top),
        6 => average2(left, top_left),
        7 => average2(left, top),
        8 => average2(top_left, top),
        9 => average2(top, top_right),
        10 => average2(average2(left, top_left), average2(top, top_right)),
        11 => select(left, top, top_left),
        12 => clamp_add_sub_full(left, top, top_left),
        13 => clamp_add_sub_half(average2(left, top), top_left),
        _ => 0xff00_0000,
    }
}

/// 交叉颜色：`(m * v) >> 5`，m 为 8 位有符号
#[inline]
fn color_delta(m: i32, v: u32) -> i32 {
    // t 与 c 都按 int8 解释（规范 3.5.2）
    (m * (v as u8 as i8) as i32) >> 5
}

// ---------------------------------------------------------------- VP8L

enum Transform {
    Predictor { bits: u32, data: Image },
    CrossColor { bits: u32, data: Image },
    SubtractGreen,
    /// 调色板：`bits` 为索引打包位数（每个存储像素装 1<<bits 个索引）
    Palette { bits: u32, data: Image, width: usize },
}

/// 按定义顺序的逆序还原变换
fn apply_transforms(mut img: Image, transforms: &[Transform]) -> Option<Image> {
    for t in transforms.iter().rev() {
        img = match t {
            Transform::SubtractGreen => {
                for p in img.px.iter_mut() {
                    let g = ch(*p, 8);
                    let r = (ch(*p, 16) + g) & 0xff;
                    let b = (ch(*p, 0) + g) & 0xff;
                    *p = pack(ch(*p, 24), r, g, b);
                }
                img
            }
            Transform::Predictor { bits, data } => {
                let (w, h) = (img.w, img.h);
                let tile_w = sub_size(w, *bits);
                let mut out = img.px;
                let black = 0xff00_0000u32;
                for y in 0..h {
                    let ty = y >> *bits;
                    for x in 0..w {
                        let idx = y * w + x;
                        let tv = data.px.get(ty * tile_w + (x >> *bits)).copied().unwrap_or(black);
                        let mode = ch(tv, 8) & 0xf;
                        // 边界规则：左上角黑、顶行用左、最左列用上、最右列 TR 取本行最左
                        let pred = if x == 0 && y == 0 {
                            black
                        } else if y == 0 {
                            out[idx - 1]
                        } else if x == 0 {
                            out[idx - w]
                        } else {
                            let left = out[idx - 1];
                            let top = out[idx - w];
                            let top_left = out[idx - w - 1];
                            let top_right = if x + 1 < w {
                                out[idx - w + 1]
                            } else {
                                out[y * w]
                            };
                            predict(mode, left, top, top_left, top_right)
                        };
                        if let Ok(spec) = std::env::var("PRISM_WEBP_PMODE") {
                            if let Some((ys, xs)) = spec.split_once(':') {
                                let yr = ys.parse::<usize>().unwrap_or(0);
                                let xr = xs.parse::<usize>().unwrap_or(0);
                                if (y >= yr && y <= yr + 2) && (x >= xr && x <= xr + 12) {
                                    eprintln!(
                                        "[pm] y={y} x={x} tv={tv:#010x} mode={mode} pred={pred:#010x} res={:#010x}",
                                        out[idx]
                                    );
                                }
                            }
                        }
                        out[idx] = add_pixels(pred, out[idx]);
                    }
                }
                img.px = out;
                img
            }
            Transform::CrossColor { bits, data } => {
                let (w, h) = (img.w, img.h);
                let tile_w = sub_size(w, *bits);
                let mut out = img.px;
                for y in 0..h {
                    let ty = y >> *bits;
                    for x in 0..w {
                        let tx = x >> *bits;
                        let tv = data.px.get(ty * tile_w + tx).copied().unwrap_or(0);
                        let m0 = ch(tv, 0) as u8 as i8 as i32;
                        let m1 = ch(tv, 8) as u8 as i8 as i32;
                        let m2 = ch(tv, 16) as u8 as i8 as i32;
                        let cur = out[y * w + x];
                        let green = ch(cur, 8);
                        let red = ch(cur, 16);
                        let blue = ch(cur, 0);
                        let nr = (red as i32 + color_delta(m0, green)) & 0xff;
                        let nb =
                            (blue as i32 + color_delta(m1, green) + color_delta(m2, nr as u32))
                                & 0xff;
                        out[y * w + x] = pack(ch(cur, 24), nr as u32, green, nb as u32);
                    }
                }
                img.px = out;
                img
            }
            Transform::Palette { bits, data, width } => {
                let (sw, sh) = (img.w, img.h);
                let bpp = 8u32 >> *bits; // 每个索引占几位
                let mask = (1u32 << *bits) - 1; // 每个存储像素装多少个索引 - 1
                let bit_mask = (1u32 << bpp) - 1;
                let w = *width;
                let h = sh;
                let mut out = vec![0u32; w * h];
                for y in 0..h {
                    for x in 0..w {
                        let packed_px = img.px.get(y * sw + (x >> *bits)).copied()?;
                        // 索引位存放在绿色字节里（libwebp 用 (px>>8)&0xff）
                        let g = (packed_px >> 8) & 0xff;
                        let idx = (g >> (bpp * (x as u32 & mask))) & bit_mask;
                        out[y * w + x] = data.px.get(idx as usize).copied().unwrap_or(0);
                    }
                }
                Image { w, h, px: out }
            }
        };
    }
    Some(img)
}

fn decode_vp8l(d: &[u8]) -> Result<Bitmap, String> {
    if d.is_empty() || d[0] != 0x2f {
        return Err("VP8L 签名不正确".into());
    }
    let mut br = Bits::new(&d[1..]);
    let w = br.bits(14).ok_or("VP8L 头部截断")? as usize + 1;
    let h = br.bits(14).ok_or("VP8L 头部截断")? as usize + 1;
    let _alpha = br.bit().ok_or("VP8L 头部截断")?;
    let version = br.bits(3).ok_or("VP8L 头部截断")?;
    if version != 0 {
        return Err(format!("VP8L 版本 {version} 不支持"));
    }
    let mut transforms: Vec<Transform> = Vec::new();
    let mut palette_bits: Option<u32> = None;
    // 变换会改变「当前层」的宽度：调色板打包后宽度变成 ceil(宽 / 2^bits)，
    // 后面的预测器/交叉颜色变换的采样尺寸必须按缩小后的宽度算（libwebp 的 *xsize）
    let mut cur_w = w;
    while br.bit().ok_or("VP8L 变换段截断")? != 0 {
        let t = br.bits(2).ok_or("VP8L 变换段截断")?;
        match t {
            0 | 1 => {
                let bits = br.bits(3).ok_or("VP8L 变换段截断")? + 2;
                let tw = sub_size(cur_w, bits);
                let th = sub_size(h, bits);
                let data = read_image_stream(&mut br, tw, th, false).ok_or("VP8L 变换图像解码失败")?;
                transforms.push(if t == 0 {
                    Transform::Predictor { bits, data }
                } else {
                    Transform::CrossColor { bits, data }
                });
            }
            2 => transforms.push(Transform::SubtractGreen),
            3 => {
                let n = br.bits(8).ok_or("VP8L 调色板截断")? as usize + 1;
                let data = read_image_stream(&mut br, n, 1, false).ok_or("VP8L 调色板解码失败")?;
                let bits = if n > 16 {
                    0
                } else if n > 4 {
                    1
                } else if n > 2 {
                    2
                } else {
                    3
                };
                // 调色板颜色是「前一项逐字节累加」的差分编码
                let mut data = data;
                for i in 1..data.px.len() {
                    data.px[i] = add_pixels(data.px[i], data.px[i - 1]);
                }
                if dbg_on() {
                    eprintln!("[webp] 调色板 n={n} bits={bits} 颜色={:?}", data.px);
                }
                palette_bits = Some(bits);
                cur_w = sub_size(cur_w, bits);
                transforms.push(Transform::Palette { bits, data, width: w });
            }
            _ => return Err("VP8L 未知变换".into()),
        }
    }
    if dbg_on() {
        let names: Vec<String> = transforms
            .iter()
            .map(|t| match t {
                Transform::Predictor { bits, .. } => format!("predictor(bits={bits})"),
                Transform::CrossColor { bits, .. } => format!("cross-color(bits={bits})"),
                Transform::SubtractGreen => "subtract-green".to_string(),
                Transform::Palette { bits, .. } => format!("palette(bits={bits})"),
            })
            .collect();
        eprintln!("[webp] 变换 {} 个: {}", names.len(), names.join(", "));
    }
    if let Ok(n) = std::env::var("PRISM_WEBP_SKIP") {
        if let Ok(n) = n.parse::<u32>() {
            let _ = br.bits(n);
            if dbg_on() {
                eprintln!("[webp] 主图前跳过 {n} 位");
            }
        }
    }
    // 有调色板时主图按索引打包宽度存储
    let main_w = cur_w;
    let img = read_image_stream(&mut br, main_w, h, true).ok_or("VP8L 像素数据解码失败")?;
    let img = apply_transforms(img, &transforms).ok_or("VP8L 变换还原失败")?;
    let mut bmp = Bitmap::new(w, h, [0, 0, 0, 0]);
    for i in 0..w * h {
        let px = img.px[i];
        let o = i * 4;
        bmp.data[o] = ch(px, 16) as u8;
        bmp.data[o + 1] = ch(px, 8) as u8;
        bmp.data[o + 2] = ch(px, 0) as u8;
        bmp.data[o + 3] = ch(px, 24) as u8;
    }
    Ok(bmp)
}

// ---------------------------------------------------------------- 容器

fn chunks<'a>(data: &'a [u8], from: usize) -> Vec<(&'a [u8], &'a [u8])> {
    let mut out = Vec::new();
    let mut p = from;
    while p + 8 <= data.len() {
        let id = &data[p..p + 4];
        let size =
            u32::from_le_bytes([data[p + 4], data[p + 5], data[p + 6], data[p + 7]]) as usize;
        let start = p + 8;
        let end = (start + size).min(data.len());
        out.push((id, &data[start..end]));
        p = end + (size & 1);
    }
    out
}

pub fn decode(data: &[u8]) -> Result<Bitmap, String> {
    if data.len() < 12 || &data[0..4] != b"RIFF" || &data[8..12] != b"WEBP" {
        return Err("不是 WebP 文件".into());
    }
    decode_chunks(data, 12)
}

fn decode_chunks(data: &[u8], from: usize) -> Result<Bitmap, String> {
    let list = chunks(data, from);
    let mut alpha: Option<&[u8]> = None;
    for (id, payload) in &list {
        match *id {
            b"VP8L" => return decode_vp8l(payload),
            b"VP8 " => {
                let mut bmp = decode_vp8(payload)?;
                if let Some(al) = alpha {
                    apply_alpha(&mut bmp, al)?;
                }
                return Ok(bmp);
            }
            b"ALPH" => alpha = Some(payload),
            b"ANMF" => {
                // 动画帧：16 字节帧头后跟子块
                if payload.len() <= 16 {
                    return Err("WebP 动画帧损坏".into());
                }
                return decode_chunks(payload, 16);
            }
            _ => {}
        }
    }
    Err("WebP 里没有可解码的图像块".into())
}


// ---------------------------------------------------------------- 动画 WebP（ANMF）

/// 动画 WebP：每帧都是合成后的整幅画布（RGBA）+ 每帧显示时长（毫秒）
pub struct AnimImage {
    pub frames: Vec<Bitmap>,
    pub delays: Vec<u32>,
    pub total_ms: u32,
}

impl AnimImage {
    /// 给定页面存活毫秒数，返回当前应显示的帧（循环播放）
    pub fn frame_at(&self, t_ms: f32) -> &Bitmap {
        if self.frames.len() <= 1 || self.total_ms == 0 {
            return &self.frames[0];
        }
        let mut t = (t_ms.max(0.0) as u64) % self.total_ms as u64;
        for (i, d) in self.delays.iter().enumerate() {
            let d = (*d).max(1) as u64;
            if t < d {
                return &self.frames[i];
            }
            t -= d;
        }
        &self.frames[self.frames.len() - 1]
    }
}

fn u24(b: &[u8]) -> usize {
    b[0] as usize | (b[1] as usize) << 8 | (b[2] as usize) << 16
}

/// 解动画 WebP：VP8X 动画标志 + ANMF 帧（帧头 16 字节：x/2、y/2、w-1、h-1、时长、标志）。
/// 帧的子块（ALPH / VP8 / VP8L）复用 `decode_chunks`；按 blending 做 alpha 混合或直接覆盖，
/// 每帧结束拍一张整幅快照；disposal=1 时把该帧矩形清成透明。非动画返回 `Ok(None)`。
pub fn decode_animated(data: &[u8]) -> Result<Option<AnimImage>, String> {
    if data.len() < 12 || &data[0..4] != b"RIFF" || &data[8..12] != b"WEBP" {
        return Ok(None);
    }
    let list = chunks(data, 12);
    let mut vp8x: Option<&[u8]> = None;
    let mut anmf: Vec<&[u8]> = Vec::new();
    for (id, payload) in &list {
        match *id {
            b"VP8X" => vp8x = Some(payload),
            b"ANMF" => anmf.push(payload),
            _ => {}
        }
    }
    let Some(vx) = vp8x else { return Ok(None) };
    // VP8X：byte0 = flags（bit1 = animation, bit4 = alpha），4..7 = 画布宽-1，7..10 = 画布高-1
    if vx.len() < 10 || (vx[0] & 0x02) == 0 {
        return Ok(None);
    }
    let cw = 1 + u24(&vx[4..7]);
    let ch = 1 + u24(&vx[7..10]);
    if anmf.is_empty() {
        return Err("WebP 动画没有帧".into());
    }
    let mut canvas = vec![0u8; cw * ch * 4]; // 初始透明
    let mut frames = Vec::with_capacity(anmf.len());
    let mut delays = Vec::with_capacity(anmf.len());
    let mut total = 0u32;
    for f in anmf {
        if f.len() <= 16 {
            return Err("WebP 动画帧截断".into());
        }
        let fx = 2 * u24(&f[0..3]);
        let fy = 2 * u24(&f[3..6]);
        let fw = 1 + u24(&f[6..9]);
        let fh = 1 + u24(&f[9..12]);
        let dur = u24(&f[12..15]) as u32;
        let no_blend = (f[15] & 0x02) != 0;
        let dispose = (f[15] & 0x01) != 0;
        let sub = decode_chunks(f, 16)?;
        for sy in 0..sub.h {
            let dy = fy + sy;
            if dy >= ch {
                break;
            }
            for sx in 0..sub.w {
                let dx = fx + sx;
                if dx >= cw {
                    break;
                }
                let si = (sy * sub.w + sx) * 4;
                let di = (dy * cw + dx) * 4;
                let sa = sub.data[si + 3] as u32;
                if no_blend || sa == 255 {
                    canvas[di..di + 4].copy_from_slice(&sub.data[si..si + 4]);
                } else if sa != 0 {
                    let da = canvas[di + 3] as u32;
                    for k in 0..3 {
                        let sv = sub.data[si + k] as u32;
                        let dv = canvas[di + k] as u32;
                        // 源在上，目标在下：out = src*a + dst*(1-a)
                        canvas[di + k] = ((sv * sa + dv * (255 - sa) + 127) / 255) as u8;
                    }
                    // 合成后的 alpha：a + da*(1-a)
                    canvas[di + 3] = (sa + da * (255 - sa) / 255) as u8;
                }
            }
        }
        frames.push(Bitmap { w: cw, h: ch, data: canvas.clone() });
        let d = dur.max(1);
        delays.push(d);
        total = total.saturating_add(d);
        if dispose {
            // 回到背景（透明）：清掉该帧占的矩形
            for ry in fy..(fy + fh).min(ch) {
                let row = ry * cw * 4;
                for rx in fx..(fx + fw).min(cw) {
                    let di = row + rx * 4;
                    canvas[di..di + 4].copy_from_slice(&[0, 0, 0, 0]);
                }
            }
        }
    }
    Ok(Some(AnimImage { frames, delays, total_ms: total }))
}

// 当前页的动画表：key 是「首帧位图」的内存地址，绘制层拿到 &Bitmap 就能反查整组帧
static ANIMS: OnceLock<Mutex<HashMap<usize, Arc<AnimImage>>>> = OnceLock::new();

fn anim_table() -> &'static Mutex<HashMap<usize, Arc<AnimImage>>> {
    ANIMS.get_or_init(|| Mutex::new(HashMap::new()))
}

/// 登记一个动画（`first` 是放进页面图片表里的那张首帧位图，地址必须稳定）
pub fn register_anim(first: &Bitmap, anim: Arc<AnimImage>) {
    if let Ok(mut t) = anim_table().lock() {
        t.insert(first as *const Bitmap as usize, anim);
    }
}

/// 绘制层用：这张位图是不是某个动画的首帧
pub fn lookup_anim(img: &Bitmap) -> Option<Arc<AnimImage>> {
    anim_table().lock().ok().and_then(|t| t.get(&(img as *const Bitmap as usize)).cloned())
}

pub fn has_anim() -> bool {
    anim_table().lock().map(|t| !t.is_empty()).unwrap_or(false)
}

pub fn clear_anims() {
    if let Ok(mut t) = anim_table().lock() {
        t.clear();
    }
}

fn apply_alpha(bmp: &mut Bitmap, alph: &[u8]) -> Result<(), String> {
    if alph.is_empty() {
        return Err("WebP ALPH 块为空".into());
    }
    let method = alph[0] & 3;
    let payload = &alph[1..];
    match method {
        0 => {
            // 未压缩：按过滤类型逐行还原
            let w = bmp.w;
            let mut pos = 0usize;
            let rows = bmp.h;
            let mut prev = vec![0u8; w];
            for y in 0..rows {
                if pos >= payload.len() {
                    break;
                }
                let filter = payload[pos] & 3;
                pos += 1;
                let mut row = vec![0u8; w];
                for x in 0..w {
                    if pos >= payload.len() {
                        break;
                    }
                    let raw = payload[pos] as i32;
                    pos += 1;
                    let left = if x > 0 { row[x - 1] as i32 } else { 0 };
                    let top = prev[x] as i32;
                    let top_left = if x > 0 { prev[x - 1] as i32 } else { 0 };
                    let pred = match filter {
                        0 => 0,
                        1 => left,
                        2 => top,
                        _ => {
                            let p = left + top - top_left;
                            let pa = (p - left).abs();
                            let pb = (p - top).abs();
                            let pc = (p - top_left).abs();
                            if pa <= pb && pa <= pc {
                                left
                            } else if pb <= pc {
                                top
                            } else {
                                top_left
                            }
                        }
                    };
                    row[x] = ((raw + pred) & 0xff) as u8;
                }
                for x in 0..w {
                    bmp.data[(y * w + x) * 4 + 3] = row[x];
                }
                prev = row;
            }
        }
        _ => {
            let a = decode_vp8l(payload).map_err(|e| format!("ALPH 解码失败：{e}"))?;
            let w = bmp.w.min(a.w);
            let h = bmp.h.min(a.h);
            for y in 0..h {
                for x in 0..w {
                    bmp.data[(y * bmp.w + x) * 4 + 3] = a.data[(y * a.w + x) * 4 + 3];
                }
            }
        }
    }
    Ok(())
}

/// 有损 VP8 与系统解码结果逐宏块比对（调试用，PRISM_VP8_MAE=1）
#[cfg(target_os = "macos")]
fn vp8_mae_report(d: &[u8], ours: &Bitmap) {
    let Some(reff) = system_decode_vp8(d) else {
        eprintln!("[mae] 系统解码失败，无法比对");
        return;
    };
    if reff.w != ours.w || reff.h != ours.h {
        eprintln!("[mae] 尺寸不同 {}x{} vs {}x{}", ours.w, ours.h, reff.w, reff.h);
        return;
    }
    if let Ok(base) = std::env::var("PRISM_VP8_DUMP") {
        let _ = std::fs::write(format!("{base}-ours.png"), crate::png::encode(ours));
        let _ = std::fs::write(format!("{base}-ref.png"), crate::png::encode(&reff));
        eprintln!("[mae] 已导出 {base}-ours.png / {base}-ref.png");
    }
    let mbs_x = (ours.w + 15) / 16;
    let mbs_y = (ours.h + 15) / 16;
    let mut total = 0.0f64;
    let mut n = 0.0f64;
    let mut worst = (0.0f64, 0usize, 0usize);
    for my in 0..mbs_y {
        let mut row = String::new();
        for mx in 0..mbs_x {
            let mut sum = 0.0f64;
            let mut cnt = 0.0f64;
            for y in my * 16..((my + 1) * 16).min(ours.h) {
                for x in mx * 16..((mx + 1) * 16).min(ours.w) {
                    let i = (y * ours.w + x) * 4;
                    for k in 0..3 {
                        sum += (ours.data[i + k] as f64 - reff.data[i + k] as f64).abs();
                        cnt += 1.0;
                    }
                }
            }
            let mae = sum / cnt;
            total += mae;
            n += 1.0;
            if mae > worst.0 {
                worst = (mae, mx, my);
            }
            row.push_str(&format!("{:5.1} ", mae));
        }
        eprintln!("[mae] 行{my:02}: {row}");
    }
    eprintln!(
        "[mae] 平均 {:.2}，最差 {:.1} @({},{})",
        total / n,
        worst.0,
        worst.1,
        worst.2
    );
}

fn decode_vp8(d: &[u8]) -> Result<Bitmap, String> {
    // 自研 VP8 解码器是正式路径：与 libwebp（macOS 上即 ImageIO 的结果）逐像素一致，
    // 5 张真实照片 + 9 张合成图（奇数尺寸/简单+强滤波/多分区/1 像素宽高）全部 max=0。
    // 只有自研解码器出错时才退回系统解码器兜底（仅 macOS），不让整页因为一张图挂掉；
    // 设 PRISM_VP8_SYS=1 可强制走系统解码做对照。
    let force_sys = std::env::var("PRISM_VP8_SYS").is_ok();
    if !force_sys {
        match crate::vp8::decode(d) {
            Ok(out) => {
                #[cfg(target_os = "macos")]
                if std::env::var("PRISM_VP8_MAE").is_ok() {
                    vp8_mae_report(d, &out);
                }
                return Ok(out);
            }
            Err(e) => {
                #[cfg(target_os = "macos")]
                if let Some(b) = system_decode_vp8(d) {
                    if std::env::var("PRISM_IMG_DEBUG").is_ok() {
                        eprintln!("[vp8] 自研解码失败（{e}），已用系统解码器兜底");
                    }
                    return Ok(b);
                }
                return Err(e);
            }
        }
    }
    #[cfg(target_os = "macos")]
    if let Some(b) = system_decode_vp8(d) {
        return Ok(b);
    }
    Err("WebP 有损（VP8）解码不可用".into())
}

/// 把裸 VP8 码流补回 RIFF 容器头，交给 macOS ImageIO 解码（只在兜底/对照时用）。
#[cfg(target_os = "macos")]
fn system_decode_vp8(d: &[u8]) -> Option<Bitmap> {
    let mut riff = Vec::with_capacity(d.len() + 20);
    riff.extend_from_slice(b"RIFF");
    riff.extend_from_slice(&((d.len() + 12) as u32).to_le_bytes());
    riff.extend_from_slice(b"WEBP");
    riff.extend_from_slice(b"VP8 ");
    riff.extend_from_slice(&(d.len() as u32).to_le_bytes());
    riff.extend_from_slice(d);
    if d.len() & 1 == 1 {
        riff.push(0);
    }
    let b = crate::imageio::decode(&riff);
    if b.is_none() && std::env::var("PRISM_IMG_DEBUG").is_ok() {
        eprintln!("[imageio] RIFF 重建 {} 字节后仍然解不出", riff.len());
    }
    b
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn rejects_non_webp() {
        assert!(decode(b"not a webp file").is_err());
    }

    #[test]
    fn dump_webp() {
        if let Ok(path) = std::env::var("PRISM_TEST_WEBP") {
            let data = std::fs::read(&path).unwrap();
            match decode(&data) {
                Ok(b) => {
                    let png = crate::png::encode(&b);
                    let out = path.replace(".webp", "_ours.png");
                    std::fs::write(&out, png).unwrap();
                    eprintln!("OK {}x{} -> {out}", b.w, b.h);
                }
                Err(e) => eprintln!("ERR {e}"),
            }
        }
    }

    #[test]
    fn real_stream_trace() {
        let data = match std::fs::read("/tmp/l0.webp") {
            Ok(d) => d,
            Err(_) => return,
        };
        let i = data.windows(4).position(|w| w == b"VP8L").unwrap();
        let payload = &data[i + 8..];
        let mut br = Bits::new(&payload[1..]);
        br.bit = 115;
        let cl = [3u8, 4, 4, 4, 2, 4, 3, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 2];
        let h = Huff::from_lengths(&cl).unwrap();
        let mut out = Vec::new();
        for _ in 0..40 {
            let before = br.bit;
            let s = h.decode(&mut br);
            out.push((s, br.bit - before));
        }
        eprintln!("trace={out:?}");
    }

    #[test]
    fn cl_table_trace() {
        let cl = [3u8, 4, 4, 4, 2, 4, 3, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 2];
        let h = Huff::from_lengths(&cl).unwrap();
        // bits 0,1,0 (LSB 顺序读取) → 期望符号 0（码字 010）
        let d = [0b0000_0010u8];
        let mut br = Bits::new(&d);
        let syms: Vec<u16> = (0..3).map(|_| h.decode(&mut br).unwrap()).collect();
        eprintln!("syms={syms:?}");
    }

    #[test]
    fn prefix_codes() {
        let mut br = Bits::new(&[0u8; 8]);
        // 0..3 无附加位
        for s in 0..4u32 {
            assert_eq!(prefix_value(s, &mut br), Some(s as usize + 1));
        }
        // 4: 1 个附加位 → 5..6
        assert_eq!(prefix_value(4, &mut br), Some(5));
    }

    /// VP8 测试图（libwebp 编码器合成）：奇数尺寸 / 1 像素宽高 / 两种滤波 / 多分区。
    const VP8_FIXTURES: &[(&str, usize, usize, &[u8])] = &[
        ("17x13", 17, 13, include_bytes!("../tests/data/vp8_17x13.webp")),
        ("1x1", 1, 1, include_bytes!("../tests/data/vp8_1x1.webp")),
        ("2x2", 2, 2, include_bytes!("../tests/data/vp8_2x2.webp")),
        ("400x1", 400, 1, include_bytes!("../tests/data/vp8_400x1.webp")),
        ("131x97", 131, 97, include_bytes!("../tests/data/vp8_131x97.webp")),
    ];

    fn fnv1a(data: &[u8]) -> u64 {
        let mut h: u64 = 0xcbf2_9ce4_8422_2325;
        for &b in data {
            h ^= b as u64;
            h = h.wrapping_mul(0x0000_0100_0000_01b3);
        }
        h
    }

    /// 解出来的 RGBA 与「已和 libwebp 逐像素对齐」的结果做校验和比对（跨平台）。
    #[test]
    fn vp8_fixtures_exact() {
        // 以下校验和取自「与 libwebp / ImageIO 逐像素一致（max diff = 0）」的版本，
        // 顺序同 VP8_FIXTURES；改动解码器后若对不上，说明像素变了。
        let expect: &[u64] = &[
            4843042372427125279,
            7658033090736252033,
            8262707260761037849,
            2178981631300105988,
            5306005020539072592,
        ];
        let mut got = Vec::new();
        for (name, w, h, data) in VP8_FIXTURES {
            let b = decode(data).unwrap_or_else(|e| panic!("{name}: {e}"));
            assert_eq!((b.w, b.h), (*w, *h), "{name} 尺寸");
            got.push(fnv1a(&b.data));
        }
        assert_eq!(&got[..], expect, "VP8 解码结果与已对齐 libwebp 的版本不一致");
    }

    /// 从完整 WebP 文件里抠出 "VP8 "/"VP8L" 块的负载
    fn image_chunk_of(file: &[u8]) -> (&[u8; 4], Vec<u8>) {
        let list = chunks(file, 12);
        for (id, payload) in list {
            if *id == *b"VP8 " || *id == *b"VP8L" {
                return (id.try_into().unwrap(), payload.to_vec());
            }
        }
        panic!("找不到图像块");
    }

    fn anim_chunk(tag: &[u8; 4], body: &[u8]) -> Vec<u8> {
        let mut v = Vec::new();
        v.extend_from_slice(tag);
        v.extend_from_slice(&(body.len() as u32).to_le_bytes());
        v.extend_from_slice(body);
        if body.len() & 1 == 1 {
            v.push(0);
        }
        v
    }

    /// 手工拼一个 3 帧动画 WebP：用来验证 ANMF 的偏移/混合/清除（disposal）与按时间选帧
    fn build_test_anim() -> Vec<u8> {
        let big = include_bytes!("../tests/data/vp8_131x97.webp");
        let small = include_bytes!("../tests/data/vp8_17x13.webp");
        let (big_id, big_pay) = image_chunk_of(big);
        let (small_id, small_pay) = image_chunk_of(small);
        let mut body = Vec::new();
        // VP8X：动画标志（bit1）
        let mut vp8x = vec![0x02u8, 0, 0, 0];
        vp8x.extend_from_slice(&(131u32 - 1).to_le_bytes()[..3]);
        vp8x.extend_from_slice(&(97u32 - 1).to_le_bytes()[..3]);
        body.extend_from_slice(&anim_chunk(b"VP8X", &vp8x));
        // ANIM：背景色 BGRA + 循环次数
        body.extend_from_slice(&anim_chunk(b"ANIM", &[0, 0, 0, 0, 0, 0]));
        let mut frame = |x: u32, y: u32, w: u32, h: u32, dur: u32, flags: u8, id: &[u8; 4], pay: &[u8]| {
            let mut f = Vec::new();
            f.extend_from_slice(&(x / 2).to_le_bytes()[..3]);
            f.extend_from_slice(&(y / 2).to_le_bytes()[..3]);
            f.extend_from_slice(&(w - 1).to_le_bytes()[..3]);
            f.extend_from_slice(&(h - 1).to_le_bytes()[..3]);
            f.extend_from_slice(&dur.to_le_bytes()[..3]);
            f.push(flags);
            f.extend_from_slice(&anim_chunk(id, pay));
            body.extend_from_slice(&anim_chunk(b"ANMF", &f));
        };
        // 帧0：整张 131×97，显示 200ms
        frame(0, 0, 131, 97, 200, 0x00, &big_id, &big_pay);
        // 帧1：左上贴 17×13，不混合 + 画完清空（disposal=1），显示 300ms
        frame(0, 0, 17, 13, 300, 0x03, &small_id, &small_pay);
        // 帧2：贴到 (18,0)（偶数坐标），显示 100ms；此时 (0..17,0..13) 应已被帧1 的清掉
        frame(18, 0, 17, 13, 100, 0x02, &small_id, &small_pay);
        let mut out = Vec::new();
        out.extend_from_slice(b"RIFF");
        out.extend_from_slice(&((body.len() + 4) as u32).to_le_bytes());
        out.extend_from_slice(b"WEBP");
        out.extend_from_slice(&body);
        out
    }

    #[test]
    fn animated_webp_frames() {
        let data = build_test_anim();
        // 容器 decode 仍返回第一帧（静态路径）
        let still = decode(&data).unwrap();
        assert_eq!((still.w, still.h), (131, 97));
        let anim = decode_animated(&data).unwrap().expect("应识别为动画");
        assert_eq!(anim.frames.len(), 3);
        assert_eq!(anim.delays, vec![200, 300, 100]);
        assert_eq!(anim.total_ms, 600);
        assert_eq!(anim.frames[0].data, still.data, "帧0 应等于容器首帧");
        // 帧1：左上 17×13 被覆盖，其余仍是帧0
        let small = decode(include_bytes!("../tests/data/vp8_17x13.webp")).unwrap();
        for y in 0..97 {
            for x in 0..131 {
                let g = anim.frames[1].get(x, y);
                let want = if x < 17 && y < 13 { small.get(x, y) } else { anim.frames[0].get(x, y) };
                assert_eq!(g, want, "帧1 ({x},{y})");
            }
        }
        // 帧2：(0..17,0..13) 被帧1 的 disposal 清成透明；(18..35,0..13) 是新贴的小图；其余仍是帧0
        for y in 0..97 {
            for x in 0..131 {
                let g = anim.frames[2].get(x, y);
                let want = if x < 17 && y < 13 {
                    [0, 0, 0, 0]
                } else if (18..35).contains(&x) && y < 13 {
                    small.get(x - 18, y)
                } else {
                    anim.frames[0].get(x, y)
                };
                assert_eq!(g, want, "帧2 ({x},{y})");
            }
        }
        // 时间轴：0/199→帧0，200/499→帧1，500/599→帧2，600 回到帧0
        let idx = |t: f32| -> usize {
            let cur = anim.frame_at(t);
            anim.frames.iter().position(|f| std::ptr::eq(f, cur)).unwrap()
        };
        assert_eq!((idx(0.0), idx(199.0), idx(200.0), idx(499.0), idx(500.0), idx(599.0), idx(600.0)), (0, 0, 1, 1, 2, 2, 0));
        // 非动画图不误判
        assert!(decode_animated(include_bytes!("../tests/data/vp8_17x13.webp")).unwrap().is_none());
    }

    /// macOS 上直接和系统解码器（ImageIO，内部是 libwebp 的 fancy 采样）逐像素比。
    #[cfg(target_os = "macos")]
    #[test]
    fn vp8_fixtures_match_imageio() {
        for (name, _, _, data) in VP8_FIXTURES {
            // 测试图是完整 WebP 文件：先拆出 "VP8 " 块，直接喂给自研解码器（不走系统兜底）
            let payload = chunks(data, 12)
                .into_iter()
                .find(|(id, _)| *id == *b"VP8 ")
                .map(|(_, p)| p.to_vec())
                .unwrap_or_else(|| panic!("{name}: 找不到 VP8 块"));
            let ours = crate::vp8::decode(&payload).unwrap_or_else(|e| panic!("{name}: {e}"));
            let reff = crate::imageio::decode(data).unwrap_or_else(|| panic!("{name}: ImageIO 解不出"));
            assert_eq!((ours.w, ours.h), (reff.w, reff.h), "{name} 尺寸");
            let mut maxd = 0i32;
            for (a, b) in ours.data.iter().zip(reff.data.iter()) {
                maxd = maxd.max((*a as i32 - *b as i32).abs());
            }
            assert_eq!(maxd, 0, "{name}: 与系统解码最大像素差 {maxd}");
        }
    }
}
