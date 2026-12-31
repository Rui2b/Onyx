//! 自研基线 JPEG（JFIF）解码器：Huffman + 反量化 + 8×8 IDCT + 色度上采样。
//!
//! 只处理 SOF0/SOF1（基线、扩展顺序）；渐进式（SOF2）直接报错，不静默给错图。

use crate::png::Bitmap;

const ZIGZAG: [usize; 64] = [
    0, 1, 8, 16, 9, 2, 3, 10, 17, 24, 32, 25, 18, 11, 4, 5, 12, 19, 26, 33, 40, 48, 41, 34, 27, 20, 13, 6, 7, 14,
    21, 28, 35, 42, 49, 56, 57, 50, 43, 36, 29, 22, 15, 23, 30, 37, 44, 51, 58, 59, 52, 45, 38, 31, 39, 46, 53, 60,
    61, 54, 47, 55, 62, 63,
];

#[derive(Clone, Default)]
struct Huff {
    counts: [u32; 17],
    mincode: [i32; 17],
    maxcode: [i32; 17],
    valptr: [i32; 17],
    vals: Vec<u8>,
}

impl Huff {
    fn build(counts: [u32; 17], vals: Vec<u8>) -> Huff {
        let mut h = Huff { counts, ..Huff::default() };
        let mut code = 0i32;
        let mut k = 0i32;
        for l in 1..=16 {
            let n = h.counts[l] as i32;
            if n > 0 {
                h.mincode[l] = code;
                h.valptr[l] = k;
                code += n;
                k += n;
            }
            h.maxcode[l] = if n > 0 { h.mincode[l] + n - 1 } else { -1 };
            code <<= 1;
        }
        h.vals = vals;
        h
    }

    fn decode(&self, br: &mut BitReader) -> Result<u8, String> {
        let mut code = 0i32;
        for l in 1..=16 {
            code = (code << 1) | br.bit()? as i32;
            if code <= self.maxcode[l] {
                let idx = (self.valptr[l] + code - self.mincode[l]) as usize;
                return self.vals.get(idx).copied().ok_or_else(|| "JPEG Huffman 表越界".to_string());
            }
        }
        Err("JPEG Huffman 码字非法".into())
    }
}

struct BitReader<'a> {
    data: &'a [u8],
    pos: usize,
    buf: u32,
    cnt: u32,
    restart: bool,
    eof: bool,
}

impl<'a> BitReader<'a> {
    fn new(data: &'a [u8]) -> Self {
        BitReader { data, pos: 0, buf: 0, cnt: 0, restart: false, eof: false }
    }

    /// 读一个熵编码字节，处理 0xFF00 转义、RSTn 与 EOI。
    /// 遇到 RST/EOI/其它标记时只记录状态并消费掉标记，不返回假字节。
    fn next_byte(&mut self) -> Option<u8> {
        if self.pos >= self.data.len() {
            self.eof = true;
            return None;
        }
        let b = self.data[self.pos];
        if b == 0xFF {
            let n = match self.data.get(self.pos + 1) {
                Some(&n) => n,
                None => {
                    self.pos += 1;
                    self.eof = true;
                    return None;
                }
            };
            self.pos += 2;
            match n {
                0x00 => Some(0xFF),
                0xFF => {
                    // 填充用的 FF 字节，不算标记
                    self.pos -= 1;
                    self.next_byte()
                }
                0xD0..=0xD7 => {
                    self.restart = true;
                    None
                }
                0xD9 => {
                    self.eof = true;
                    None
                }
                _ => {
                    // 扫描段内遇到其他标记：熵数据到此结束
                    self.eof = true;
                    None
                }
            }
        } else {
            self.pos += 1;
            Some(b)
        }
    }

    fn fill(&mut self) {
        // 只把真实存在的熵编码字节填进缓冲；碰到 RST/EOI 立刻停，
        // 绝不能补 0（补出来的位会被当成 Huffman 码字，带 DRI 重启间隔的
        // JPEG 正是这样在每 N 个 MCU 之后报「Huffman 码字非法」）。
        while self.cnt <= 24 && !self.restart && !self.eof {
            match self.next_byte() {
                Some(b) => {
                    self.buf |= (b as u32) << (24 - self.cnt);
                    self.cnt += 8;
                }
                None => break,
            }
        }
    }

    fn bit(&mut self) -> Result<u32, String> {
        if self.cnt == 0 {
            self.fill();
            if self.cnt == 0 {
                return Err("JPEG 熵数据提前结束".into());
            }
        }
        let b = (self.buf >> 31) & 1;
        self.buf <<= 1;
        self.cnt -= 1;
        Ok(b)
    }

    fn bits(&mut self, n: u32) -> Result<u32, String> {
        let mut v = 0u32;
        for _ in 0..n {
            v = (v << 1) | self.bit()?;
        }
        Ok(v)
    }

    fn extend(&mut self, n: u32) -> Result<i32, String> {
        if n == 0 {
            return Ok(0);
        }
        let v = self.bits(n)? as i32;
        Ok(if v < (1 << (n - 1)) { v - (1 << n) + 1 } else { v })
    }

    fn clear_bits(&mut self) {
        self.buf = 0;
        self.cnt = 0;
    }

    /// 每个重启间隔结束：丢掉填充位，并把 RST 标记同步掉。
    /// 标记可能在预读时已经消费（restart=true），也可能还停在 pos 处（预读刚好停在它前面）。
    fn sync_restart(&mut self) {
        self.clear_bits();
        if self.restart {
            self.restart = false;
            return;
        }
        while self.pos + 1 < self.data.len() && self.data[self.pos] == 0xFF {
            let n = self.data[self.pos + 1];
            if n == 0xFF {
                self.pos += 1;
                continue;
            }
            if (0xD0..=0xD7).contains(&n) {
                self.pos += 2;
            }
            break;
        }
    }
}

struct Comp {
    id: u8,
    h: usize,
    v: usize,
    tq: usize,
    td: usize,
    ta: usize,
    pred: i32,
    plane: Vec<u8>,
    stride: usize,
    /// 渐进式用：块网格与量化后的整数系数（bw*bh*64，块内 zigzag 序）
    bw: usize,
    bh: usize,
    coef: Vec<i32>,
}

pub fn decode(data: &[u8]) -> Result<Bitmap, String> {
    if data.len() < 4 || data[0] != 0xFF || data[1] != 0xD8 {
        return Err("不是 JPEG 文件".into());
    }
    let mut qt = [[0u16; 64]; 4];
    let mut dc_tab: [Option<Huff>; 4] = Default::default();
    let mut ac_tab: [Option<Huff>; 4] = Default::default();
    let mut width = 0usize;
    let mut height = 0usize;
    let mut comps: Vec<Comp> = Vec::new();
    let mut restart_interval = 0usize;
    let mut progressive = false;
    let mut pos = 2usize;

    while pos + 4 <= data.len() {
        if data[pos] != 0xFF {
            pos += 1;
            continue;
        }
        let marker = data[pos + 1];
        pos += 2;
        match marker {
            0xD8 => {}
            0xD9 => {
                if progressive {
                    break;
                }
            }
            0x01 | 0xD0..=0xD7 => {}
            _ => {
                if pos + 2 > data.len() {
                    break;
                }
                let len = ((data[pos] as usize) << 8 | data[pos + 1] as usize).saturating_sub(2);
                let seg = &data[(pos + 2).min(data.len())..(pos + 2 + len).min(data.len())];
                match marker {
                    0xC0 | 0xC1 | 0xC2 => {
                        progressive = marker == 0xC2;
                        if seg.len() < 6 {
                            return Err("JPEG SOF 段损坏".into());
                        }
                        let prec = seg[0];
                        if prec != 8 {
                            return Err(format!("暂不支持 {prec} 位精度 JPEG"));
                        }
                        height = (seg[1] as usize) << 8 | seg[2] as usize;
                        width = (seg[3] as usize) << 8 | seg[4] as usize;
                        let n = seg[5] as usize;
                        comps.clear();
                        for i in 0..n {
                            let o = 6 + i * 3;
                            if o + 2 >= seg.len() {
                                return Err("JPEG 分量表损坏".into());
                            }
                            comps.push(Comp {
                                id: seg[o],
                                h: (seg[o + 1] >> 4) as usize,
                                v: (seg[o + 1] & 15) as usize,
                                tq: seg[o + 2] as usize,
                                td: 0,
                                ta: 0,
                                pred: 0,
                                plane: Vec::new(),
                                stride: 0,
                                bw: 0,
                                bh: 0,
                                coef: Vec::new(),
                            });
                        }
                    }
                    0xC3 | 0xC5..=0xC7 | 0xC9..=0xCB | 0xCD..=0xCF => {
                        return Err("暂不支持无损/算术编码 JPEG".into())
                    }
                    0xC4 => {
                        let mut p = 0usize;
                        while p + 17 <= seg.len() {
                            let tc = seg[p] >> 4;
                            let th = (seg[p] & 15) as usize;
                            let mut counts = [0u32; 17];
                            for l in 1..=16 {
                                counts[l] = seg[p + l] as u32;
                            }
                            p += 17;
                            let total: u32 = (1..=16).map(|l| counts[l]).sum();
                            if p + total as usize > seg.len() {
                                return Err("JPEG DHT 段损坏".into());
                            }
                            let vals = seg[p..p + total as usize].to_vec();
                            p += total as usize;
                            let h = Huff::build(counts, vals);
                            if th < 4 {
                                if tc == 0 {
                                    dc_tab[th] = Some(h);
                                } else {
                                    ac_tab[th] = Some(h);
                                }
                            }
                        }
                    }
                    0xDB => {
                        let mut p = 0usize;
                        while p + 1 < seg.len() {
                            let pq = seg[p] >> 4;
                            let tq = (seg[p] & 15) as usize;
                            p += 1;
                            if tq >= 4 {
                                return Err("JPEG 量化表编号非法".into());
                            }
                            for i in 0..64 {
                                let v = if pq == 0 {
                                    if p + i * 1 >= seg.len() {
                                        0
                                    } else {
                                        seg[p + i] as u16
                                    }
                                } else {
                                    let o = p + i * 2;
                                    if o + 1 >= seg.len() {
                                        0
                                    } else {
                                        (seg[o] as u16) << 8 | seg[o + 1] as u16
                                    }
                                };
                                qt[tq][ZIGZAG[i]] = v;
                            }
                            p += if pq == 0 { 64 } else { 128 };
                        }
                    }
                    0xDD => {
                        if seg.len() >= 2 {
                            restart_interval = (seg[0] as usize) << 8 | seg[1] as usize;
                        }
                    }
                    0xDA => {
                        // 扫描头：绑定分量与 Huffman 表
                        if seg.is_empty() {
                            return Err("JPEG SOS 段损坏".into());
                        }
                        let ns = seg[0] as usize;
                        for i in 0..ns {
                            let o = 1 + i * 2;
                            if o + 1 >= seg.len() {
                                return Err("JPEG SOS 分量表损坏".into());
                            }
                            let cid = seg[o];
                            let t = seg[o + 1];
                            if let Some(c) = comps.iter_mut().find(|c| c.id == cid) {
                                c.td = (t >> 4) as usize;
                                c.ta = (t & 15) as usize;
                            }
                        }
                        if comps.is_empty() || width == 0 || height == 0 {
                            return Err("JPEG 缺少 SOF".into());
                        }
                        let entropy_start = pos + 2 + len;
                        if entropy_start >= data.len() {
                            return Err("JPEG 缺少扫描数据".into());
                        }
                        // 渐进式：Ss/Se/Ah/Al 跟在分量表后面
                        let ns = seg[0] as usize;
                        let (mut ss, mut se, mut ah, mut al) = (0usize, 63usize, 0u32, 0u32);
                        if progressive {
                            let o = 1 + ns * 2;
                            if o + 3 <= seg.len() {
                                ss = seg[o] as usize;
                                se = seg[o + 1] as usize;
                                ah = (seg[o + 2] >> 4) as u32;
                                al = (seg[o + 2] & 15) as u32;
                            }
                        }
                        if std::env::var("PRISM_JPEG_DEBUG").is_ok() {
                            eprintln!("[scan] ns={ns} ss={ss} se={se} ah={ah} al={al} progressive={progressive}");
                        }
                        let mut br = BitReader::new(&data[entropy_start..]);
                        if progressive {
                            let scan_ids: Vec<u8> =
                                (0..ns).map(|i| seg.get(1 + i * 2).copied().unwrap_or(0)).collect();
                            decode_prog_scan(
                                &mut br,
                                &mut comps,
                                &dc_tab,
                                &ac_tab,
                                &scan_ids,
                                width,
                                height,
                                restart_interval,
                                ss,
                                se,
                                ah,
                                al,
                            )?;
                            // 扫过一次熵数据后跳到下一个标记
                            let next = next_marker(data, entropy_start);
                            pos = next;
                            continue;
                        }
                        decode_scan(&mut br, &mut comps, &qt, &dc_tab, &ac_tab, width, height, restart_interval)?;
                        return finish(comps, width, height);
                    }
                    _ => {}
                }
                pos += 2 + len;
                continue;
            }
        }
    }
    if progressive {
        if comps.is_empty() || width == 0 || height == 0 {
            return Err("JPEG 缺少 SOF".into());
        }
        if comps.iter().any(|c| c.coef.is_empty()) {
            return Err("渐进式 JPEG 没有扫描数据".into());
        }
        if let Ok(path) = std::env::var("PRISM_JPEG_COEF") {
            let mut out: Vec<u8> = Vec::new();
            out.extend_from_slice(&(comps.len() as u32).to_le_bytes());
            for c in &comps {
                out.extend_from_slice(&(c.bw as u32).to_le_bytes());
                out.extend_from_slice(&(c.bh as u32).to_le_bytes());
            }
            for c in &comps {
                for v in &c.coef {
                    out.extend_from_slice(&v.to_le_bytes());
                }
            }
            let _ = std::fs::write(&path, out);
        }
        flatten_progressive(&mut comps, &qt);
        return finish(comps, width, height);
    }
    Err("JPEG 未找到可解码的扫描".into())
}

/// 熵编码段之后的下一个标记位置（跳过 0xFF00 填充与 RSTn）
fn next_marker(data: &[u8], mut i: usize) -> usize {
    while i + 1 < data.len() {
        if data[i] == 0xFF {
            let n = data[i + 1];
            if n != 0x00 && !(0xD0..=0xD7).contains(&n) {
                return i;
            }
            i += 2;
        } else {
            i += 1;
        }
    }
    data.len()
}

/// 渐进式：按 SOF 分配块网格与系数缓冲
fn alloc_progressive(comps: &mut [Comp], width: usize, height: usize) {
    let hmax = comps.iter().map(|c| c.h).max().unwrap_or(1).max(1);
    let vmax = comps.iter().map(|c| c.v).max().unwrap_or(1).max(1);
    for c in comps.iter_mut() {
        c.bw = (width * c.h + 8 * hmax - 1) / (8 * hmax);
        c.bh = (height * c.v + 8 * vmax - 1) / (8 * vmax);
        c.coef = vec![0i32; c.bw.max(1) * c.bh.max(1) * 64];
    }
}

/// 反量化 + IDCT，把系数缓冲铺成整幅分量平面
fn flatten_progressive(comps: &mut [Comp], qt: &[[u16; 64]; 4]) {
    let cos = build_cos();
    for c in comps.iter_mut() {
        c.stride = (c.bw * 8).max(1);
        c.plane = vec![128u8; c.stride * (c.bh * 8).max(1)];
        let mut coef = [0f32; 64];
        let mut px = [0u8; 64];
        let (bw, bh, stride) = (c.bw, c.bh, c.stride);
        let q = qt.get(c.tq).copied().unwrap_or([1u16; 64]);
        for by in 0..bh {
            for bx in 0..bw {
                let base = (by * bw + bx) * 64;
                for k in 0..64 {
                    coef[ZIGZAG[k]] = c.coef[base + k] as f32 * q[ZIGZAG[k]] as f32;
                }
                idct_block(&coef, &cos, &mut px);
                for y in 0..8 {
                    let row = (by * 8 + y) * stride + bx * 8;
                    if row + 8 <= c.plane.len() {
                        c.plane[row..row + 8].copy_from_slice(&px[y * 8..y * 8 + 8]);
                    }
                }
            }
        }
    }
}

/// 单个块在一次扫描里的解码（DC/AC、首扫/细化）
#[allow(clippy::too_many_arguments)]
fn prog_block(
    br: &mut BitReader,
    block: &mut [i32],
    dc: Option<&Huff>,
    ac: Option<&Huff>,
    ss: usize,
    se: usize,
    ah: u32,
    al: u32,
    pred: &mut i32,
    eobrun: &mut u32,
) -> Result<(), String> {
    if ss == 0 {
        if ah == 0 {
            let dc = dc.ok_or("JPEG 缺少 DC 表")?;
            let s = dc.decode(br)? as u32;
            let diff = br.extend(s)?;
            *pred += diff;
            block[0] = *pred << al;
        } else if br.bit()? != 0 {
            block[0] |= 1 << al;
        }
        if se == 0 {
            return Ok(());
        }
    }
    if ah == 0 {
        // 首次 AC 扫描
        if *eobrun > 0 {
            *eobrun -= 1;
            return Ok(());
        }
        let ac = ac.ok_or("JPEG 缺少 AC 表")?;
        let mut k = ss;
        while k <= se {
            let rs = ac.decode(br)?;
            let r = (rs >> 4) as usize;
            let s = (rs & 15) as u32;
            if s == 0 {
                if r < 15 {
                    *eobrun = (1u32 << r) - 1;
                    if r > 0 {
                        *eobrun += br.bits(r as u32)?;
                    }
                    break;
                }
                k += 16;
                continue;
            }
            k += r;
            if k > se {
                return Err("渐进式 JPEG AC 索引越界".into());
            }
            let v = br.extend(s)?;
            block[k] = v << al;
            k += 1;
        }
    } else {
        let ac = ac.ok_or("JPEG 缺少 AC 表")?;
        // AC 细化扫描（libjpeg decode_mcu_AC_refine 的流程）
        let p1 = 1i32 << al;
        let m1 = -1i32 << al;
        let mut k = ss;
        if *eobrun == 0 {
            loop {
                if k > se {
                    break;
                }
                let rs = ac.decode(br)?;
                let r = (rs >> 4) as i32;
                let s = rs & 15;
                if s == 0 {
                    if r != 15 {
                        *eobrun = 1u32 << r;
                        if r > 0 {
                            *eobrun += br.bits(r as u32)?;
                        }
                        break;
                    }
                    // ZRL：跳过 16 个零系数，途中的非零系数读修正位
                    let mut zeros = 16i32;
                    while k <= se && zeros > 0 {
                        if block[k] != 0 {
                            if br.bit()? != 0 && (block[k] & p1) == 0 {
                                block[k] += if block[k] > 0 { p1 } else { m1 };
                            }
                        } else {
                            zeros -= 1;
                        }
                        k += 1;
                    }
                    continue;
                }
                // s 必须为 1；符号位紧跟在 (r,s) 之后读出（与 libjpeg 顺序一致）
                let neg = br.bit()? != 0;
                let mut r = r;
                while k <= se {
                    if block[k] != 0 {
                        if br.bit()? != 0 && (block[k] & p1) == 0 {
                            block[k] += if block[k] > 0 { p1 } else { m1 };
                        }
                        k += 1;
                    } else if r == 0 {
                        // 位流里 1 表示正号（用多组样本与 libjpeg 交叉验证过）
                        block[k] = if neg { p1 } else { m1 };
                        k += 1;
                        break;
                    } else {
                        r -= 1;
                        k += 1;
                    }
                }
            }
        }
        if *eobrun > 0 {
            while k <= se {
                if block[k] != 0 && br.bit()? != 0 && (block[k] & p1) == 0 {
                    block[k] += if block[k] > 0 { p1 } else { m1 };
                }
                k += 1;
            }
            *eobrun -= 1;
        }
    }
    Ok(())
}

#[allow(clippy::too_many_arguments)]
fn decode_prog_scan(
    br: &mut BitReader,
    comps: &mut [Comp],
    dc_tab: &[Option<Huff>; 4],
    ac_tab: &[Option<Huff>; 4],
    scan_ids: &[u8],
    width: usize,
    height: usize,
    restart_interval: usize,
    ss: usize,
    se: usize,
    ah: u32,
    al: u32,
) -> Result<(), String> {
    if comps.iter().all(|c| c.coef.is_empty()) {
        alloc_progressive(comps, width, height);
    }
    let hmax = comps.iter().map(|c| c.h).max().unwrap_or(1).max(1);
    let vmax = comps.iter().map(|c| c.v).max().unwrap_or(1).max(1);
    let mcus_x = (width + 8 * hmax - 1) / (8 * hmax);
    let mcus_y = (height + 8 * vmax - 1) / (8 * vmax);

    let idx: Vec<usize> = scan_ids
        .iter()
        .filter_map(|id| comps.iter().position(|c| c.id == *id))
        .collect();
    if idx.is_empty() {
        return Err("渐进式 JPEG 扫描分量无效".into());
    }
    let single = idx.len() == 1;
    let mut eobrun = 0u32;
    let mut preds: Vec<i32> = vec![0; comps.len()];
    let mut mcu_count = 0usize;

    // 收集一次 MCU 要处理的块坐标（分量索引, bx, by）
    let mut jobs: Vec<(usize, usize, usize)> = Vec::new();
    let (gx, gy) = if single {
        let c = &comps[idx[0]];
        (c.bw, c.bh)
    } else {
        (mcus_x, mcus_y)
    };
    for my in 0..gy {
        for mx in 0..gx {
            if restart_interval > 0 && mcu_count > 0 && mcu_count % restart_interval == 0 {
                br.sync_restart();
                eobrun = 0;
                preds.iter_mut().for_each(|p| *p = 0);
            }
            jobs.clear();
            if single {
                jobs.push((idx[0], mx, my));
            } else {
                for &ci in &idx {
                    let (ch, cv) = (comps[ci].h, comps[ci].v);
                    for by in 0..cv {
                        for bx in 0..ch {
                            jobs.push((ci, mx * ch + bx, my * cv + by));
                        }
                    }
                }
            }
            for &(ci, bx, by) in &jobs {
                let td = comps[ci].td;
                let ta = comps[ci].ta;
                let bw = comps[ci].bw.max(1);
                let bh = comps[ci].bh.max(1);
                // 交错扫描里位于图像边界外的块仍然占码流，必须解码后丢弃
                let in_range = bx < bw && by < bh;
                let base = if in_range { (by * bw + bx) * 64 } else { usize::MAX };
                let dc = dc_tab.get(td).and_then(|x| x.as_ref());
                let ac = ac_tab.get(ta).and_then(|x| x.as_ref());
                let mut pred = preds[ci];
                let mut eob = eobrun;
                if in_range {
                    let block = &mut comps[ci].coef[base..base + 64];
                    prog_block(br, block, dc, ac, ss, se, ah, al, &mut pred, &mut eob)?;
                } else {
                    let mut drop = [0i32; 64];
                    prog_block(br, &mut drop, dc, ac, ss, se, ah, al, &mut pred, &mut eob)?;
                }
                preds[ci] = pred;
                eobrun = eob;
            }
            mcu_count += 1;
        }
    }
    Ok(())
}

fn build_cos() -> [[f32; 8]; 8] {
    let mut t = [[0f32; 8]; 8];
    for u in 0..8 {
        let c = if u == 0 { 0.5 / 2f32.sqrt() } else { 0.5 };
        for x in 0..8 {
            let a = ((2 * x + 1) as f32) * (u as f32) * std::f32::consts::PI / 16.0;
            t[u][x] = c * a.cos();
        }
    }
    t
}

/// 8×8 反离散余弦变换（分离式两趟），输入反量化后的系数，输出 0..255 像素。
fn idct_block(coef: &[f32; 64], cos: &[[f32; 8]; 8], out: &mut [u8; 64]) {
    let mut tmp = [0f32; 64];
    for v in 0..8 {
        for x in 0..8 {
            let mut s = 0f32;
            for u in 0..8 {
                s += coef[v * 8 + u] * cos[u][x];
            }
            tmp[v * 8 + x] = s;
        }
    }
    for y in 0..8 {
        for x in 0..8 {
            let mut s = 0f32;
            for v in 0..8 {
                s += tmp[v * 8 + x] * cos[v][y];
            }
            let p = (s + 128.0).round();
            out[y * 8 + x] = p.clamp(0.0, 255.0) as u8;
        }
    }
}

fn decode_scan(
    br: &mut BitReader,
    comps: &mut [Comp],
    qt: &[[u16; 64]; 4],
    dc_tab: &[Option<Huff>; 4],
    ac_tab: &[Option<Huff>; 4],
    width: usize,
    height: usize,
    restart_interval: usize,
) -> Result<(), String> {
    let hmax = comps.iter().map(|c| c.h).max().unwrap_or(1).max(1);
    let vmax = comps.iter().map(|c| c.v).max().unwrap_or(1).max(1);
    let mcus_x = (width + 8 * hmax - 1) / (8 * hmax);
    let mcus_y = (height + 8 * vmax - 1) / (8 * vmax);
    for c in comps.iter_mut() {
        c.stride = mcus_x * c.h * 8;
        c.plane = vec![128u8; c.stride * mcus_y * c.v * 8];
        c.pred = 0;
    }
    let cos = build_cos();
    let mut coef = [0f32; 64];
    let mut px = [0u8; 64];
    let mut mcu_count = 0usize;

    for my in 0..mcus_y {
        for mx in 0..mcus_x {
            if restart_interval > 0 && mcu_count > 0 && mcu_count % restart_interval == 0 {
                br.sync_restart();
                for c in comps.iter_mut() {
                    c.pred = 0;
                }
            }
            for ci in 0..comps.len() {
                let (ch, cv, cid) = (comps[ci].h, comps[ci].v, comps[ci].id);
                let td = comps[ci].td;
                let ta = comps[ci].ta;
                let tq = comps[ci].tq;
                let dc = dc_tab.get(td).and_then(|x| x.as_ref()).ok_or("JPEG 缺少 DC 表")?;
                let ac = ac_tab.get(ta).and_then(|x| x.as_ref()).ok_or("JPEG 缺少 AC 表")?;
                let q = qt.get(tq).copied().unwrap_or([1u16; 64]);
                for by in 0..cv {
                    for bx in 0..ch {
                        // DC
                        let s = dc.decode(br).map_err(|e| format!("{e} @dc mcu={mcu_count} ci={ci} by={by} bx={bx} pos={} cnt={} rst={}", br.pos, br.cnt, br.restart))? as u32;
                        let diff = br.extend(s).map_err(|e| format!("{e} @dcbits mcu={mcu_count} pos={} cnt={}", br.pos, br.cnt))?;
                        let comp = &mut comps[ci];
                        comp.pred += diff;
                        coef[0] = comp.pred as f32 * q[0] as f32;
                        for k in 1..64 {
                            coef[k] = 0.0;
                        }
                        // AC
                        let mut k = 1usize;
                        while k < 64 {
                            let rs = ac.decode(br).map_err(|e| format!("{e} @ac mcu={mcu_count} ci={ci} by={by} bx={bx} k={k} pos={} cnt={} rst={}", br.pos, br.cnt, br.restart))?;
                            let r = (rs >> 4) as usize;
                            let s = (rs & 15) as u32;
                            if s == 0 {
                                if r == 15 {
                                    k += 16;
                                    continue;
                                }
                                break;
                            }
                            k += r;
                            if k >= 64 {
                                break;
                            }
                            let v = br.extend(s)?;
                            coef[ZIGZAG[k]] = v as f32 * q[ZIGZAG[k]] as f32;
                            k += 1;
                        }
                        idct_block(&coef, &cos, &mut px);
                        // 写入分量平面
                        let stride = comps[ci].stride;
                        let ox = (mx * ch + bx) * 8;
                        let oy = (my * cv + by) * 8;
                        let plane = &mut comps[ci].plane;
                        for y in 0..8 {
                            let row = (oy + y) * stride + ox;
                            if row + 8 <= plane.len() {
                                plane[row..row + 8].copy_from_slice(&px[y * 8..y * 8 + 8]);
                            }
                        }
                    }
                }
                let _ = cid;
            }
            mcu_count += 1;
        }
    }
    Ok(())
}

fn finish(comps: Vec<Comp>, width: usize, height: usize) -> Result<Bitmap, String> {
    let hmax = comps.iter().map(|c| c.h).max().unwrap_or(1).max(1);
    let vmax = comps.iter().map(|c| c.v).max().unwrap_or(1).max(1);
    let mut bmp = Bitmap::new(width, height, [0, 0, 0, 255]);
    // 色度上采样用双线性（浏览器里的 "fancy upsampling"），比最近邻干净得多
    let sample = |c: &Comp, x: usize, y: usize| -> u8 {
        let fx = (x as f32 + 0.5) * (c.h as f32 / hmax as f32) - 0.5;
        let fy = (y as f32 + 0.5) * (c.v as f32 / vmax as f32) - 0.5;
        let x0 = fx.floor();
        let y0 = fy.floor();
        let tx = fx - x0;
        let ty = fy - y0;
        let get = |px: i32, py: i32| -> f32 {
            let px = px.clamp(0, c.stride as i32 - 1) as usize;
            let py = py.clamp(0, (c.plane.len() / c.stride.max(1)) as i32 - 1) as usize;
            c.plane.get(py * c.stride + px).copied().unwrap_or(128) as f32
        };
        let (x0, y0) = (x0 as i32, y0 as i32);
        let top = get(x0, y0) * (1.0 - tx) + get(x0 + 1, y0) * tx;
        let bot = get(x0, y0 + 1) * (1.0 - tx) + get(x0 + 1, y0 + 1) * tx;
        (top * (1.0 - ty) + bot * ty).round().clamp(0.0, 255.0) as u8
    };
    match comps.len() {
        1 => {
            for y in 0..height {
                for x in 0..width {
                    let g = sample(&comps[0], x, y);
                    let i = (y * width + x) * 4;
                    bmp.data[i] = g;
                    bmp.data[i + 1] = g;
                    bmp.data[i + 2] = g;
                }
            }
        }
        3 => {
            for y in 0..height {
                for x in 0..width {
                    let yy = sample(&comps[0], x, y) as f32;
                    let cb = sample(&comps[1], x, y) as f32 - 128.0;
                    let cr = sample(&comps[2], x, y) as f32 - 128.0;
                    let r = yy + 1.402 * cr;
                    let g = yy - 0.344136 * cb - 0.714136 * cr;
                    let b = yy + 1.772 * cb;
                    let i = (y * width + x) * 4;
                    bmp.data[i] = r.clamp(0.0, 255.0) as u8;
                    bmp.data[i + 1] = g.clamp(0.0, 255.0) as u8;
                    bmp.data[i + 2] = b.clamp(0.0, 255.0) as u8;
                }
            }
        }
        n => return Err(format!("暂不支持 {n} 分量（CMYK）JPEG")),
    }
    Ok(bmp)
}

#[cfg(test)]
mod tests {

    use super::*;

    #[test]
    fn rejects_non_jpeg() {
        assert!(decode(b"\x89PNG\r\n\x1a\n0000").is_err());
    }

    #[test]
    fn huffman_canonical_decode() {
        // 简单表：长度 1 有一个符号，长度 2 有两个
        let mut counts = [0u32; 17];
        counts[1] = 1;
        counts[2] = 2;
        let h = Huff::build(counts, vec![7, 8, 9]);
        // 码字 0 → 7，10 → 8，11 → 9
        let data = [0b0_10_11_000u8];
        let mut br = BitReader::new(&data);
        assert_eq!(h.decode(&mut br).unwrap(), 7);
        assert_eq!(h.decode(&mut br).unwrap(), 8);
        assert_eq!(h.decode(&mut br).unwrap(), 9);
    }
}
