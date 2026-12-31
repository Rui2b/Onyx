//! VP8 **有损**帧内解码（WebP 的 `VP8 ` chunk 恒为一个关键帧）。
//!
//! 这是整套编解码里最后一块拼图。WebP 有损 = 一个 VP8 关键帧：帧内预测 +
//! DCT 残差 + 环内去块滤波，没有运动补偿，所以只需要「单帧解码器」。
//!
//! 结构照 VP8 规范（RFC 6386）与 libwebp 的参考实现逐函数移植：
//!
//! 1. bool 解码器（§7.3）—— 8 位概率的算术编码；
//! 2. 帧头（§9.1–9.6）—— 签名、宽高、段、环路滤波、量化、分区；
//! 3. 系数概率（§13.5）—— 默认表 + 每帧可选更新；
//! 4. 宏块（§11/13）—— 模式在 partition 0，残差在 token partition；
//! 5. 重建（§14）—— 预测（4×4 十种 / 16×16 四种 / 色度四种）→ 反量化 →
//!    4×4 IDCT（Y2 走 WHT）→ 加到预测上；
//! 6. 环内滤波（§15）—— simple / normal；
//! 7. YUV420 → RGB —— libwebp 的定点系数，逐位对齐。
//!
//! 上层的 `webp::decode` 负责 RIFF 拆块，这里只管一个 `VP8 ` keyframe payload。

use crate::png::Bitmap;

include!("vp8_tables.rs");

// ---------------------------------------------------------------- bool 解码器

/// VP8 的 bool（算术）解码器（RFC 6386 §7.3 的参考实现，逐行照搬）：
/// `prob` 是「解出 0」的概率，取值 0..255。
struct Bool<'a> {
    buf: &'a [u8],
    /// 下一个待读入的字节下标
    pos: usize,
    /// 至少含 8 个有效位的当前值窗口
    value: u32,
    /// 与编码器一致的区间长度
    range: u32,
    /// 已从 value 移出的位数（最多 7）
    bit_count: i32,
    /// 读越界次数（>0 说明码流被读穿：解码已不同步）
    overrun: usize,
}

impl<'a> Bool<'a> {
    fn new(buf: &'a [u8]) -> Self {
        let (value, pos) = if buf.len() >= 2 {
            (((buf[0] as u32) << 8) | buf[1] as u32, 2)
        } else {
            (0, buf.len())
        };
        Bool { buf, pos, value, range: 255, bit_count: 0, overrun: 0 }
    }

    /// 按概率 `prob` 解一位（RFC 的 `bool_get`）
    #[inline]
    fn bit(&mut self, prob: u8) -> u32 {
        let split = 1 + (((self.range - 1) * prob as u32) >> 8);
        let ret;
        if self.value >= split << 8 {
            ret = 1;
            self.range -= split;
            self.value -= split << 8;
        } else {
            ret = 0;
            self.range = split;
        }
        while self.range < 128 {
            self.value <<= 1;
            self.range <<= 1;
            self.bit_count += 1;
            if self.bit_count == 8 {
                self.bit_count = 0;
                if self.pos < self.buf.len() {
                    self.value |= self.buf[self.pos] as u32;
                    self.pos += 1;
                } else {
                    self.overrun += 1;
                }
            }
        }
        ret
    }

    fn value(&mut self, n: u32) -> u32 {
        let mut v = 0;
        for _ in 0..n {
            v = (v << 1) | self.bit(0x80);
        }
        v
    }

    /// §9.3 的 `L(n)`：先读幅值，再读一位符号（0 为正）。
    fn signed(&mut self, v: i32) -> i32 {
        if v == 0 {
            0
        } else if self.bit(0x80) != 0 {
            -v
        } else {
            v
        }
    }

    fn signed_value(&mut self, n: u32) -> i32 {
        let v = self.value(n) as i32;
        self.signed(v)
    }
}

// ---------------------------------------------------------------- 常量表

const NUM_SEGMENTS: usize = 4;

/// 量化表（§14.1）
const DC_TABLE: [u8; 128] = [
    4, 5, 6, 7, 8, 9, 10, 10, 11, 12, 13, 14, 15, 16, 17, 17, 18, 19, 20, 20, 21, 21, 22, 22, 23,
    23, 24, 25, 25, 26, 27, 28, 29, 30, 31, 32, 33, 34, 35, 36, 37, 37, 38, 39, 40, 41, 42, 43, 44,
    45, 46, 46, 47, 48, 49, 50, 51, 52, 53, 54, 55, 56, 57, 58, 59, 60, 61, 62, 63, 64, 65, 66, 67,
    68, 69, 70, 71, 72, 73, 74, 75, 76, 76, 77, 78, 79, 80, 81, 82, 83, 84, 85, 86, 87, 88, 89, 91,
    93, 95, 96, 98, 100, 101, 102, 104, 106, 108, 110, 112, 114, 116, 118, 122, 124, 126, 128,
    130, 132, 134, 136, 138, 140, 143, 145, 148, 151, 154, 157,
];

const AC_TABLE: [u16; 128] = [
    4, 5, 6, 7, 8, 9, 10, 11, 12, 13, 14, 15, 16, 17, 18, 19, 20, 21, 22, 23, 24, 25, 26, 27, 28,
    29, 30, 31, 32, 33, 34, 35, 36, 37, 38, 39, 40, 41, 42, 43, 44, 45, 46, 47, 48, 49, 50, 51, 52,
    53, 54, 55, 56, 57, 58, 60, 62, 64, 66, 68, 70, 72, 74, 76, 78, 80, 82, 84, 86, 88, 90, 92, 94,
    96, 98, 100, 102, 104, 106, 108, 110, 112, 114, 116, 119, 122, 125, 128, 131, 134, 137, 140,
    143, 146, 149, 152, 155, 158, 161, 164, 167, 170, 173, 177, 181, 185, 189, 193, 197, 201, 205,
    209, 213, 217, 221, 225, 229, 234, 239, 245, 249, 254, 259, 264, 269, 274, 279, 284,
];

/// 4×4 块内的 zigzag 扫描序（§13.2）
const ZIGZAG: [usize; 16] = [0, 1, 4, 8, 5, 2, 3, 6, 9, 12, 13, 10, 7, 11, 14, 15];

/// 系数位置 n 对应的「概率带」索引（§13.3）
const BANDS: [usize; 17] = [0, 1, 2, 3, 6, 4, 5, 6, 6, 6, 6, 6, 6, 6, 6, 7, 0];

const K_CAT3: [u8; 4] = [173, 148, 140, 0];
const K_CAT4: [u8; 5] = [176, 155, 140, 135, 0];
const K_CAT5: [u8; 6] = [180, 157, 141, 134, 130, 0];
const K_CAT6: [u8; 12] = [254, 254, 243, 230, 196, 177, 153, 140, 133, 130, 129, 0];

/// 宏块内 16 个 4×4 子块的位置，**行主序**（libwebp frame_dec.c 的 `kScan`）：
/// 与 `imodes_[n]`、`coeffs + n*16` 一一对应。
const SCAN: [(usize, usize); 16] = [
    (0, 0),
    (1, 0),
    (2, 0),
    (3, 0),
    (0, 1),
    (1, 1),
    (2, 1),
    (3, 1),
    (0, 2),
    (1, 2),
    (2, 2),
    (3, 2),
    (0, 3),
    (1, 3),
    (2, 3),
    (3, 3),
];

// ---------------------------------------------------------------- 结构

#[derive(Clone, Copy, Default, Debug)]
struct Quant {
    y1: [i32; 2],
    y2: [i32; 2],
    uv: [i32; 2],
}

/// 一个宏块组（段）的滤波强度，预先算好
#[derive(Clone, Copy, Default)]
struct FInfo {
    limit: i32,
    ilevel: i32,
    hev_thresh: i32,
    inner: bool,
}

struct Header {
    width: usize,
    height: usize,
    mb_w: usize,
    mb_h: usize,
}

/// 一个宏块的解码结果
struct MbData {
    segment: usize,
    skip: bool,
    is_i4x4: bool,
    imodes: [u8; 16],
    uvmode: u8,
    coeffs: [i16; 384],
    nz_y: u32,
    nz_uv: u32,
}

impl Default for MbData {
    fn default() -> Self {
        MbData {
            segment: 0,
            skip: false,
            is_i4x4: false,
            imodes: [0; 16],
            uvmode: 0,
            coeffs: [0; 384],
            nz_y: 0,
            nz_uv: 0,
        }
    }
}

// ---------------------------------------------------------------- 入口

pub fn decode(keyframe: &[u8]) -> Result<Bitmap, String> {
    let hdr = parse_header(keyframe)?;
    decode_frame(keyframe, &hdr)
}

fn parse_header(d: &[u8]) -> Result<Header, String> {
    if d.len() < 10 {
        return Err("VP8 帧头截断".into());
    }
    let bits = d[0] as u32 | (d[1] as u32) << 8 | (d[2] as u32) << 16;
    let key_frame = bits & 1 == 0;
    let profile = (bits >> 1) & 7;
    let show = (bits >> 4) & 1;
    let part_len = (bits >> 5) as usize;
    if !key_frame {
        return Err("WebP 的 VP8 帧必须是关键帧".into());
    }
    if profile > 3 {
        return Err(format!("VP8 profile {profile} 非法"));
    }
    if show == 0 {
        return Err("VP8 帧不可显示".into());
    }
    if d[3] != 0x9d || d[4] != 0x01 || d[5] != 0x2a {
        return Err("VP8 关键帧签名不正确".into());
    }
    let width = (((d[7] as usize) << 8) | d[6] as usize) & 0x3fff;
    let height = (((d[9] as usize) << 8) | d[8] as usize) & 0x3fff;
    if width == 0 || height == 0 {
        return Err("VP8 宽高为 0".into());
    }
    if part_len > d.len() - 10 {
        return Err("VP8 partition0 长度越界".into());
    }
    Ok(Header {
        width,
        height,
        mb_w: (width + 15) >> 4,
        mb_h: (height + 15) >> 4,
    })
}

// ---------------------------------------------------------------- 系数解码

/// 解一个大系数（§13.2 的 `GetLargeValue`），返回绝对值。
fn get_large_value(br: &mut Bool, p: &[u8]) -> i32 {
    if br.bit(p[3]) == 0 {
        if br.bit(p[4]) == 0 {
            2
        } else {
            3 + br.bit(p[5]) as i32
        }
    } else if br.bit(p[6]) == 0 {
        if br.bit(p[7]) == 0 {
            5 + br.bit(159) as i32
        } else {
            7 + 2 * br.bit(165) as i32 + br.bit(145) as i32
        }
    } else {
        let bit1 = br.bit(p[8]) as usize;
        let bit0 = br.bit(p[9 + bit1]) as usize;
        let cat = 2 * bit1 + bit0;
        let tab: &[u8] = match cat {
            0 => &K_CAT3,
            1 => &K_CAT4,
            2 => &K_CAT5,
            _ => &K_CAT6,
        };
        let mut v = 0;
        for &t in tab {
            if t == 0 {
                break;
            }
            v = v + v + br.bit(t) as i32;
        }
        v + 3 + (8 << cat)
    }
}

/// 解一个 4×4 块的 16 个系数（§13.2 的 `GetCoeffs`）。
///
/// `probs` 指向某类型（Y/Y2/UV/4x4-Y）的 17 组概率带，`ctx` 是上/左非零的上下文。
/// 返回「最后一个非零系数的位置 + 1」。
fn get_coeffs(
    br: &mut Bool,
    probs: &[u8],
    ctx: usize,
    dq: &[i32; 2],
    start: usize,
    out: &mut [i16; 16],
) -> usize {
    // 位置 n 先折到 8 个「概率带」（§13.3 的 kBands），再取上下文与概率
    let base = |n: usize, c: usize| BANDS[n] * 33 + c * 11;
    let mut n = start;
    let mut p = base(n, ctx);
    while n < 16 {
        if br.bit(probs[p]) == 0 {
            return n;
        }
        // 连续一串零
        while br.bit(probs[p + 1]) == 0 {
            n += 1;
            if n == 16 {
                return 16;
            }
            p = base(n, 0);
        }
        // 非零系数
        let next = base(n + 1, 0);
        let v;
        if br.bit(probs[p + 2]) == 0 {
            v = 1;
            p = next + 11; // ctx = 1
        } else {
            v = get_large_value(br, &probs[p..]);
            p = next + 22; // ctx = 2
        }
        let val = br.signed(v);
        if std::env::var("PRISM_VP8_COEF").is_ok() && n == 0 {
            eprintln!(" coef n0 v={} signed={} dq={:?}", v, val, dq);
        }
        out[ZIGZAG[n]] = (val * dq[(n > 0) as usize]) as i16;
        n += 1;
    }
    16
}

// ---------------------------------------------------------------- 主流程

fn decode_frame(d: &[u8], hdr: &Header) -> Result<Bitmap, String> {
    let bits = d[0] as u32 | (d[1] as u32) << 8 | (d[2] as u32) << 16;
    let part0_len = (bits >> 5) as usize;
    let mut off = 10;
    let br0 = &d[off..off + part0_len];
    off += part0_len;
    if std::env::var("PRISM_VP8_BITS").is_ok() {
        let mut t = Bool::new(br0);
        let seq: String = (0..64).map(|_| (b'0' + t.bit(128) as u8) as char).collect();
        eprintln!("bits: {seq}");
    }
    let mut br = Bool::new(br0);

    // §9.1 关键帧的两个占位位：colorspace / clamp_type
    br.bit(0x80);
    br.bit(0x80);

    // §9.3 段头
    let use_segment = br.bit(0x80) != 0;
    let mut update_map = false;
    let mut absolute_delta = false;
    let mut seg_quant = [0i32; NUM_SEGMENTS];
    let mut seg_filter = [0i32; NUM_SEGMENTS];
    let mut seg_prob = [255u8; 3];
    if use_segment {
        update_map = br.bit(0x80) != 0;
        if br.bit(0x80) != 0 {
            absolute_delta = br.bit(0x80) != 0;
            for s in seg_quant.iter_mut() {
                *s = if br.bit(0x80) != 0 { br.signed_value(7) } else { 0 };
            }
            for s in seg_filter.iter_mut() {
                *s = if br.bit(0x80) != 0 { br.signed_value(6) } else { 0 };
            }
        }
        if update_map {
            for p in seg_prob.iter_mut() {
                *p = if br.bit(0x80) != 0 { br.value(8) as u8 } else { 255 };
            }
        }
    }

    // §9.4 滤波头
    let filter_simple = br.bit(0x80) != 0;
    let filter_level = br.value(6) as i32;
    let sharpness = br.value(3) as i32;
    let use_lf_delta = br.bit(0x80) != 0;
    let mut ref_lf_delta = [0i32; 4];
    let mut mode_lf_delta = [0i32; 4];
    if use_lf_delta && br.bit(0x80) != 0 {
        for v in ref_lf_delta.iter_mut() {
            if br.bit(0x80) != 0 {
                *v = br.signed_value(6);
            }
        }
        for v in mode_lf_delta.iter_mut() {
            if br.bit(0x80) != 0 {
                *v = br.signed_value(6);
            }
        }
    }
    let filter_type = if filter_level == 0 {
        0
    } else if filter_simple {
        1
    } else {
        2
    };

    // §9.5 分区
    let num_parts = 1usize << br.value(2);
    let mut parts: Vec<&[u8]> = Vec::with_capacity(num_parts);
    {
        let mut p = off;
        let mut sizes = Vec::with_capacity(num_parts - 1);
        for _ in 0..num_parts - 1 {
            if p + 3 > d.len() {
                return Err("VP8 分区尺寸表截断".into());
            }
            let sz = d[p] as usize | (d[p + 1] as usize) << 8 | (d[p + 2] as usize) << 16;
            sizes.push(sz);
            p += 3;
        }
        for sz in sizes {
            let end = (p + sz).min(d.len());
            parts.push(&d[p..end]);
            p = end;
        }
        parts.push(&d[p.min(d.len())..]);
    }

    // §9.6 量化
    let base_q = br.value(7) as i32;
    let dqy1_dc = if br.bit(0x80) != 0 { br.signed_value(4) } else { 0 };
    let dqy2_dc = if br.bit(0x80) != 0 { br.signed_value(4) } else { 0 };
    let dqy2_ac = if br.bit(0x80) != 0 { br.signed_value(4) } else { 0 };
    let dquv_dc = if br.bit(0x80) != 0 { br.signed_value(4) } else { 0 };
    let dquv_ac = if br.bit(0x80) != 0 { br.signed_value(4) } else { 0 };
    let clip127 = |v: i32| v.clamp(0, 127) as usize;
    let mut qm = [Quant::default(); NUM_SEGMENTS];
    for i in 0..NUM_SEGMENTS {
        let q = if use_segment {
            if absolute_delta {
                seg_quant[i]
            } else {
                seg_quant[i] + base_q
            }
        } else {
            base_q
        };
        let q = q.clamp(0, 127);
        let m = &mut qm[i];
        m.y1[0] = DC_TABLE[clip127(q + dqy1_dc)] as i32;
        m.y1[1] = AC_TABLE[clip127(q)] as i32;
        m.y2[0] = DC_TABLE[clip127(q + dqy2_dc)] as i32 * 2;
        m.y2[1] = ((AC_TABLE[clip127(q + dqy2_ac)] as i32 * 101581) >> 16).max(8);
        m.uv[0] = DC_TABLE[(q + dquv_dc).clamp(0, 117) as usize] as i32;
        // §14.1 / RFC 参考实现 dequant_init：UV 的 AC 因子就是 ac_q 查表值，不乘任何倍数
        // （只有 Y2 的 AC 要 ×155/100，且 <8 时取 8；UV 没有这两条）
        m.uv[1] = AC_TABLE[clip127(q + dquv_ac)] as i32;
    }

    // §13.5 系数概率
    br.bit(0x80); // 忽略 update_proba
    let mut coeffs_proba = COEFFS_PROBA0;
    for t in 0..4 {
        for b in 0..8 {
            for c in 0..3 {
                for p in 0..11 {
                    let idx = ((t * 8 + b) * 3 + c) * 11 + p;
                    if br.bit(COEFFS_UPDATE_PROBA[idx]) != 0 {
                        coeffs_proba[idx] = br.value(8) as u8;
                    }
                }
            }
        }
    }
    let use_skip_proba = br.bit(0x80) != 0;
    let skip_p = if use_skip_proba { br.value(8) as u8 } else { 0 };

    // §15.1 每组滤波强度
    let mut fstrength = [[FInfo::default(); 2]; NUM_SEGMENTS];
    for (s, fs) in fstrength.iter_mut().enumerate() {
        let base_level = if use_segment {
            if absolute_delta {
                seg_filter[s]
            } else {
                seg_filter[s] + filter_level
            }
        } else {
            filter_level
        };
        for (i4x4, fi) in fs.iter_mut().enumerate() {
            let mut level = base_level;
            if use_lf_delta {
                level += ref_lf_delta[0];
                if i4x4 == 1 {
                    level += mode_lf_delta[0];
                }
            }
            level = level.clamp(0, 63);
            *fi = FInfo::default();
            if level > 0 {
                let mut ilevel = level;
                if sharpness > 0 {
                    ilevel >>= if sharpness > 4 { 2 } else { 1 };
                    if ilevel > 9 - sharpness {
                        ilevel = 9 - sharpness;
                    }
                }
                fi.ilevel = ilevel.max(1);
                fi.limit = 2 * level + fi.ilevel;
                fi.hev_thresh = if level >= 40 {
                    2
                } else if level >= 15 {
                    1
                } else {
                    0
                };
            }
            fi.inner = i4x4 == 1;
        }
    }

    if std::env::var("PRISM_VP8_DEBUG").is_ok() {
        eprintln!(
            "头: {}x{} mb={}x{} 段={} 滤波={}(type {}) sharp={} 分区={} base_q={} parts={}",
            hdr.width, hdr.height, hdr.mb_w, hdr.mb_h, use_segment, filter_level, filter_type,
            sharpness, num_parts, base_q, parts.len()
        );
        eprintln!(" qm[0] = {:?}", qm[0]);
        eprintln!(
            "  seg: update_map={} abs={} q={:?} f={:?} prob={:?} qm={:?}",
            update_map, absolute_delta, seg_quant, seg_filter, seg_prob, qm
        );
    }
    // ---- 平面
    let pw = hdr.mb_w * 16;
    let ph = hdr.mb_h * 16;
    let cw = pw / 2;
    let ch = ph / 2;
    let mut rec_y = vec![0u8; pw * ph];
    let mut rec_u = vec![0u8; cw * ch];
    let mut rec_v = vec![0u8; cw * ch];
    let mut out_y = vec![0u8; pw * ph];
    let mut out_u = vec![0u8; cw * ch];
    let mut out_v = vec![0u8; cw * ch];

    // 非零系数上下文：每 MB 一个字节（低 4 位 Y 左列，4..5 U，6..7 V）
    let mut mb_nz = vec![0u8; hdr.mb_w + 1];
    let mut mb_nz_dc = vec![0u8; hdr.mb_w + 1];
    // 上方 4×4 模式（每 MB 4 个），与左方 4 个
    let mut intra_t = vec![0u8; 4 * hdr.mb_w];
    let mut intra_l = [0u8; 4];
    let mut finfo = vec![FInfo::default(); hdr.mb_w];

    // token partition 的算术解码器必须跨宏块行连续；多分区时各分区各保持一个
    let mut toks: Vec<Bool> = parts.iter().map(|p| Bool::new(p)).collect();
    for mb_y in 0..hdr.mb_h {
        let pidx = if num_parts > 1 { mb_y % num_parts } else { 0 };
        let last_tok = toks.len() - 1;
        let tok = &mut toks[pidx.min(last_tok)];
        // 注意：mb_nz[0] 是「本行第 0 个宏块的 above 上下文」，来自上一行，绝不能在这里清零
        intra_l = [0u8; 4]; // B_DC_PRED

        let mut mb_data: Vec<MbData> = Vec::with_capacity(hdr.mb_w);

        // ① partition 0：整行的段号与预测模式
        for mb_x in 0..hdr.mb_w {
            let mut mb = MbData::default();
            if update_map {
                mb.segment = if br.bit(seg_prob[0]) == 0 {
                    br.bit(seg_prob[1]) as usize
                } else {
                    br.bit(seg_prob[2]) as usize + 2
                };
            }
            if use_skip_proba {
                mb.skip = br.bit(skip_p) != 0;
            }
            mb.is_i4x4 = br.bit(145) == 0;
            if !mb.is_i4x4 {
                // 树：156? (128? TM : H) : (163? V : DC)；编号 DC=0 TM=1 V=2 H=3
                let ymode = if br.bit(156) != 0 {
                    if br.bit(128) != 0 {
                        1
                    } else {
                        3
                    }
                } else if br.bit(163) != 0 {
                    2
                } else {
                    0
                };
                mb.imodes[0] = ymode;
                for x in 0..4 {
                    intra_t[4 * mb_x + x] = ymode;
                    intra_l[x] = ymode;
                }
            } else {
                for y in 0..4 {
                    let mut ymode = intra_l[y] as usize;
                    for x in 0..4 {
                        let top = intra_t[4 * mb_x + x] as usize;
                        let prob = &B_MODES_PROBA[(top * 10 + ymode) * 9..(top * 10 + ymode) * 9 + 9];
                        let m = parse_bmode(&mut br, prob);
                        ymode = m as usize;
                        intra_t[4 * mb_x + x] = m as u8;
                        intra_l[y] = m as u8;
                        mb.imodes[y * 4 + x] = m as u8;
                    }
                }
            }
            mb.uvmode = if br.bit(142) == 0 {
                0
            } else if br.bit(114) == 0 {
                2
            } else if br.bit(183) != 0 {
                1
            } else {
                3
            };
            mb_data.push(mb);
        }

        // ② token partition：整行的残差
        let mut left_nz = 0u8;
        let mut left_dc = 0u8;
        for mb_x in 0..hdr.mb_w {
            let skip = mb_data[mb_x].skip;
            if skip {
                mb_nz[mb_x] = 0;
                left_nz = 0;
                // Y2 的 nz 上下文按 RFC §13.3：「同列/同行最近一个『有 Y2 块』的宏块」。
                // 跳过的宏块只有非 i4x4（带 Y2 块）时才把 Y2 nz 清零；
                // 跳过的 i4x4 宏块根本没有 Y2 块，上下文要继续沿用更早那个有 Y2 的宏块
                // （见 libwebp frame_dec.c / vp8_dec.c 的 `if (!block->is_i4x4_)`）。
                if !mb_data[mb_x].is_i4x4 {
                    mb_nz_dc[mb_x] = 0;
                    left_dc = 0;
                }
                mb_data[mb_x].nz_y = 0;
                mb_data[mb_x].nz_uv = 0;
            } else {
                let (nz_y, nz_uv, out_t, out_l, dc_change) = {
                    let above = mb_nz[mb_x];
                    let left = left_nz;
                    let adc = mb_nz_dc[mb_x];
                    let ldc = left_dc;
                    let mb = &mut mb_data[mb_x];
                    parse_residuals(&mut *tok, &coeffs_proba, &qm[mb.segment], mb, above, left, adc, ldc)
                };
                mb_nz[mb_x] = out_t;
                left_nz = out_l;
                if let Some((dt, dl)) = dc_change {
                    mb_nz_dc[mb_x] = dt;
                    left_dc = dl;
                }
                mb_data[mb_x].nz_y = nz_y;
                mb_data[mb_x].nz_uv = nz_uv;
            }
            if std::env::var("PRISM_VP8_DEBUG").is_ok() && mb_x < 2 && mb_y == 0 {
                eprintln!(
                    " mb{} nzuv={:04x} U={:?} V={:?}",
                    mb_x, mb_data[mb_x].nz_uv,
                    &mb_data[mb_x].coeffs[256..272],
                    &mb_data[mb_x].coeffs[320..336]
                );
            }
            if std::env::var("PRISM_VP8_DEBUG").is_ok() && mb_x < 4 {
                eprintln!(
                    " mb({},{}) i4={} modes={:?} uv={} nzy={:08x} nzuv={:04x}",
                    mb_x, mb_y, mb_data[mb_x].is_i4x4, &mb_data[mb_x].imodes[..4],
                    mb_data[mb_x].uvmode, mb_data[mb_x].nz_y, mb_data[mb_x].nz_uv
                );
            }
            if filter_type > 0 {
                let mb = &mb_data[mb_x];
                let mut f = fstrength[mb.segment][mb.is_i4x4 as usize];
                f.inner = f.inner || !(mb.nz_y == 0 && mb.nz_uv == 0);
                finfo[mb_x] = f;
            }
        }

        if std::env::var("PRISM_VP8_MBMAP").is_ok() {
            let mut line = String::new();
            for mb in mb_data.iter() {
                line.push_str(&format!(
                    "{} ",
                    if mb.is_i4x4 {
                        format!("i4:{}", mb.uvmode)
                    } else {
                        format!("m{}:{}", mb.imodes[0], mb.uvmode)
                    }
                ));
            }
            eprintln!(
                "[skp] {mb_y} {}",
                mb_data.iter().map(|m| if m.skip { 'S' } else { '.' }).collect::<String>()
            );
            eprintln!(
                "[seg] {mb_y} {}",
                mb_data.iter().map(|m| (b'0' + m.segment as u8) as char).collect::<String>()
            );
            eprintln!("[map] {mb_y} {line}");
        }

        if std::env::var("PRISM_VP8_TOK").is_ok() {
            eprintln!("[tok0] row {:2} pos={} bits={} len={} over={}", mb_y, br.pos, br.bit_count, part0_len, br.overrun);
            eprintln!(
                "[tok] row {:2} pos={} bits={} len={}",
                mb_y,
                tok.pos,
                tok.bit_count,
                tok.buf.len()
            );
        }

        // ③ 重建整行（只用未滤波样本做预测）
        for mb_x in 0..hdr.mb_w {
            reconstruct(&mb_data[mb_x], mb_x, mb_y, pw, cw, &mut rec_y, &mut rec_u, &mut rec_v);
            if std::env::var("PRISM_VP8_DEBUG").is_ok() {
                let mb = &mb_data[mb_x];
                let (x0, y0) = (mb_x * 16, mb_y * 16);
                let yv = rec_y[y0 * pw + x0];
                let uv = rec_u[(y0 / 2) * cw + x0 / 2];
                let vv = rec_v[(y0 / 2) * cw + x0 / 2];
                eprintln!(
                    "[mb] ({},{}) skip={} i4={} y={yv} u={uv} v={vv} nzy={:08x} nzuv={:04x} y2dc={}",
                    mb_x, mb_y, mb.skip, mb.is_i4x4, mb.nz_y, mb.nz_uv, mb.coeffs[0]
                );
            }
        }

        if let Ok(spec) = std::env::var("PRISM_VP8_MBCOEF") {
            let mut it = spec.split(',');
            let mx: usize = it.next().unwrap_or("0").trim().parse().unwrap_or(0);
            let my: usize = it.next().unwrap_or("0").trim().parse().unwrap_or(0);
            if mb_y == my && mx < mb_data.len() {
                let mb = &mb_data[mx];
                eprintln!("[coef] MB({},{}) seg={} i4={}", mx, my, mb.segment, mb.is_i4x4);
                for b in 0..24 {
                    let mut s2 = String::new();
                    let mut cnt = 0;
                    for i in 0..16 {
                        let v = mb.coeffs[b * 16 + i];
                        if v != 0 { cnt += 1; }
                        s2.push_str(&format!("{v},"));
                    }
                    eprintln!("[coef]  b{b:02} n={cnt} {s2}");
                }
            }
        }

        // ④ 滤波后写输出：只把「本宏块行」从 rec_* 拷到 out_*（上一行已滤好的结果要保留，
        // 下面本行的上边界滤波还要读它；整块 copy_from_slice 会把前几行的滤波结果冲掉）
        {
            let (y0, y1) = (mb_y * 16, mb_y * 16 + 16);
            out_y[y0 * pw..y1 * pw].copy_from_slice(&rec_y[y0 * pw..y1 * pw]);
            let (cy0, cy1) = (mb_y * 8, mb_y * 8 + 8);
            out_u[cy0 * cw..cy1 * cw].copy_from_slice(&rec_u[cy0 * cw..cy1 * cw]);
            out_v[cy0 * cw..cy1 * cw].copy_from_slice(&rec_v[cy0 * cw..cy1 * cw]);
        }
        if filter_type > 0 && std::env::var("PRISM_VP8_NOFILTER").is_err() {
            for mb_x in 0..hdr.mb_w {
                do_filter(
                    mb_x,
                    mb_y,
                    pw,
                    cw,
                    &finfo[mb_x],
                    filter_type,
                    &mut out_y,
                    &mut out_u,
                    &mut out_v,
                );
            }
        }
    }

    if std::env::var("PRISM_VP8_DEBUG").is_ok() {
        eprintln!(
            "chroma: u={:?} v={:?}",
            (0..8).map(|x| out_u[10 * cw + x]).collect::<Vec<_>>(),
            (0..8).map(|x| out_v[10 * cw + x]).collect::<Vec<_>>()
        );
        for yy in [16usize, 20, 24, 28, 32] {
            let row: Vec<u8> = (0..16).map(|x| out_y[yy * pw + x]).collect();
            eprintln!(
                " out_y[{yy}]={row:?}  u={:?} v={:?}",
                (0..6).map(|x| out_u[yy / 2 * cw + x]).collect::<Vec<_>>(),
                (0..6).map(|x| out_v[yy / 2 * cw + x]).collect::<Vec<_>>()
            );
        }
    }
    if let Ok(path) = std::env::var("PRISM_VP8_YUV") {
        let mut f = Vec::new();
        f.extend_from_slice(&out_y[..pw * hdr.height]);
        f.extend_from_slice(&out_u[..cw * (hdr.height / 2)]);
        f.extend_from_slice(&out_v[..cw * (hdr.height / 2)]);
        let _ = std::fs::write(path, f);
    }
    // 裁到真实尺寸并转 RGB：libwebp 的 fancy 色度上采样
    // （`UpsampleRgbaLinePair_C` + `EmitFancyRGB` 的行对驱动），逐像素与 libwebp 一致
    let (w, h) = (hdr.width, hdr.height);
    let uv_w = (w + 1) / 2;
    let mut bmp = Bitmap::new(w, h, [0, 0, 0, 255]);
    {
        let yrow = |r: usize| -> &[u8] { &out_y[r * pw..r * pw + w] };
        let urow = |r: usize| -> &[u8] { &out_u[r * cw..r * cw + uv_w] };
        let vrow = |r: usize| -> &[u8] { &out_v[r * cw..r * cw + uv_w] };
        // 第 0 行：色度上下镜像（top = cur = 第 0 个色度行）
        upsample_rgba_pair(yrow(0), None, urow(0), vrow(0), urow(0), vrow(0), &mut bmp.data, 0, None, w);
        let mut y = 0usize;
        let mut cu = 0usize;
        let mut cy = 0usize;
        while y + 2 < h {
            cy += 2;
            let top_off = (cy - 1) * w * 4;
            let bot_off = cy * w * 4;
            upsample_rgba_pair(
                yrow(cy - 1),
                Some(yrow(cy)),
                urow(cu),
                vrow(cu),
                urow(cu + 1),
                vrow(cu + 1),
                &mut bmp.data,
                top_off,
                Some(bot_off),
                w,
            );
            cu += 1;
            y += 2;
        }
        if (h & 1) == 0 {
            let last = h - 1;
            upsample_rgba_pair(
                yrow(last),
                None,
                urow(cu),
                vrow(cu),
                urow(cu),
                vrow(cu),
                &mut bmp.data,
                last * w * 4,
                None,
                w,
            );
        }
    }
    Ok(bmp)
}

/// libwebp `VP8YuvToRgba`：用定点（6 位小数）把 YUV 转成 RGBA 写入 `dst[off..off+4]`。
#[inline]
fn put_rgba(dst: &mut [u8], off: usize, y: u8, u: u8, v: u8) {
    let yy = y as i32;
    let uu = u as i32;
    let vv = v as i32;
    // libwebp 的 VP8Clip8：先用 16383 判范围，再 >>6（定点 6 位小数）
    let yv = mult_hi(yy, 19077);
    dst[off] = clip_yuv(yv + mult_hi(vv, 26149) - 14234) as u8;
    dst[off + 1] = clip_yuv(yv - mult_hi(uu, 6419) - mult_hi(vv, 13320) + 8708) as u8;
    dst[off + 2] = clip_yuv(yv + mult_hi(uu, 33050) - 17685) as u8;
    dst[off + 3] = 255;
}

/// libwebp `UpsampleRgbaLinePair_C`（fancy 双线性色度上采样）：
/// 给上/下两行 Y 与相邻两行 U/V，写出两行 RGBA（`bottom_y` 为 `None` 时只写顶行）。
#[allow(clippy::too_many_arguments)]
fn upsample_rgba_pair(
    top_y: &[u8],
    bottom_y: Option<&[u8]>,
    top_u: &[u8],
    top_v: &[u8],
    cur_u: &[u8],
    cur_v: &[u8],
    dst: &mut [u8],
    top_off: usize,
    bot_off: Option<usize>,
    len: usize,
) {
    let last_pixel_pair = (len - 1) >> 1;
    let mut tlu = top_u[0] as i32;
    let mut tlv = top_v[0] as i32;
    let mut lu = cur_u[0] as i32;
    let mut lv = cur_v[0] as i32;
    {
        let u0 = (3 * tlu + lu + 2) >> 2;
        let v0 = (3 * tlv + lv + 2) >> 2;
        put_rgba(dst, top_off, top_y[0], u0 as u8, v0 as u8);
    }
    if let Some(bo) = bot_off {
        let by = bottom_y.unwrap();
        let u0 = (3 * lu + tlu + 2) >> 2;
        let v0 = (3 * lv + tlv + 2) >> 2;
        put_rgba(dst, bo, by[0], u0 as u8, v0 as u8);
    }
    for x in 1..=last_pixel_pair {
        let tu = top_u[x] as i32;
        let tv = top_v[x] as i32;
        let cuv = cur_u[x] as i32;
        let cvv = cur_v[x] as i32;
        let avgu = tlu + tu + lu + cuv + 8;
        let avgv = tlv + tv + lv + cvv + 8;
        let d12u = (avgu + 2 * (tu + lu)) >> 3;
        let d12v = (avgv + 2 * (tv + lv)) >> 3;
        let d03u = (avgu + 2 * (tlu + cuv)) >> 3;
        let d03v = (avgv + 2 * (tlv + cvv)) >> 3;
        {
            let u0 = (d12u + tlu) >> 1;
            let v0 = (d12v + tlv) >> 1;
            let u1 = (d03u + tu) >> 1;
            let v1 = (d03v + tv) >> 1;
            put_rgba(dst, top_off + (2 * x - 1) * 4, top_y[2 * x - 1], u0 as u8, v0 as u8);
            put_rgba(dst, top_off + (2 * x) * 4, top_y[2 * x], u1 as u8, v1 as u8);
        }
        if let Some(bo) = bot_off {
            let by = bottom_y.unwrap();
            let u0 = (d03u + lu) >> 1;
            let v0 = (d03v + lv) >> 1;
            let u1 = (d12u + cuv) >> 1;
            let v1 = (d12v + cvv) >> 1;
            put_rgba(dst, bo + (2 * x - 1) * 4, by[2 * x - 1], u0 as u8, v0 as u8);
            put_rgba(dst, bo + (2 * x) * 4, by[2 * x], u1 as u8, v1 as u8);
        }
        tlu = tu;
        tlv = tv;
        lu = cuv;
        lv = cvv;
    }
    if (len & 1) == 0 {
        let u0 = (3 * tlu + lu + 2) >> 2;
        let v0 = (3 * tlv + lv + 2) >> 2;
        put_rgba(dst, top_off + (len - 1) * 4, top_y[len - 1], u0 as u8, v0 as u8);
        if let Some(bo) = bot_off {
            let by = bottom_y.unwrap();
            let u0 = (3 * lu + tlu + 2) >> 2;
            let v0 = (3 * lv + tlv + 2) >> 2;
            put_rgba(dst, bo + (len - 1) * 4, by[len - 1], u0 as u8, v0 as u8);
        }
    }
}

/// 4×4 亮度模式的树（§11.2），`prob` 是 9 个概率。
fn parse_bmode(br: &mut Bool, p: &[u8]) -> u8 {
    if br.bit(p[0]) == 0 {
        return 0; // B_DC_PRED
    }
    if br.bit(p[1]) == 0 {
        return 1; // B_TM_PRED
    }
    if br.bit(p[2]) == 0 {
        return 2; // B_VE_PRED
    }
    if br.bit(p[3]) == 0 {
        // 节点 8：KE，或节点 10：RD / VR
        return if br.bit(p[4]) == 0 {
            3 // HE
        } else if br.bit(p[5]) == 0 {
            4 // RD
        } else {
            5 // VR
        };
    }
    if br.bit(p[6]) == 0 {
        return 6; // LD
    }
    if br.bit(p[7]) == 0 {
        return 7; // B_VL_PRED
    }
    if br.bit(p[8]) == 0 {
        8 // B_HD_PRED
    } else {
        9 // B_HU_PRED
    }
}

/// §13.3 的 `ParseResiduals`：解一个宏块的全部系数，并算出新的非零上下文。
///
/// 返回 (non_zero_y, non_zero_uv, 新的上方 nz, 新的左方 nz, 新的 DC 上下文)。
/// `bands` 是 `[type(4)][band(17)][ctx(3)][p(11)]` 的扁平副本。
#[allow(clippy::too_many_arguments)]
fn parse_residuals(
    tok: &mut Bool,
    bands: &[u8],
    q: &Quant,
    mb: &mut MbData,
    above_nz: u8,
    left_nz: u8,
    above_dc: u8,
    left_dc: u8,
) -> (u32, u32, u8, u8, Option<(u8, u8)>) {
    // 概率表布局：[type(4)][band(8)][ctx(3)][p(11)]
    const TS: usize = 8 * 33;
    for v in mb.coeffs.iter_mut() {
        *v = 0;
    }
    let first;
    let ac_type;
    let mut dc_change = None;
    if !mb.is_i4x4 {
        let mut dc = [0i16; 16];
        let ctx = (above_dc + left_dc) as usize;
        let nz = get_coeffs(tok, &bands[TS..2 * TS], ctx, &q.y2, 0, &mut dc);
        if std::env::var("PRISM_VP8_DEBUG").is_ok() {
            eprintln!(" y2 nz={} dc0={} ctx={} qy2={:?}", nz, dc[0], ctx, q.y2);
        }
        let nd = (nz > 0) as u8;
        dc_change = Some((nd, nd));
        if nz > 1 {
            let w = wht(&dc);
            for n in 0..16 {
                mb.coeffs[n * 16] = w[n];
            }
        } else {
            let dc0 = (dc[0] as i32 + 3) >> 3;
            for n in 0..16 {
                mb.coeffs[n * 16] = dc0 as i16;
            }
        }
        first = 1;
        ac_type = 0;
    } else {
        first = 0;
        ac_type = 3;
    }
    let acb = &bands[ac_type * TS..(ac_type + 1) * TS];

    let mut tnz = above_nz & 0x0f;
    let mut lnz = left_nz & 0x0f;
    let mut non_zero_y = 0u32;
    for y in 0..4 {
        let mut l = lnz & 1;
        let mut nz_coeffs = 0u32;
        for x in 0..4 {
            let ctx = (l + (tnz & 1)) as usize;
            let blk = (y * 4 + x) * 16;
            let mut tmp = [0i16; 16];
            let nz = get_coeffs(tok, acb, ctx, &q.y1, first, &mut tmp);
            // 16×16 的 AC 从 n=1 起，tmp[0] 是 WHT 落下的 DC，不能覆盖
            for i in first..16 {
                mb.coeffs[blk + i] = tmp[i];
            }
            l = (nz > first) as u8;
            tnz = (tnz >> 1) | (l << 7);
            let code = if nz > 3 {
                3
            } else if nz > 1 {
                2
            } else {
                (mb.coeffs[blk] != 0) as u32
            };
            nz_coeffs = (nz_coeffs << 2) | code;
        }
        tnz >>= 4;
        lnz = (lnz >> 1) | (l << 7);
        non_zero_y = (non_zero_y << 8) | nz_coeffs;
    }
    let mut out_t = tnz;
    let mut out_l = lnz >> 4;

    let mut non_zero_uv = 0u32;
    for ch in [0usize, 2] {
        let mut nz_coeffs = 0u32;
        let mut tz = above_nz >> (4 + ch);
        let mut lz = left_nz >> (4 + ch);
        for y in 0..2 {
            let mut l = lz & 1;
            for x in 0..2 {
                let ctx = (l + (tz & 1)) as usize;
                let blk = (16 + ch * 2 + y * 2 + x) * 16;
                let mut tmp = [0i16; 16];
                let nz = get_coeffs(tok, &bands[2 * TS..3 * TS], ctx, &q.uv, 0, &mut tmp);
                for i in 0..16 {
                    mb.coeffs[blk + i] = tmp[i];
                }
                l = (nz > 0) as u8;
                tz = (tz >> 1) | (l << 3);
                let code = if nz > 3 {
                    3
                } else if nz > 1 {
                    2
                } else {
                    (mb.coeffs[blk] != 0) as u32
                };
                nz_coeffs = (nz_coeffs << 2) | code;
            }
            tz >>= 2;
            lz = (lz >> 1) | (l << 5);
        }
        non_zero_uv |= nz_coeffs << (4 * ch);
        out_t |= (tz << 4) << ch;
        out_l |= (lz & 0xf0) << ch;
    }
    (non_zero_y, non_zero_uv, out_t, out_l, dc_change)
}
// ---------------------------------------------------------------- 变换与重建

#[inline]
fn clip8(v: i32) -> i32 {
    if (v & !0xff) == 0 {
        v
    } else if v < 0 {
        0
    } else {
        255
    }
}

/// libwebp 的 `VP8Clip8`：值在 [0, 256<<6) 内就右移 6 位，否则夹到 0 / 255。
#[inline]
fn clip_yuv(v: i32) -> i32 {
    if (v & !0x3fff) == 0 {
        v >> 6
    } else if v < 0 {
        0
    } else {
        255
    }
}

#[inline]
fn mult_hi(v: i32, c: i32) -> i32 {
    (v * c) >> 8
}

#[inline]
fn ac3_mul1(x: i32) -> i32 {
    // sin(pi/8)*sqrt(2)：35468/65536
    (x * 35468) >> 16
}

#[inline]
fn ac3_mul2(x: i32) -> i32 {
    // cos(pi/8)*sqrt(2) = 1 + (20091/65536)
    x + ((x * 20091) >> 16)
}

#[inline]
fn store(o: &mut [u8; 16], x: usize, y: usize, base: i32, v: i32) {
    let i = x + y * 4;
    o[i] = clip8(o[i] as i32 + ((base + v) >> 3)) as u8;
}

/// 完整的 4×4 反变换（§14.4 `TransformOne`），结果加到 `out` 的预测值上。
fn transform_one(inp: &[i16; 16], out: &mut [u8; 16]) {
    // §14.4 `short_idct4x4llm_c`：第一遍竖直、第二遍水平，两遍都不能转置
    let mut c = [0i32; 16];
    for i in 0..4 {
        let a1 = inp[i] as i32 + inp[i + 8] as i32;
        let b1 = inp[i] as i32 - inp[i + 8] as i32;
        let c1 = ac3_mul1(inp[i + 4] as i32) - ac3_mul2(inp[i + 12] as i32);
        let d1 = ac3_mul2(inp[i + 4] as i32) + ac3_mul1(inp[i + 12] as i32);
        c[i] = a1 + d1;
        c[4 + i] = b1 + c1;
        c[8 + i] = b1 - c1;
        c[12 + i] = a1 - d1;
    }
    for i in 0..4 {
        let r = i * 4;
        let dc = c[r] + 4;
        let a = dc + c[r + 2];
        let b = dc - c[r + 2];
        let cc = ac3_mul1(c[r + 1] as i32) - ac3_mul2(c[r + 3] as i32);
        let d = ac3_mul2(c[r + 1] as i32) + ac3_mul1(c[r + 3] as i32);
        store(out, 0, i, a, d);
        store(out, 1, i, b, cc);
        store(out, 2, i, b, -cc);
        store(out, 3, i, a, -d);
    }
}

/// 只有 in[0] / in[1] / in[4] 非零时的简化反变换（`TransformAC3`）。
fn transform_ac3(inp: &[i16; 16], out: &mut [u8; 16]) {
    // 只有 DC/AC0/AC1 三种情况也走完整变换（正确性优先）
    transform_one(inp, out);
}

#[allow(dead_code)]
fn transform_ac3_fast(inp: &[i16; 16], out: &mut [u8; 16]) {
    let a = inp[0] as i32 + 4;
    let c4 = ac3_mul2(inp[4] as i32);
    let d4 = ac3_mul1(inp[4] as i32);
    let c1 = ac3_mul2(inp[1] as i32);
    let d1 = ac3_mul1(inp[1] as i32);
    store(out, 0, 0, a, d4 + d1);
    store(out, 1, 0, a, d4 + c1);
    store(out, 2, 0, a, d4 - c1);
    store(out, 3, 0, a, d4 - d1);
    store(out, 0, 1, a, c4 + d1);
    store(out, 1, 1, a, c4 + c1);
    store(out, 2, 1, a, c4 - c1);
    store(out, 3, 1, a, c4 - d1);
    store(out, 0, 2, a, -c4 + d1);
    store(out, 1, 2, a, -c4 + c1);
    store(out, 2, 2, a, -c4 - c1);
    store(out, 3, 2, a, -c4 - d1);
    store(out, 0, 3, a, -d4 + d1);
    store(out, 1, 3, a, -d4 + c1);
    store(out, 2, 3, a, -d4 - c1);
    store(out, 3, 3, a, -d4 - d1);
}

/// 只有 DC 时的反变换（`TransformDC`）。
fn transform_dc(inp: &[i16; 16], out: &mut [u8; 16]) {
    let dc = inp[0] as i32 + 4;
    for i in 0..16 {
        out[i] = clip8(out[i] as i32 + (dc >> 3)) as u8;
    }
}

/// 16 个 4×4 块 DC 的 Walsh-Hadamard 反变换（§14.3）。
fn wht(inp: &[i16; 16]) -> [i16; 16] {
    let mut tmp = [0i32; 16];
    for i in 0..4 {
        let a0 = inp[i] as i32 + inp[12 + i] as i32;
        let a1 = inp[4 + i] as i32 + inp[8 + i] as i32;
        let a2 = inp[4 + i] as i32 - inp[8 + i] as i32;
        let a3 = inp[i] as i32 - inp[12 + i] as i32;
        tmp[i] = a0 + a1;
        tmp[8 + i] = a0 - a1;
        tmp[4 + i] = a3 + a2;
        tmp[12 + i] = a3 - a2;
    }
    let mut out = [0i16; 16];
    for i in 0..4 {
        let dc = tmp[i * 4] + 3;
        let a0 = dc + tmp[3 + i * 4];
        let a1 = tmp[1 + i * 4] + tmp[2 + i * 4];
        let a2 = tmp[1 + i * 4] - tmp[2 + i * 4];
        let a3 = dc - tmp[3 + i * 4];
        out[i * 4] = ((a0 + a1) >> 3) as i16;
        out[i * 4 + 1] = ((a3 + a2) >> 3) as i16;
        out[i * 4 + 2] = ((a0 - a1) >> 3) as i16;
        out[i * 4 + 3] = ((a3 - a2) >> 3) as i16;
    }
    out
}

#[inline]
fn avg2(a: u8, b: u8) -> u8 {
    ((a as i32 + b as i32 + 1) >> 1) as u8
}

#[inline]
fn avg3(a: u8, b: u8, c: u8) -> u8 {
    ((a as i32 + 2 * b as i32 + c as i32 + 2) >> 2) as u8
}

/// 4×4 帧内预测（§14.2）。`t` 是顶部 4 个样本，`tr` 是右上 4 个，`l` 是左侧 4 个，
/// `tl` 是左上角样本。
fn pred4(mode: u8, tl: u8, t: &[u8; 4], tr: &[u8; 4], l: &[u8; 4]) -> [u8; 16] {
    let mut o = [0u8; 16];
    let mut top = [0u8; 8];
    top[..4].copy_from_slice(t);
    top[4..].copy_from_slice(tr);
    let x = |i: usize| top[i];
    match mode {
        0 => {
            // DC
            let mut dc = 4 + t.iter().map(|&v| v as i32).sum::<i32>()
                + l.iter().map(|&v| v as i32).sum::<i32>();
            dc >>= 3;
            for i in 0..16 {
                o[i] = dc as u8;
            }
        }
        1 => {
            // TM
            for yy in 0..4 {
                for xx in 0..4 {
                    o[xx + yy * 4] = clip8(t[xx] as i32 + l[yy] as i32 - tl as i32) as u8;
                }
            }
        }
        2 => {
            // VE
            let v = [
                avg3(tl, t[0], t[1]),
                avg3(t[0], t[1], t[2]),
                avg3(t[1], t[2], t[3]),
                avg3(t[2], t[3], tr[0]),
            ];
            for yy in 0..4 {
                for xx in 0..4 {
                    o[xx + yy * 4] = v[xx];
                }
            }
        }
        3 => {
            // HE
            let (a, b, c, d, e) = (tl, l[0], l[1], l[2], l[3]);
            for xx in 0..4 {
                o[xx] = avg3(a, b, c);
                o[xx + 4] = avg3(b, c, d);
                o[xx + 8] = avg3(c, d, e);
                o[xx + 12] = avg3(d, e, e);
            }
        }
        6 => {
            // LD（左下，45°）
            let (a, b, c, d, e, f, g, h) = (x(0), x(1), x(2), x(3), x(4), x(5), x(6), x(7));
            o[0] = avg3(a, b, c);
            o[1] = avg3(b, c, d);
            o[4] = o[1];
            o[2] = avg3(c, d, e);
            o[5] = o[2];
            o[8] = o[2];
            o[3] = avg3(d, e, f);
            o[6] = o[3];
            o[9] = o[3];
            o[12] = o[3];
            o[7] = avg3(e, f, g);
            o[10] = o[7];
            o[13] = o[7];
            o[11] = avg3(f, g, h);
            o[14] = o[11];
            o[15] = avg3(g, h, h);
        }
        4 => {
            // RD（右下，-45°）
            let ii = l[0];
            let jj = l[1];
            let kk = l[2];
            let ll = l[3];
            let xx = tl;
            let (a, b, c, d) = (x(0), x(1), x(2), x(3));
            o[12] = avg3(jj, kk, ll);
            o[13] = avg3(ii, jj, kk);
            o[8] = o[13];
            o[14] = avg3(xx, ii, jj);
            o[9] = o[14];
            o[4] = o[14];
            o[15] = avg3(a, xx, ii);
            o[10] = o[15];
            o[5] = o[15];
            o[0] = o[15];
            o[11] = avg3(b, a, xx);
            o[6] = o[11];
            o[1] = o[11];
            o[7] = avg3(c, b, a);
            o[2] = o[7];
            o[3] = avg3(d, c, b);
        }
        5 => {
            // VR（竖右，约 27°）
            let ii = l[0];
            let jj = l[1];
            let kk = l[2];
            let xx = tl;
            let (a, b, c, d) = (x(0), x(1), x(2), x(3));
            o[0] = avg2(xx, a);
            o[9] = o[0];
            o[1] = avg2(a, b);
            o[10] = o[1];
            o[2] = avg2(b, c);
            o[11] = o[2];
            o[3] = avg2(c, d);
            o[12] = avg3(kk, jj, ii);
            o[8] = avg3(jj, ii, xx);
            o[4] = avg3(ii, xx, a);
            o[13] = o[4];
            o[5] = avg3(xx, a, b);
            o[14] = o[5];
            o[6] = avg3(a, b, c);
            o[15] = o[6];
            o[7] = avg3(b, c, d);
        }
        7 => {
            // VL（竖左，约 -27°）
            let (a, b, c, d, e, f, g, h) = (x(0), x(1), x(2), x(3), x(4), x(5), x(6), x(7));
            o[0] = avg2(a, b);
            o[1] = avg2(b, c);
            o[8] = o[1];
            o[2] = avg2(c, d);
            o[9] = o[2];
            o[3] = avg2(d, e);
            o[10] = o[3];
            o[4] = avg3(a, b, c);
            o[5] = avg3(b, c, d);
            o[12] = o[5];
            o[6] = avg3(c, d, e);
            o[13] = o[6];
            o[7] = avg3(d, e, f);
            o[14] = o[7];
            o[11] = avg3(e, f, g);
            o[15] = avg3(f, g, h);
        }
        8 => {
            // HD（横下，约 27°）
            let ii = l[0];
            let jj = l[1];
            let kk = l[2];
            let ll = l[3];
            let xx = tl;
            let (a, b, c) = (x(0), x(1), x(2));
            o[0] = avg2(ii, xx);
            o[6] = o[0];
            o[1] = avg3(ii, xx, a);
            o[7] = o[1];
            o[2] = avg3(xx, a, b);
            o[3] = avg3(a, b, c);
            o[4] = avg2(jj, ii);
            o[10] = o[4];
            o[5] = avg3(jj, ii, xx);
            o[11] = o[5];
            o[8] = avg2(kk, jj);
            o[14] = o[8];
            o[9] = avg3(kk, jj, ii);
            o[15] = o[9];
            o[12] = avg2(ll, kk);
            o[13] = avg3(ll, kk, jj);
        }
        _ => {
            // HU（右上偏横）
            let ii = l[0];
            let jj = l[1];
            let kk = l[2];
            let ll = l[3];
            o[0] = avg2(ii, jj);
            o[2] = avg2(jj, kk);
            o[4] = o[2];
            o[6] = avg2(kk, ll);
            o[8] = o[6];
            o[1] = avg3(ii, jj, kk);
            o[3] = avg3(jj, kk, ll);
            o[5] = o[3];
            o[7] = avg3(kk, ll, ll);
            o[9] = o[7];
            o[11] = ll;
            o[10] = ll;
            o[12] = ll;
            o[13] = ll;
            o[14] = ll;
            o[15] = ll;
        }
    }
    o
}

/// 16×16 亮度预测（§14.2），返回 256 个样本（行主序）。
fn pred16(mode: u8, tl: u8, top: &[u8; 16], left: &[u8; 16], has_top: bool, has_left: bool) -> [u8; 256] {
    let mut o = [0u8; 256];
    match mode {
        0 => {
            let v = match (has_top, has_left) {
                (true, true) => {
                    let mut dc = 16i32;
                    for i in 0..16 {
                        dc += top[i] as i32 + left[i] as i32;
                    }
                    (dc >> 5) as u8
                }
                (true, false) => {
                    let mut dc = 8i32;
                    for i in 0..16 {
                        dc += top[i] as i32;
                    }
                    (dc >> 4) as u8
                }
                (false, true) => {
                    let mut dc = 8i32;
                    for i in 0..16 {
                        dc += left[i] as i32;
                    }
                    (dc >> 4) as u8
                }
                (false, false) => 0x80,
            };
            for i in 0..256 {
                o[i] = v;
            }
        }
        1 => {
            for y in 0..16 {
                for x in 0..16 {
                    o[x + y * 16] = clip8(top[x] as i32 + left[y] as i32 - tl as i32) as u8;
                }
            }
        }
        2 => {
            for y in 0..16 {
                o[y * 16..y * 16 + 16].copy_from_slice(top);
            }
        }
        _ => {
            for y in 0..16 {
                for x in 0..16 {
                    o[x + y * 16] = left[y];
                }
            }
        }
    }
    o
}

/// 8×8 色度预测（§14.2）。
fn pred8(mode: u8, tl: u8, top: &[u8; 8], left: &[u8; 8], has_top: bool, has_left: bool) -> [u8; 64] {
    let mut o = [0u8; 64];
    match mode {
        0 => {
            let v = match (has_top, has_left) {
                (true, true) => {
                    let mut dc = 8i32;
                    for i in 0..8 {
                        dc += top[i] as i32 + left[i] as i32;
                    }
                    (dc >> 4) as u8
                }
                (true, false) => {
                    let mut dc = 4i32;
                    for i in 0..8 {
                        dc += top[i] as i32;
                    }
                    (dc >> 3) as u8
                }
                (false, true) => {
                    let mut dc = 4i32;
                    for i in 0..8 {
                        dc += left[i] as i32;
                    }
                    (dc >> 3) as u8
                }
                (false, false) => 0x80,
            };
            for i in 0..64 {
                o[i] = v;
            }
        }
        1 => {
            for y in 0..8 {
                for x in 0..8 {
                    o[x + y * 8] = clip8(top[x] as i32 + left[y] as i32 - tl as i32) as u8;
                }
            }
        }
        2 => {
            for y in 0..8 {
                o[y * 8..y * 8 + 8].copy_from_slice(top);
            }
        }
        _ => {
            for y in 0..8 {
                for x in 0..8 {
                    o[x + y * 8] = left[y];
                }
            }
        }
    }
    o
}

// ---------------------------------------------------------------- 宏块重建

#[allow(clippy::too_many_arguments)]
/// PRISM_VP8_MB="x,y" 时只对指定宏块打印中间量，未设置时默认打印 (0,1)
fn dbg_mb(mx: usize, my: usize) -> bool {
    let Ok(spec) = std::env::var("PRISM_VP8_MB") else {
        return mx == 0 && my == 1;
    };
    let mut it = spec.split(',');
    let x: usize = it.next().and_then(|v| v.trim().parse().ok()).unwrap_or(0);
    let y: usize = it.next().and_then(|v| v.trim().parse().ok()).unwrap_or(1);
    mx == x && my == y
}

fn reconstruct(
    mb: &MbData,
    mb_x: usize,
    mb_y: usize,
    pw: usize,
    cw: usize,
    rec_y: &mut [u8],
    rec_u: &mut [u8],
    rec_v: &mut [u8],
) {
    let x0 = mb_x * 16;
    let y0 = mb_y * 16;
    let has_top = mb_y > 0;
    let has_left = mb_x > 0;
    // 边界样本：顶行（y=-1）在最上面一行为 127，左列（x=-1）在最左为 129
    let tl = if !has_top {
        127
    } else if !has_left {
        129
    } else {
        rec_y[(y0 - 1) * pw + x0 - 1]
    };

    if mb.is_i4x4 {
        for n in 0..16 {
            let (bx, by) = SCAN[n];
            let bx0 = x0 + bx * 4;
            let by0 = y0 + by * 4;
            let mut left = [0u8; 4];
            // 上方参考行：MB 内 by0>0 用上一行；MB 第一行则看是不是顶边
            let ty = if by0 > 0 {
                Some(by0 - 1)
            } else if has_top {
                Some(y0 - 1)
            } else {
                None
            };
            let mut top = [127u8; 4];
            let mut tr = [127u8; 4];
            let mut tlv = 127u8;
            if let Some(ty) = ty {
                top.copy_from_slice(&rec_y[ty * pw + bx0..ty * pw + bx0 + 4]);
                if bx == 3 {
                    // §12.3：宏块右边缘子块（3/7/11/15）的「右上」4 个像素
                    // 只能取宏块上方那一行的 (-1,16..19)；越界用 (-1,15) 填充
                    if has_top {
                        let r = (y0 - 1) * pw;
                        if x0 + 19 < pw {
                            tr.copy_from_slice(&rec_y[r + x0 + 16..r + x0 + 20]);
                        } else {
                            tr = [rec_y[r + x0 + 15]; 4];
                        }
                    } else {
                        tr = [127u8; 4];
                    }
                } else if bx0 + 7 < pw {
                    tr.copy_from_slice(&rec_y[ty * pw + bx0 + 4..ty * pw + bx0 + 8]);
                } else {
                    tr = [top[3]; 4];
                }
                tlv = if bx0 == 0 { 129 } else { rec_y[ty * pw + bx0 - 1] };
            }
            for i in 0..4 {
                left[i] = if bx0 == 0 { 129 } else { rec_y[(by0 + i) * pw + bx0 - 1] };
            }
            let mut blk = pred4(mb.imodes[n], tlv, &top, &tr, &left);
            if std::env::var("PRISM_VP8_DEBUG").is_ok() && dbg_mb(mb_x, mb_y) && n == 0 {
                eprintln!(
                    " i4 dbg n={} mode={} tlv={} top={:?} left={:?} blk={:?}",
                    n, mb.imodes[n], tlv, top, left, &blk[..4]
                );
            }
            let bits = (mb.nz_y >> (30 - 2 * n as u32)) & 3;
            let co = &mb.coeffs[n * 16..n * 16 + 16];
            let mut c16 = [0i16; 16];
            c16.copy_from_slice(co);
            if std::env::var("PRISM_VP8_DEBUG").is_ok() && dbg_mb(mb_x, mb_y) && n == 0 {
                eprintln!(" i4 n0 bits={} c16[0..6]={:?}", bits, &c16[..6]);
            }
            let pred0 = blk[0];
            match bits {
                3 => transform_one(&c16, &mut blk),
                2 => transform_ac3(&c16, &mut blk),
                1 => transform_dc(&c16, &mut blk),
                _ => {}
            }
            if std::env::var("PRISM_VP8_DEBUG").is_ok() && dbg_mb(mb_x, mb_y) && n < 3 {
                eprintln!("   >> n={n} pred={pred0} out={} dc={} ac0={}", blk[0], c16[0], c16[1]);
            }
            if std::env::var("PRISM_VP8_DEBUG").is_ok() && dbg_mb(mb_x, mb_y) && n < 3 {
                eprintln!(
                    " i4[{n}] mode={} tl={} top0={} left0={} pred0={} bits={} c0={} out0={}",
                    mb.imodes[n], tlv, top[0], left[0], blk[0], bits, c16[0], c16[0]
                );
            }
            for i in 0..4 {
                let d = (by0 + i) * pw + bx0;
                rec_y[d..d + 4].copy_from_slice(&blk[i * 4..i * 4 + 4]);
            }
        }
    } else {
        let mut top = [0u8; 16];
        let mut left = [0u8; 16];
        if has_top {
            top.copy_from_slice(&rec_y[(y0 - 1) * pw + x0..(y0 - 1) * pw + x0 + 16]);
        } else {
            top = [127; 16];
        }
        for i in 0..16 {
            left[i] = if has_left { rec_y[(y0 + i) * pw + x0 - 1] } else { 129 };
        }
        let pred = pred16(mb.imodes[0], tl, &top, &left, has_top, has_left);
        if std::env::var("PRISM_VP8_DEBUG").is_ok() && dbg_mb(mb_x, mb_y) {
            for n in 0..16 {
                eprintln!(" blk{} nz={} co={:?}", n, (mb.nz_y >> (30 - 2 * n as u32)) & 3, &mb.coeffs[n * 16..n * 16 + 16]);
            }
            eprintln!(
                " 16x16 dbg mode={} tl={} top0={} left0={} pred0={} nzy={:08x} co0={}",
                mb.imodes[0], tl, top[0], left[0], pred[0], mb.nz_y, mb.coeffs[0]
            );
        }
        for i in 0..16 {
            let d = (y0 + i) * pw + x0;
            rec_y[d..d + 16].copy_from_slice(&pred[i * 16..i * 16 + 16]);
        }
        if mb.nz_y != 0 {
            for n in 0..16 {
                let bits = (mb.nz_y >> (30 - 2 * n as u32)) & 3;
                if bits == 0 {
                    continue;
                }
                let (bx, by) = SCAN[n];
                let bx0 = x0 + bx * 4;
                let by0 = y0 + by * 4;
                let mut blk = [0u8; 16];
                for i in 0..4 {
                    blk[i * 4..i * 4 + 4]
                        .copy_from_slice(&rec_y[(by0 + i) * pw + bx0..(by0 + i) * pw + bx0 + 4]);
                }
                let co = &mb.coeffs[n * 16..n * 16 + 16];
                let mut c16 = [0i16; 16];
                c16.copy_from_slice(co);
                match bits {
                    3 => transform_one(&c16, &mut blk),
                    2 => transform_ac3(&c16, &mut blk),
                    _ => transform_dc(&c16, &mut blk),
                }
                for i in 0..4 {
                    let d = (by0 + i) * pw + bx0;
                    rec_y[d..d + 4].copy_from_slice(&blk[i * 4..i * 4 + 4]);
                }
            }
        }
    }

    if std::env::var("PRISM_VP8_DEBUG").is_ok() && dbg_mb(mb_x, mb_y) {
        eprintln!(" after recon mb(0,1) rec_y[16]={:?}", &rec_y[y0 * pw..y0 * pw + 8]);
    }
    // ---- 色度
    let cx0 = x0 / 2;
    let cy0 = y0 / 2;
    recon_chroma(rec_u, mb, cx0, cy0, cw, mb_x, mb_y, true);
    recon_chroma(rec_v, mb, cx0, cy0, cw, mb_x, mb_y, false);
}

/// 重建一个 8×8 色度宏块（U 或 V）。
#[allow(clippy::too_many_arguments)]
fn recon_chroma(
    plane: &mut [u8],
    mb: &MbData,
    cx0: usize,
    cy0: usize,
    cw: usize,
    mb_x: usize,
    mb_y: usize,
    is_u: bool,
) {
    let has_top = mb_y > 0;
    let has_left = mb_x > 0;
    let ctl = if !has_top {
        127
    } else if !has_left {
        129
    } else {
        plane[(cy0 - 1) * cw + cx0 - 1]
    };
    let mut top = [0u8; 8];
    let mut left = [0u8; 8];
    if has_top {
        top.copy_from_slice(&plane[(cy0 - 1) * cw + cx0..(cy0 - 1) * cw + cx0 + 8]);
    } else {
        top = [127; 8];
    }
    for i in 0..8 {
        left[i] = if has_left { plane[(cy0 + i) * cw + cx0 - 1] } else { 129 };
    }
    let pred = pred8(mb.uvmode, ctl, &top, &left, has_top, has_left);

    for i in 0..8 {
        let d = (cy0 + i) * cw + cx0;
        plane[d..d + 8].copy_from_slice(&pred[i * 8..i * 8 + 8]);
    }
    let bits = if is_u { mb.nz_uv & 0xff } else { (mb.nz_uv >> 8) & 0xff };
    if std::env::var("PRISM_VP8_DEBUG").is_ok() && dbg_mb(mb_x, mb_y) {
        eprintln!(
            " chroma dbg u={} mode={} has_top={} has_left={} ctl={} top0={} left0={} pred0={} bits={:04x} c0={}",
            is_u, mb.uvmode, has_top, has_left, ctl, top[0], left[0], pred[0], bits,
            if is_u { mb.coeffs[256] } else { mb.coeffs[320] }
        );
    }
    if bits == 0 {
        return;
    }
    let base = if is_u { 256 } else { 320 };
    let full = bits & 0xaa != 0;
    for n in 0..4 {
        let co = &mb.coeffs[base + n * 16..base + n * 16 + 16];
        if !full && co[0] == 0 {
            continue;
        }
        let bx0 = cx0 + (n % 2) * 4;
        let by0 = cy0 + (n / 2) * 4;
        let mut blk = [0u8; 16];
        for i in 0..4 {
            blk[i * 4..i * 4 + 4]
                .copy_from_slice(&plane[(by0 + i) * cw + bx0..(by0 + i) * cw + bx0 + 4]);
        }
        let mut c16 = [0i16; 16];
        c16.copy_from_slice(co);
        if full {
            transform_one(&c16, &mut blk);
        } else {
            transform_dc(&c16, &mut blk);
        }
        for i in 0..4 {
            let d = (by0 + i) * cw + bx0;
            plane[d..d + 4].copy_from_slice(&blk[i * 4..i * 4 + 4]);
        }
    }
}

// ---------------------------------------------------------------- 环内滤波（§15）

#[inline]
fn sclip1(v: i32) -> i32 {
    v.clamp(-128, 127)
}

#[inline]
fn sclip2(v: i32) -> i32 {
    v.clamp(-16, 15)
}

#[inline]
fn do_filter2(b: &mut [u8], p: isize, step: isize) {
    let p1 = b[(p - 2 * step) as usize] as i32;
    let p0 = b[(p - step) as usize] as i32;
    let q0 = b[p as usize] as i32;
    let q1 = b[(p + step) as usize] as i32;
    let a = 3 * (q0 - p0) + sclip1(p1 - q1);
    let a1 = sclip2((a + 4) >> 3);
    let a2 = sclip2((a + 3) >> 3);
    b[(p - step) as usize] = clip8(p0 + a2) as u8;
    b[p as usize] = clip8(q0 - a1) as u8;
}

#[inline]
fn do_filter4(b: &mut [u8], p: isize, step: isize) {
    let p1 = b[(p - 2 * step) as usize] as i32;
    let p0 = b[(p - step) as usize] as i32;
    let q0 = b[p as usize] as i32;
    let q1 = b[(p + step) as usize] as i32;
    let a = 3 * (q0 - p0);
    let a1 = sclip2((a + 4) >> 3);
    let a2 = sclip2((a + 3) >> 3);
    let a3 = (a1 + 1) >> 1;
    b[(p - 2 * step) as usize] = clip8(p1 + a3) as u8;
    b[(p - step) as usize] = clip8(p0 + a2) as u8;
    b[p as usize] = clip8(q0 - a1) as u8;
    b[(p + step) as usize] = clip8(q1 - a3) as u8;
}

#[inline]
fn do_filter6(b: &mut [u8], p: isize, step: isize) {
    let p2 = b[(p - 3 * step) as usize] as i32;
    let p1 = b[(p - 2 * step) as usize] as i32;
    let p0 = b[(p - step) as usize] as i32;
    let q0 = b[p as usize] as i32;
    let q1 = b[(p + step) as usize] as i32;
    let q2 = b[(p + 2 * step) as usize] as i32;
    let a = sclip1(3 * (q0 - p0) + sclip1(p1 - q1));
    let a1 = (27 * a + 63) >> 7;
    let a2 = (18 * a + 63) >> 7;
    let a3 = (9 * a + 63) >> 7;
    b[(p - 3 * step) as usize] = clip8(p2 + a3) as u8;
    b[(p - 2 * step) as usize] = clip8(p1 + a2) as u8;
    b[(p - step) as usize] = clip8(p0 + a1) as u8;
    b[p as usize] = clip8(q0 - a1) as u8;
    b[(p + step) as usize] = clip8(q1 - a2) as u8;
    b[(p + 2 * step) as usize] = clip8(q2 - a3) as u8;
}

#[inline]
fn hev(b: &[u8], p: isize, step: isize, thresh: i32) -> bool {
    let p1 = b[(p - 2 * step) as usize] as i32;
    let p0 = b[(p - step) as usize] as i32;
    let q0 = b[p as usize] as i32;
    let q1 = b[(p + step) as usize] as i32;
    (p1 - p0).abs() > thresh || (q1 - q0).abs() > thresh
}

#[inline]
fn needs_filter(b: &[u8], p: isize, step: isize, t: i32) -> bool {
    debug_assert!(
        p + step < b.len() as isize && p - 2 * step >= 0,
        "filt oob p={p} step={step} len={}",
        b.len()
    );
    let p1 = b[(p - 2 * step) as usize] as i32;
    let p0 = b[(p - step) as usize] as i32;
    let q0 = b[p as usize] as i32;
    let q1 = b[(p + step) as usize] as i32;
    4 * (p0 - q0).abs() + (p1 - q1).abs() <= t
}

#[inline]
fn needs_filter2(b: &[u8], p: isize, step: isize, t: i32, it: i32) -> bool {
    debug_assert!(
        p + 3 * step < b.len() as isize && p - 4 * step >= 0,
        "filt2 oob p={p} step={step} len={}",
        b.len()
    );
    let p3 = b[(p - 4 * step) as usize] as i32;
    let p2 = b[(p - 3 * step) as usize] as i32;
    let p1 = b[(p - 2 * step) as usize] as i32;
    let p0 = b[(p - step) as usize] as i32;
    let q0 = b[p as usize] as i32;
    let q1 = b[(p + step) as usize] as i32;
    let q2 = b[(p + 2 * step) as usize] as i32;
    let q3 = b[(p + 3 * step) as usize] as i32;
    if 4 * (p0 - q0).abs() + (p1 - q1).abs() > t {
        return false;
    }
    (p3 - p2).abs() <= it
        && (p2 - p1).abs() <= it
        && (p1 - p0).abs() <= it
        && (q3 - q2).abs() <= it
        && (q2 - q1).abs() <= it
        && (q1 - q0).abs() <= it
}

#[allow(clippy::too_many_arguments)]
fn filter_loop(
    b: &mut [u8],
    start: isize,
    hs: isize,
    vs: isize,
    size: usize,
    thresh: i32,
    ithresh: i32,
    hev_thresh: i32,
    six: bool,
) {
    let t2 = 2 * thresh + 1;
    let mut p = start;
    for _ in 0..size {
        if needs_filter2(b, p, hs, t2, ithresh) {
            if hev(b, p, hs, hev_thresh) {
                do_filter2(b, p, hs);
            } else if six {
                do_filter6(b, p, hs);
            } else {
                do_filter4(b, p, hs);
            }
        }
        p += vs;
    }
}

#[allow(clippy::too_many_arguments)]
fn do_filter(
    mb_x: usize,
    mb_y: usize,
    ystride: usize,
    uvstride: usize,
    fi: &FInfo,
    ftype: u8,
    y: &mut [u8],
    u: &mut [u8],
    v: &mut [u8],
) {
    if fi.limit == 0 {
        return;
    }
    let limit = fi.limit;
    let il = fi.ilevel;
    if std::env::var("PRISM_VP8_FDEBUG").is_ok() && mb_x == 0 && mb_y < 2 {
        eprintln!("[f] mb({mb_x},{mb_y}) limit={limit} inner={} hev={}", fi.inner, fi.hev_thresh);
    }
    let hev_t = fi.hev_thresh;
    let yoff = (mb_y * 16 * ystride + mb_x * 16) as isize;
    let uoff = (mb_y * 8 * uvstride + mb_x * 8) as isize;
    let ys = ystride as isize;
    let us = uvstride as isize;

    if ftype == 1 {
        // simple：只处理 MB 边界，且只动 2 个像素
        if mb_x > 0 {
            // 左边（竖直）边：16 行，逐行沿 x 方向横向滤
            for k in 0..16 {
                let p = yoff + k as isize * ys;
                if needs_filter(y, p, 1, 2 * (limit + 4) + 1) {
                    do_filter2(y, p, 1);
                }
            }
        }
        if fi.inner {
            for k in 0..3 {
                for j in 0..16 {
                    let p = yoff + 4 + 4 * k as isize + j as isize * ys;
                    if needs_filter(y, p, 1, 2 * limit + 1) {
                        do_filter2(y, p, 1);
                    }
                }
            }
        }
        if mb_y > 0 {
            // 上边（水平）边：16 列，逐列沿 y 方向纵向滤
            for k in 0..16 {
                let p = yoff + k;
                if needs_filter(y, p, ys, 2 * (limit + 4) + 1) {
                    do_filter2(y, p, ys);
                }
            }
        }
        if fi.inner {
            for k in 0..3 {
                for j in 0..16 {
                    let p = yoff + 4 * (k as isize + 1) * ys + j;
                    if needs_filter(y, p, ys, 2 * limit + 1) {
                        do_filter2(y, p, ys);
                    }
                }
            }
        }
        return;
    }

    // complex
    if mb_x > 0 {
        filter_loop(y, yoff, 1, ys, 16, limit + 4, il, hev_t, true);
        filter_loop(u, uoff, 1, us, 8, limit + 4, il, hev_t, true);
        filter_loop(v, uoff, 1, us, 8, limit + 4, il, hev_t, true);
    }
    if fi.inner {
        // Y 有 3 条内边（x=4/8/12），色度 8×8 只有 1 条（x=4）
        for k in 0..3 {
            filter_loop(y, yoff + 4 + 4 * k as isize, 1, ys, 16, limit, il, hev_t, false);
        }
        filter_loop(u, uoff + 4, 1, us, 8, limit, il, hev_t, false);
        filter_loop(v, uoff + 4, 1, us, 8, limit, il, hev_t, false);
    }
    if mb_y > 0 {
        filter_loop(y, yoff, ys, 1, 16, limit + 4, il, hev_t, true);
        filter_loop(u, uoff, us, 1, 8, limit + 4, il, hev_t, true);
        filter_loop(v, uoff, us, 1, 8, limit + 4, il, hev_t, true);
    }
    if fi.inner {
        for k in 0..3 {
            filter_loop(y, yoff + 4 * (k as isize + 1) * ys, ys, 1, 16, limit, il, hev_t, false);
        }
        filter_loop(u, uoff + 4 * us, us, 1, 8, limit, il, hev_t, false);
        filter_loop(v, uoff + 4 * us, us, 1, 8, limit, il, hev_t, false);
    }
}
