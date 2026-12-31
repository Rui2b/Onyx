//! 自研 DEFLATE (RFC 1951) / zlib (RFC 1950) 实现。
//!
//! * 压缩：LZ77 滑动窗口 + 动态/固定 Huffman 二选一（PNG 编码用）
//! * 解压：stored / 固定 / 动态 Huffman 全支持（PNG 解码用）
//!
//! 纯 std，无任何第三方依赖。

const LEN_BASE: [u16; 29] = [
    3, 4, 5, 6, 7, 8, 9, 10, 11, 13, 15, 17, 19, 23, 27, 31, 35, 43, 51, 59, 67, 83, 99, 115, 131,
    163, 195, 227, 258,
];
const LEN_EXTRA: [u8; 29] = [
    0, 0, 0, 0, 0, 0, 0, 0, 1, 1, 1, 1, 2, 2, 2, 2, 3, 3, 3, 3, 4, 4, 4, 4, 5, 5, 5, 5, 0,
];
const DIST_BASE: [u16; 30] = [
    1, 2, 3, 4, 5, 7, 9, 13, 17, 25, 33, 49, 65, 97, 129, 193, 257, 385, 513, 769, 1025, 1537,
    2049, 3073, 4097, 6145, 8193, 12289, 16385, 24577,
];
const DIST_EXTRA: [u8; 30] = [
    0, 0, 0, 0, 1, 1, 2, 2, 3, 3, 4, 4, 5, 5, 6, 6, 7, 7, 8, 8, 9, 9, 10, 10, 11, 11, 12, 12, 13,
    13,
];

// ---------------------------------------------------------------- checksums

pub fn adler32(data: &[u8]) -> u32 {
    let (mut a, mut b) = (1u32, 0u32);
    for chunk in data.chunks(5552) {
        for &byte in chunk {
            a += byte as u32;
            b += a;
        }
        a %= 65521;
        b %= 65521;
    }
    (b << 16) | a
}

pub fn crc32(data: &[u8]) -> u32 {
    let mut table = [0u32; 256];
    for (n, slot) in table.iter_mut().enumerate() {
        let mut c = n as u32;
        for _ in 0..8 {
            c = if c & 1 != 0 { 0xEDB8_8320 ^ (c >> 1) } else { c >> 1 };
        }
        *slot = c;
    }
    let mut crc = 0xFFFF_FFFFu32;
    for &b in data {
        crc = table[((crc ^ b as u32) & 0xFF) as usize] ^ (crc >> 8);
    }
    crc ^ 0xFFFF_FFFF
}

// ---------------------------------------------------------------- bit writer

struct BitWriter {
    out: Vec<u8>,
    acc: u64,
    n: u32,
}

impl BitWriter {
    fn new() -> Self {
        BitWriter { out: Vec::new(), acc: 0, n: 0 }
    }
    /// 低位优先写入（deflate 的基本位序）。
    fn put(&mut self, val: u64, len: u32) {
        if len == 0 {
            return;
        }
        self.acc |= (val & ((1u64 << len) - 1)) << self.n;
        self.n += len;
        while self.n >= 8 {
            self.out.push((self.acc & 0xFF) as u8);
            self.acc >>= 8;
            self.n -= 8;
        }
    }
    /// Huffman 码按 MSB 优先书写，需要先逆序再按 LSB 写入。
    fn huff(&mut self, code: u32, len: u32) {
        self.put(reverse_bits(code, len) as u64, len);
    }
    fn align(&mut self) {
        if self.n > 0 {
            let pad = 8 - self.n;
            self.put(0, pad);
        }
    }
    fn finish(mut self) -> Vec<u8> {
        self.align();
        self.out
    }
    /// 不做字节对齐，返回已写入的字节与"有效的最高位"位数，便于把多段位流拼成一条。
    fn into_bits(mut self) -> (Vec<u8>, usize) {
        let bits = self.out.len() * 8 + self.n as usize;
        if self.n > 0 {
            // 剩下的不足 8 位也要落到最后一个字节里（不做对齐填充）
            self.out.push((self.acc & 0xFF) as u8);
        }
        (self.out, bits)
    }
}

fn reverse_bits(code: u32, len: u32) -> u32 {
    let mut r = 0;
    for i in 0..len {
        r |= ((code >> i) & 1) << (len - 1 - i);
    }
    r
}

/// 固定 Huffman 表中某个符号对应的 (code, bit length)，code 为 MSB 优先。
fn fixed_code(sym: u16) -> (u32, u32) {
    match sym {
        0..=143 => (0x30 + sym as u32, 8),
        144..=255 => (0x190 + sym as u32 - 144, 9),
        256..=279 => (sym as u32 - 256, 7),
        _ => (0xC0 + sym as u32 - 280, 8),
    }
}

/// 固定 Huffman 表的码长（符号 → 位数）。
fn fixed_len(sym: u16) -> u32 {
    match sym {
        0..=143 => 8,
        144..=255 => 9,
        256..=279 => 7,
        _ => 8,
    }
}

#[derive(Clone, Copy)]
enum Token {
    Lit(u8),
    Match { len: usize, dist: usize },
}

fn len_index(len: usize) -> usize {
    let mut idx = 0usize;
    for k in (0..LEN_BASE.len()).rev() {
        if len >= LEN_BASE[k] as usize {
            idx = k;
            break;
        }
    }
    idx
}

fn dist_index(dist: usize) -> usize {
    let mut idx = 0usize;
    for k in (0..DIST_BASE.len()).rev() {
        if dist >= DIST_BASE[k] as usize {
            idx = k;
            break;
        }
    }
    idx
}

const HASH_BITS: u32 = 15;
const HASH_SIZE: usize = 1 << HASH_BITS;
const MAX_CHAIN: usize = 64;
const WINDOW: usize = 32768;
const MIN_MATCH: usize = 3;
const MAX_MATCH: usize = 258;

fn hash3(d: &[u8], i: usize) -> usize {
    let v = (d[i] as u32) | ((d[i + 1] as u32) << 8) | ((d[i + 2] as u32) << 16);
    (v.wrapping_mul(2_654_435_761) >> (32 - HASH_BITS)) as usize
}

/// 第一遍：只找匹配，先把符号序列攒下来（动态 Huffman 需要先统计频率）。
fn lz77(data: &[u8]) -> Vec<Token> {
    let mut out = Vec::with_capacity(data.len() / 3 + 16);
    let mut head = vec![u32::MAX; HASH_SIZE];
    let mut prev = vec![u32::MAX; data.len()];
    let mut i = 0usize;
    while i < data.len() {
        let mut best_len = 0usize;
        let mut best_dist = 0usize;
        if i + MIN_MATCH <= data.len() {
            let h = hash3(data, i);
            let mut cand = head[h];
            let mut chain = 0;
            while cand != u32::MAX && chain < MAX_CHAIN {
                let c = cand as usize;
                let dist = i - c;
                if dist > WINDOW {
                    cand = prev[c];
                    chain += 1;
                    continue;
                }
                let maxlen = (data.len() - i).min(MAX_MATCH);
                let mut l = 0;
                while l < maxlen && data[c + l] == data[i + l] {
                    l += 1;
                }
                if l > best_len {
                    best_len = l;
                    best_dist = dist;
                    if l >= MAX_MATCH {
                        break;
                    }
                }
                cand = prev[c];
                chain += 1;
            }
        }
        if best_len >= MIN_MATCH {
            out.push(Token::Match { len: best_len, dist: best_dist });
            for k in 0..best_len {
                let q = i + k;
                if q + MIN_MATCH <= data.len() {
                    let h = hash3(data, q);
                    prev[q] = head[h];
                    head[h] = q as u32;
                }
            }
            i += best_len;
        } else {
            out.push(Token::Lit(data[i]));
            if i + MIN_MATCH <= data.len() {
                let h = hash3(data, i);
                prev[i] = head[h];
                head[h] = i as u32;
            }
            i += 1;
        }
    }
    out
}

/// 由频率表生成"长度受限"的 Huffman 码长（max_bits ≤ 15）。
///
/// 先建普通 Huffman 树拿长度，再用 zlib 的 Kraf 溢出修复法把超过上限的
/// 码字压回上限：每次把一个叶子从 `bits` 层挪到 `bits+1` 层（同时拿走一个
/// 最深的叶子），Kraft 和恰好少 1 个单位，叶子总数不变。
fn huffman_lengths(freq: &[u32], max_bits: u8) -> Vec<u8> {
    let n = freq.len();
    let mut lens = vec![0u8; n];
    let used: Vec<usize> = (0..n).filter(|&i| freq[i] > 0).collect();
    if used.is_empty() {
        return lens;
    }
    if used.len() == 1 {
        lens[used[0]] = 1;
        return lens;
    }
    // O(n²) 建树：n ≤ 288，比写堆简单也够快
    let mut weight: Vec<u64> = freq.iter().map(|&f| f as u64).collect();
    let mut parent: Vec<usize> = vec![usize::MAX; n * 2];
    let mut alive: Vec<bool> = vec![false; n * 2];
    let mut nodes = n;
    weight.resize(n * 2, 0);
    for &i in &used {
        alive[i] = true;
    }
    let mut remaining: Vec<usize> = used.clone();
    while remaining.len() > 1 {
        // 找两个最小的
        let mut a = 0usize;
        let mut b = 0usize;
        let (mut wa, mut wb) = (u64::MAX, u64::MAX);
        for (k, &i) in remaining.iter().enumerate() {
            if weight[i] < wa {
                wb = wa;
                b = a;
                wa = weight[i];
                a = k;
            } else if weight[i] < wb {
                wb = weight[i];
                b = k;
            }
        }
        weight[nodes] = weight[remaining[a]] + weight[remaining[b]];
        parent[remaining[a]] = nodes;
        parent[remaining[b]] = nodes;
        alive[nodes] = true;
        let (first, second) = if a > b { (b, a) } else { (a, b) };
        remaining.remove(second);
        remaining.remove(first);
        remaining.push(nodes);
        nodes += 1;
    }
    for &i in &used {
        let mut d = 0u8;
        let mut cur = i;
        while parent[cur] != usize::MAX {
            cur = parent[cur];
            d += 1;
        }
        lens[i] = d.max(1);
    }
    // ---- Kraft 修复：把超长码字压到 max_bits 后，用"挪叶子"的方式把
    // Kraft 和拉回正好 1（否则码不完整，标准解码器会判为损坏）。
    let mb = max_bits as usize;
    let mut cnt = vec![0i64; mb + 1];
    let mut long_leaves = 0i64;
    for &i in &used {
        let l = lens[i] as usize;
        if l > mb {
            cnt[mb] += 1;
            long_leaves += 1;
        } else {
            cnt[l] += 1;
        }
    }
    // Kraft 和（单位 2^-mb）
    let mut kraft: i64 = 0;
    for bits in 1..=mb {
        kraft += cnt[bits] << (mb - bits);
    }
    let excess = kraft - (1i64 << mb);
    let mut repair = excess.max(0);
    if repair == 0 && kraft < (1i64 << mb) {
        // 不完整：把最浅的叶子劈成两半补满（很少发生，但必须保证完整性）
        let mut bits = 1usize;
        while bits < mb && cnt[bits] == 0 {
            bits += 1;
        }
        while kraft < (1i64 << mb) && cnt[bits] > 0 {
            cnt[bits] -= 1;
            cnt[bits + 1] += 2;
            kraft += 1;
            bits = bits.saturating_sub(1).max(1);
            let mut b2 = bits;
            while b2 < mb && cnt[b2] == 0 {
                b2 += 1;
            }
            bits = b2;
        }
    }
    while repair > 0 && cnt[mb] > 0 {
        let mut bits = mb - 1;
        while bits > 0 && cnt[bits] == 0 {
            bits -= 1;
        }
        if bits == 0 {
            break;
        }
        cnt[bits] -= 1;
        cnt[bits + 1] += 2;
        cnt[mb] -= 1;
        repair -= 1;
    }
    let _ = long_leaves;
    // ---- 按频率重排：低频拿长码
    let mut syms = used.clone();
    syms.sort_by_key(|&i| (freq[i], i));
    let mut idx = 0usize;
    for bits in (1..=mb).rev() {
        for _ in 0..cnt[bits] {
            if idx < syms.len() {
                lens[syms[idx]] = bits as u8;
                idx += 1;
            }
        }
    }
    lens
}

/// 规范 Huffman 码（code 为 MSB 优先，写入时由 `BitWriter::huff` 逆序）。
fn canonical_codes(lengths: &[u8]) -> Vec<(u32, u32)> {
    let mut bl_count = [0u32; 16];
    for &l in lengths {
        if l > 0 {
            bl_count[l as usize] += 1;
        }
    }
    let mut next_code = [0u32; 16];
    let mut code = 0u32;
    for bits in 1..16 {
        code = (code + bl_count[bits - 1]) << 1;
        next_code[bits] = code;
    }
    let mut out = vec![(0u32, 0u32); lengths.len()];
    for (sym, &l) in lengths.iter().enumerate() {
        if l > 0 {
            out[sym] = (next_code[l as usize], l as u32);
            next_code[l as usize] += 1;
        }
    }
    out
}

/// 码长表本身的 RLE 编码（符号 16/17/18）。
fn rle_code_lengths(lens: &[u8]) -> Vec<(u8, u8, u8)> {
    let mut out: Vec<(u8, u8, u8)> = Vec::new();
    let mut i = 0usize;
    while i < lens.len() {
        let v = lens[i];
        let mut run = 1usize;
        while i + run < lens.len() && lens[i + run] == v {
            run += 1;
        }
        if v == 0 {
            let mut left = run;
            while left >= 11 {
                let take = left.min(138);
                out.push((18, 7, (take - 11) as u8));
                left -= take;
            }
            if left >= 3 {
                out.push((17, 3, (left - 3) as u8));
                left = 0;
            }
            for _ in 0..left {
                out.push((0, 0, 0));
            }
        } else {
            out.push((v, 0, 0));
            let mut left = run - 1;
            while left >= 3 {
                let take = left.min(6);
                out.push((16, 2, (take - 3) as u8));
                left -= take;
            }
            for _ in 0..left {
                out.push((v, 0, 0));
            }
        }
        i += run;
    }
    out
}

const CL_ORDER: [usize; 19] = [16, 17, 18, 0, 8, 7, 9, 6, 10, 5, 11, 4, 12, 3, 13, 2, 14, 1, 15];

struct BlockPlan {
    lit: Vec<u8>,
    dist: Vec<u8>,
    lit_codes: Vec<(u32, u32)>,
    dist_codes: Vec<(u32, u32)>,
    cl_rle: Vec<(u8, u8, u8)>,
    cl_codes: Vec<(u32, u32)>,
    hlit: usize,
    hdist: usize,
    hclen: usize,
    bits: u64,
}

/// 统计符号频率并规划一个动态 Huffman 块；返回 None 表示这堆数据不值得用动态表。
fn plan_dynamic(tokens: &[Token]) -> Option<BlockPlan> {
    let mut lit_freq = vec![0u32; 288];
    let mut dist_freq = vec![0u32; 30];
    for t in tokens {
        match *t {
            Token::Lit(b) => lit_freq[b as usize] += 1,
            Token::Match { len, dist } => {
                lit_freq[257 + len_index(len)] += 1;
                dist_freq[dist_index(dist)] += 1;
            }
        }
    }
    lit_freq[256] += 1; // 块结束符
    let nlit = (257..=288).rev().find(|&s| lit_freq[s - 1] > 0).unwrap_or(257);
    let ndist = if dist_freq.iter().all(|&f| f == 0) {
        dist_freq[0] = 1;
        1
    } else {
        (1..=30).rev().find(|&s| dist_freq[s - 1] > 0).unwrap_or(1)
    };
    let lit = huffman_lengths(&lit_freq[..nlit], 15);
    let dist = huffman_lengths(&dist_freq[..ndist], 15);
    if lit.iter().filter(|&&l| l > 0).count() < 2 {
        return None;
    }
    let mut all: Vec<u8> = Vec::with_capacity(nlit + ndist);
    all.extend_from_slice(&lit);
    all.extend_from_slice(&dist);
    let cl_rle = rle_code_lengths(&all);
    let mut cl_freq = vec![0u32; 19];
    for &(s, _, _) in &cl_rle {
        cl_freq[s as usize] += 1;
    }
    let cl = huffman_lengths(&cl_freq, 7);
    let hclen = CL_ORDER
        .iter()
        .rposition(|&s| cl[s] > 0)
        .map(|p| p + 1)
        .unwrap_or(4)
        .max(4);
    // 估算位数：表头 + 符号
    let mut bits: u64 = 3 + 5 + 5 + 4 + 3 * hclen as u64;
    for &(s, eb, _) in &cl_rle {
        bits += cl[s as usize] as u64 + eb as u64;
    }
    for (s, &f) in lit_freq.iter().enumerate() {
        if f > 0 {
            bits += f as u64 * lit[s] as u64;
        }
    }
    for (s, &f) in dist_freq.iter().enumerate() {
        if f > 0 {
            bits += f as u64 * dist[s] as u64;
        }
    }
    for t in tokens {
        if let Token::Match { len, dist } = *t {
            bits += LEN_EXTRA[len_index(len)] as u64;
            bits += DIST_EXTRA[dist_index(dist)] as u64;
        }
    }
    Some(BlockPlan {
        lit_codes: canonical_codes(&lit),
        dist_codes: canonical_codes(&dist),
        cl_codes: canonical_codes(&cl),
        cl_rle,
        lit,
        dist,
        hlit: nlit,
        hdist: ndist,
        hclen,
        bits,
    })
}

fn fixed_cost(tokens: &[Token]) -> u64 {
    let mut bits = 3u64;
    for t in tokens {
        match *t {
            Token::Lit(b) => bits += fixed_len(b as u16) as u64,
            Token::Match { len, dist } => {
                bits += fixed_len(257 + len_index(len) as u16) as u64;
                bits += 5 + LEN_EXTRA[len_index(len)] as u64 + DIST_EXTRA[dist_index(dist)] as u64;
            }
        }
    }
    bits + fixed_len(256) as u64
}

fn write_tokens(w: &mut BitWriter, tokens: &[Token], lit: &[(u32, u32)], dist: &[(u32, u32)]) {
    for t in tokens {
        match *t {
            Token::Lit(b) => {
                let (c, l) = lit[b as usize];
                w.huff(c, l);
            }
            Token::Match { len, dist: d } => {
                let li = len_index(len);
                let (c, l) = lit[257 + li];
                w.huff(c, l);
                if LEN_EXTRA[li] > 0 {
                    w.put((len - LEN_BASE[li] as usize) as u64, LEN_EXTRA[li] as u32);
                }
                let di = dist_index(d);
                let (c, l) = dist[di];
                w.huff(c, l);
                if DIST_EXTRA[di] > 0 {
                    w.put((d - DIST_BASE[di] as usize) as u64, DIST_EXTRA[di] as u32);
                }
            }
        }
    }
    let (c, l) = lit[256];
    w.huff(c, l);
}

/// 写一个块：数据量小或动态表不划算时退回固定 Huffman。
fn deflate_block(data: &[u8], last_block: bool, w: &mut BitWriter) {
    let tokens = lz77(data);
    let dynamic = plan_dynamic(&tokens);
    let use_dyn = dynamic.as_ref().map(|p| p.bits < fixed_cost(&tokens)).unwrap_or(false);
    match (use_dyn, dynamic) {
        (true, Some(p)) => {
            w.put(last_block as u64, 1);
            w.put(2, 2); // BTYPE = 10（动态 Huffman）
            w.put((p.hlit - 257) as u64, 5);
            w.put((p.hdist - 1) as u64, 5);
            w.put((p.hclen - 4) as u64, 4);
            for i in 0..p.hclen {
                w.put(p.cl_codes[CL_ORDER[i]].1 as u64, 3);
            }
            for &(s, eb, ev) in &p.cl_rle {
                let (c, l) = p.cl_codes[s as usize];
                w.huff(c, l);
                if eb > 0 {
                    w.put(ev as u64, eb as u32);
                }
            }
            let _ = (&p.lit, &p.dist);
            write_tokens(w, &tokens, &p.lit_codes, &p.dist_codes);
        }
        _ => {
            w.put(last_block as u64, 1);
            w.put(1, 2); // BTYPE = 01（固定 Huffman）
            let lit: Vec<(u32, u32)> = (0..288u16).map(|s| fixed_code(s)).collect();
            let dist: Vec<(u32, u32)> = (0..30u32).map(|s| (s, 5)).collect();
            write_tokens(w, &tokens, &lit, &dist);
        }
    }
}

/// 原始 deflate 流（单个固定 Huffman 块）。
pub fn deflate(data: &[u8]) -> Vec<u8> {
    let mut w = BitWriter::new();
    deflate_block(data, true, &mut w);
    w.finish()
}

/// 多线程 deflate：把数据切成 n 段，各自压成一个独立的固定 Huffman 块，
/// 再按位精确拼接成一条合法 deflate 流（块之间不需要字节对齐）。
/// 由于每段用自己的 LZ77 窗口，压缩率会比单块略低，块越大损失越小。
pub fn deflate_parallel(data: &[u8], threads: usize) -> Vec<u8> {
    let n = threads.max(1);
    if n <= 1 || data.len() < 1 << 18 {
        return deflate(data);
    }
    let chunk = data.len().div_ceil(n);
    let parts: Vec<(Vec<u8>, usize)> = std::thread::scope(|s| {
        let mut hs = Vec::new();
        let mut start = 0usize;
        let mut idx = 0usize;
        while start < data.len() {
            let end = (start + chunk).min(data.len());
            let seg = &data[start..end];
            let last = end == data.len();
            hs.push(s.spawn(move || {
                let mut w = BitWriter::new();
                deflate_block(seg, last, &mut w);
                w.into_bits()
            }));
            start = end;
            idx += 1;
        }
        let _ = idx;
        hs.into_iter().map(|h| h.join().unwrap()).collect()
    });
    let total_bytes: usize = parts.iter().map(|p| p.0.len()).sum();
    let mut w = BitWriter::new();
    w.out.reserve(total_bytes);
    for (bytes, bits) in parts {
        let full = bits / 8;
        for &b in &bytes[..full] {
            w.put(b as u64, 8);
        }
        let rem = bits % 8;
        if rem > 0 {
            w.put((bytes[full] & ((1 << rem) - 1)) as u64, rem as u32);
        }
    }
    w.finish()
}

/// 多线程版 zlib 包装。
pub fn zlib_compress_parallel(data: &[u8], threads: usize) -> Vec<u8> {
    let mut out = Vec::with_capacity(data.len() / 2 + 64);
    out.push(0x78);
    out.push(0x01);
    out.extend_from_slice(&deflate_parallel(data, threads));
    out.extend_from_slice(&adler32(data).to_be_bytes());
    out
}

pub fn zlib_compress(data: &[u8]) -> Vec<u8> {
    let mut out = Vec::with_capacity(data.len() / 2 + 64);
    out.push(0x78);
    out.push(0x01); // 无预设字典，压缩级别标志，0x7801 % 31 == 0
    out.extend_from_slice(&deflate(data));
    out.extend_from_slice(&adler32(data).to_be_bytes());
    out
}

// ---------------------------------------------------------------- inflate

struct BitReader<'a> {
    d: &'a [u8],
    pos: usize,
    acc: u64,
    nbits: u32,
}

impl<'a> BitReader<'a> {
    fn new(d: &'a [u8]) -> Self {
        BitReader { d, pos: 0, acc: 0, nbits: 0 }
    }
    fn bits(&mut self, n: u32) -> Result<u32, String> {
        if n == 0 {
            return Ok(0);
        }
        while self.nbits < n {
            if self.pos >= self.d.len() {
                return Err("deflate: 数据意外结束".into());
            }
            self.acc |= (self.d[self.pos] as u64) << self.nbits;
            self.pos += 1;
            self.nbits += 8;
        }
        let v = (self.acc & ((1u64 << n) - 1)) as u32;
        self.acc >>= n;
        self.nbits -= n;
        Ok(v)
    }
    fn align_byte(&mut self) {
        let drop = self.nbits % 8;
        self.acc >>= drop;
        self.nbits -= drop;
    }
}

struct Huff {
    count: [u16; 16],
    symbol: Vec<u16>,
}

fn build_huff(lengths: &[u8]) -> Result<Huff, String> {
    let mut count = [0u16; 16];
    for &l in lengths {
        if l as usize >= 16 {
            return Err("deflate: Huffman 码长越界".into());
        }
        count[l as usize] += 1;
    }
    count[0] = 0;
    let mut offs = [0u16; 16];
    for i in 1..16 {
        offs[i] = offs[i - 1] + count[i - 1];
    }
    let mut symbol = vec![0u16; lengths.len()];
    for (s, &l) in lengths.iter().enumerate() {
        if l != 0 {
            symbol[offs[l as usize] as usize] = s as u16;
            offs[l as usize] += 1;
        }
    }
    Ok(Huff { count, symbol })
}

impl Huff {
    fn decode(&self, br: &mut BitReader) -> Result<u16, String> {
        let mut code = 0i32;
        let mut first = 0i32;
        let mut index = 0i32;
        for len in 1..16 {
            code |= br.bits(1)? as i32;
            let count = self.count[len] as i32;
            if code - first < count {
                let i = index + (code - first);
                if i < 0 || i as usize >= self.symbol.len() {
                    return Err("deflate: Huffman 符号索引越界".into());
                }
                return Ok(self.symbol[i as usize]);
            }
            index += count;
            first = (first + count) << 1;
            code <<= 1;
        }
        Err("deflate: 非法 Huffman 码".into())
    }
}

fn fixed_tables() -> (Huff, Huff) {
    let mut lit = [0u8; 288];
    for (i, slot) in lit.iter_mut().enumerate() {
        *slot = match i {
            0..=143 => 8,
            144..=255 => 9,
            256..=279 => 7,
            _ => 8,
        };
    }
    let dist = [5u8; 30];
    (build_huff(&lit).unwrap(), build_huff(&dist).unwrap())
}

fn dynamic_tables(br: &mut BitReader) -> Result<(Huff, Huff), String> {
    const ORDER: [usize; 19] =
        [16, 17, 18, 0, 8, 7, 9, 6, 10, 5, 11, 4, 12, 3, 13, 2, 14, 1, 15];
    let hlit = br.bits(5)? as usize + 257;
    let hdist = br.bits(5)? as usize + 1;
    let hclen = br.bits(4)? as usize + 4;
    let mut cl = [0u8; 19];
    for i in 0..hclen {
        cl[ORDER[i]] = br.bits(3)? as u8;
    }
    let clh = build_huff(&cl)?;
    let total = hlit + hdist;
    let mut lengths = vec![0u8; total];
    let mut i = 0usize;
    while i < total {
        let sym = clh.decode(br)?;
        match sym {
            0..=15 => {
                lengths[i] = sym as u8;
                i += 1;
            }
            16 => {
                if i == 0 {
                    return Err("deflate: 重复码没有前值".into());
                }
                let prev = lengths[i - 1];
                let rep = 3 + br.bits(2)? as usize;
                for _ in 0..rep {
                    if i >= total {
                        break;
                    }
                    lengths[i] = prev;
                    i += 1;
                }
            }
            17 => {
                let rep = 3 + br.bits(3)? as usize;
                i = (i + rep).min(total);
            }
            18 => {
                let rep = 11 + br.bits(7)? as usize;
                i = (i + rep).min(total);
            }
            _ => return Err("deflate: 非法码长符号".into()),
        }
    }
    let lit = build_huff(&lengths[..hlit])?;
    let dist = build_huff(&lengths[hlit..])?;
    Ok((lit, dist))
}

fn inflate_block(
    br: &mut BitReader,
    out: &mut Vec<u8>,
    lit: &Huff,
    dist: &Huff,
) -> Result<(), String> {
    loop {
        let sym = lit.decode(br)?;
        if sym < 256 {
            out.push(sym as u8);
        } else if sym == 256 {
            return Ok(());
        } else {
            let idx = (sym - 257) as usize;
            if idx >= LEN_BASE.len() {
                return Err("deflate: 非法长度符号".into());
            }
            let extra = LEN_EXTRA[idx] as u32;
            let len = LEN_BASE[idx] as usize + if extra > 0 { br.bits(extra)? as usize } else { 0 };
            let dsym = dist.decode(br)? as usize;
            if dsym >= DIST_BASE.len() {
                return Err("deflate: 非法距离符号".into());
            }
            let dextra = DIST_EXTRA[dsym] as u32;
            let d = DIST_BASE[dsym] as usize
                + if dextra > 0 { br.bits(dextra)? as usize } else { 0 };
            if d == 0 || d > out.len() {
                return Err("deflate: 回溯距离越界".into());
            }
            let start = out.len() - d;
            for k in 0..len {
                let b = out[start + k];
                out.push(b);
            }
        }
    }
}

/// 原始 deflate 流解压。
pub fn inflate(data: &[u8]) -> Result<Vec<u8>, String> {
    let mut br = BitReader::new(data);
    let mut out: Vec<u8> = Vec::new();
    loop {
        let last = br.bits(1)?;
        let btype = br.bits(2)?;
        match btype {
            0 => {
                br.align_byte();
                let len = br.bits(16)? as usize;
                let _nlen = br.bits(16)?;
                for _ in 0..len {
                    out.push(br.bits(8)? as u8);
                }
            }
            1 => {
                let (lit, dist) = fixed_tables();
                inflate_block(&mut br, &mut out, &lit, &dist)?;
            }
            2 => {
                let (lit, dist) = dynamic_tables(&mut br)?;
                inflate_block(&mut br, &mut out, &lit, &dist)?;
            }
            _ => return Err("deflate: 非法块类型".into()),
        }
        if last == 1 {
            break;
        }
        if out.len() > 256 * 1024 * 1024 {
            return Err("deflate: 输出过大".into());
        }
    }
    Ok(out)
}

pub fn zlib_decompress(data: &[u8]) -> Result<Vec<u8>, String> {
    if data.len() < 6 {
        return Err("zlib: 数据过短".into());
    }
    let cmf = data[0];
    let flg = data[1];
    if cmf & 0x0F != 8 || ((cmf as u32) * 256 + flg as u32) % 31 != 0 {
        return Err("zlib: 头部校验失败".into());
    }
    if flg & 0x20 != 0 {
        return Err("zlib: 不支持预设字典".into());
    }
    let body = &data[2..data.len() - 4];
    inflate(body)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn roundtrip_simple() {
        let data = b"hello hello hello hello world world world 0123456789 abcabcabcabc";
        let z = zlib_compress(data);
        assert_eq!(zlib_decompress(&z).unwrap(), data);
    }

    #[test]
    fn roundtrip_repetitive() {
        let mut data = Vec::new();
        for i in 0..5000 {
            data.extend_from_slice(format!("line {} of a fake text file\n", i).as_bytes());
        }
        let z = zlib_compress(&data);
        assert_eq!(zlib_decompress(&z).unwrap(), data);
    }
}
