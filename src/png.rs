//! 自研 PNG 解码 / 编码，配合自研 DEFLATE。位图统一为 RGBA8。

use crate::deflate::{crc32, zlib_compress, zlib_compress_parallel, zlib_decompress};

#[derive(Clone, Debug)]
pub struct Bitmap {
    pub w: usize,
    pub h: usize,
    /// RGBA，行优先，长度 = w * h * 4
    pub data: Vec<u8>,
}

impl Bitmap {
    pub fn new(w: usize, h: usize, color: [u8; 4]) -> Self {
        let mut data = vec![0u8; w * h * 4];
        for px in data.chunks_exact_mut(4) {
            px.copy_from_slice(&color);
        }
        Bitmap { w, h, data }
    }

    pub fn get(&self, x: usize, y: usize) -> [u8; 4] {
        if x >= self.w || y >= self.h {
            return [0, 0, 0, 0];
        }
        let i = (y * self.w + x) * 4;
        [self.data[i], self.data[i + 1], self.data[i + 2], self.data[i + 3]]
    }

    /// 最近邻采样，用于 `<img width/height>` 缩放。
    pub fn sample(&self, u: f32, v: f32) -> [u8; 4] {
        if self.w == 0 || self.h == 0 {
            return [0, 0, 0, 0];
        }
        let x = (u * self.w as f32).floor().max(0.0) as usize;
        let y = (v * self.h as f32).floor().max(0.0) as usize;
        self.get(x.min(self.w - 1), y.min(self.h - 1))
    }
}

fn chunk(out: &mut Vec<u8>, kind: &[u8; 4], data: &[u8]) {
    out.extend_from_slice(&(data.len() as u32).to_be_bytes());
    let mut body = Vec::with_capacity(4 + data.len());
    body.extend_from_slice(kind);
    body.extend_from_slice(data);
    out.extend_from_slice(&body);
    out.extend_from_slice(&crc32(&body).to_be_bytes());
}

/// 每行在 None/Sub/Up 中挑一个"梯度最小"的滤波器。
fn filter_row(row: &[u8], prev: Option<&[u8]>, bpp: usize) -> (u8, Vec<u8>) {
    let n = row.len();
    let score_none: u64 = row.iter().map(|&b| (b as i8).unsigned_abs() as u64).sum();
    let mut sub = vec![0u8; n];
    let mut score_sub = 0u64;
    for i in 0..n {
        let left = if i >= bpp { row[i - bpp] } else { 0 };
        sub[i] = row[i].wrapping_sub(left);
        score_sub += (sub[i] as i8).unsigned_abs() as u64;
    }
    let (mut up, mut score_up) = (vec![0u8; n], 0u64);
    if let Some(p) = prev {
        for i in 0..n {
            up[i] = row[i].wrapping_sub(p[i]);
            score_up += (up[i] as i8).unsigned_abs() as u64;
        }
    } else {
        score_up = u64::MAX;
    }
    if score_sub <= score_none && score_sub <= score_up {
        (1, sub)
    } else if score_up <= score_none {
        (2, up)
    } else {
        (0, row.to_vec())
    }
}

/// 把位图逐行做 PNG 行滤波，得到待压缩的原始流。
/// 每行只依赖自己与上一行的原始像素，因此可以按行分块并行。
fn filter_rows(img: &Bitmap, threads: usize) -> Vec<u8> {
    let stride = img.w * 4;
    let n = threads.max(1);
    let rows = |a: usize, b: usize| -> Vec<u8> {
        let mut out = Vec::with_capacity((b - a) * (stride + 1));
        for y in a..b {
            let row = &img.data[y * stride..(y + 1) * stride];
            let prev = if y > 0 { Some(&img.data[(y - 1) * stride..y * stride]) } else { None };
            let (tag, filtered) = filter_row(row, prev, 4);
            out.push(tag);
            out.extend_from_slice(&filtered);
        }
        out
    };
    if n <= 1 || img.h < 128 {
        return rows(0, img.h);
    }
    let band = img.h.div_ceil(n);
    let parts: Vec<(usize, Vec<u8>)> = std::thread::scope(|s| {
        let mut hs = Vec::new();
        let mut y = 0usize;
        while y < img.h {
            let end = (y + band).min(img.h);
            let (a, b) = (y, end);
            hs.push(s.spawn(move || (a, rows(a, b))));
            y = end;
        }
        hs.into_iter().map(|h| h.join().unwrap()).collect()
    });
    let mut raw = Vec::with_capacity(img.h * (stride + 1));
    for (_, part) in parts {
        raw.extend_from_slice(&part);
    }
    raw
}

/// 单线程编码。
pub fn encode(img: &Bitmap) -> Vec<u8> {
    encode_with(img, 1)
}

/// 多线程编码：行滤波与 deflate 都并行。
pub fn encode_parallel(img: &Bitmap, threads: usize) -> Vec<u8> {
    encode_with(img, threads.max(1))
}

fn encode_with(img: &Bitmap, threads: usize) -> Vec<u8> {
    let raw = filter_rows(img, threads);
    let comp = if threads > 1 {
        zlib_compress_parallel(&raw, threads)
    } else {
        zlib_compress(&raw)
    };

    let mut out = Vec::with_capacity(comp.len() + 128);
    out.extend_from_slice(&[0x89, b'P', b'N', b'G', 0x0D, 0x0A, 0x1A, 0x0A]);
    let mut ihdr = Vec::new();
    ihdr.extend_from_slice(&(img.w as u32).to_be_bytes());
    ihdr.extend_from_slice(&(img.h as u32).to_be_bytes());
    ihdr.extend_from_slice(&[8, 6, 0, 0, 0]); // 8bit, RGBA, deflate, 无滤波, 非隔行
    chunk(&mut out, b"IHDR", &ihdr);
    chunk(&mut out, b"IDAT", &comp);
    chunk(&mut out, b"IEND", &[]);
    out
}

fn be32(d: &[u8], i: usize) -> u32 {
    u32::from_be_bytes([d[i], d[i + 1], d[i + 2], d[i + 3]])
}

pub fn decode(data: &[u8]) -> Result<Bitmap, String> {
    const SIG: [u8; 8] = [0x89, b'P', b'N', b'G', 0x0D, 0x0A, 0x1A, 0x0A];
    if data.len() < 8 || data[..8] != SIG {
        return Err("不是 PNG 文件".into());
    }
    let (mut w, mut h) = (0usize, 0usize);
    let (mut depth, mut color_type, mut interlace) = (8u8, 6u8, 0u8);
    let mut palette: Vec<[u8; 3]> = Vec::new();
    let mut idat: Vec<u8> = Vec::new();
    let mut pos = 8usize;
    while pos + 8 <= data.len() {
        let len = be32(data, pos) as usize;
        if pos + 12 + len > data.len() {
            break;
        }
        let kind = &data[pos + 4..pos + 8];
        let body = &data[pos + 8..pos + 8 + len];
        match kind {
            b"IHDR" => {
                w = be32(body, 0) as usize;
                h = be32(body, 4) as usize;
                depth = body[8];
                color_type = body[9];
                interlace = body[12];
            }
            b"PLTE" => {
                for px in body.chunks_exact(3) {
                    palette.push([px[0], px[1], px[2]]);
                }
            }
            b"IDAT" => idat.extend_from_slice(body),
            b"IEND" => break,
            _ => {}
        }
        pos += 12 + len;
    }
    if w == 0 || h == 0 {
        return Err("PNG 缺少 IHDR".into());
    }
    if depth != 8 {
        return Err(format!("暂不支持 {depth} 位深的 PNG"));
    }
    if interlace != 0 {
        return Err("暂不支持隔行 PNG".into());
    }
    let channels = match color_type {
        0 => 1,
        2 => 3,
        3 => 1,
        4 => 2,
        6 => 4,
        other => return Err(format!("不支持的 PNG 颜色类型 {other}")),
    };
    let raw = zlib_decompress(&idat)?;
    let stride = w * channels;
    if raw.len() < (stride + 1) * h {
        return Err("PNG 数据长度不足".into());
    }
    // 反滤波：PNG 的滤波算术是模 256 的
    let mut pixels = vec![0u8; stride * h];
    for y in 0..h {
        let ft = raw[y * (stride + 1)];
        let src = &raw[y * (stride + 1) + 1..y * (stride + 1) + 1 + stride];
        let up_start = if y > 0 { (y - 1) * stride } else { 0 };
        let cur_start = y * stride;
        for x in 0..stride {
            let a = if x >= channels { pixels[cur_start + x - channels] } else { 0 };
            let b = if y > 0 { pixels[up_start + x] } else { 0 };
            let c = if y > 0 && x >= channels { pixels[up_start + x - channels] } else { 0 };
            let v = src[x];
            let out = match ft {
                0 => v,
                1 => v.wrapping_add(a),
                2 => v.wrapping_add(b),
                3 => v.wrapping_add((((a as u16) + (b as u16)) / 2) as u8),
                4 => {
                    let p = a as i16 + b as i16 - c as i16;
                    let (pa, pb, pc) = ((p - a as i16).abs(), (p - b as i16).abs(), (p - c as i16).abs());
                    let pred = if pa <= pb && pa <= pc { a } else if pb <= pc { b } else { c };
                    v.wrapping_add(pred)
                }
                _ => return Err("PNG 非法滤波类型".into()),
            };
            pixels[cur_start + x] = out;
        }
    }
    // 展开成 RGBA
    let mut img = Bitmap { w, h, data: vec![0u8; w * h * 4] };
    for y in 0..h {
        for x in 0..w {
            let si = y * stride + x * channels;
            let di = (y * w + x) * 4;
            let px = match color_type {
                0 => [pixels[si], pixels[si], pixels[si], 255],
                2 => [pixels[si], pixels[si + 1], pixels[si + 2], 255],
                3 => {
                    let idx = pixels[si] as usize;
                    let p = palette.get(idx).copied().unwrap_or([0, 0, 0]);
                    [p[0], p[1], p[2], 255]
                }
                4 => [pixels[si], pixels[si], pixels[si], pixels[si + 1]],
                _ => [pixels[si], pixels[si + 1], pixels[si + 2], pixels[si + 3]],
            };
            img.data[di..di + 4].copy_from_slice(&px);
        }
    }
    Ok(img)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn roundtrip() {
        let mut img = Bitmap::new(37, 23, [10, 20, 30, 255]);
        for y in 0..23 {
            for x in 0..37 {
                let i = (y * 37 + x) * 4;
                img.data[i] = (x * 7) as u8;
                img.data[i + 1] = (y * 11) as u8;
                // 第三个通道故意跨过 255 边界，检验模 256 的反滤波
                img.data[i + 2] = 250u8.wrapping_add((x / 2) as u8);
            }
        }
        let bytes = encode(&img);
        let back = decode(&bytes).unwrap();
        assert_eq!(back.w, 37);
        assert_eq!(back.data, img.data);
    }

    #[test]
    fn rejects_foreign_signature() {
        assert!(decode(b"GIF89a....").is_err());
    }
}
