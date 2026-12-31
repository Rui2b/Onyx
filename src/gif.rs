//! GIF 解码（GIF87a / GIF89a，取首帧）。
//!
//! 只依赖 GIF 规范里必须实现的部分：全局/局部调色板、可选的图形控制扩展
//! （透明色索引）、LZW 变长码解码。动画 GIF 只渲染第一帧——这和静态截图
//! 的语义一致，也让实现保持在几百行以内。

use crate::png::Bitmap;

/// 解码 GIF，返回首帧 RGBA 位图。
pub fn decode(data: &[u8]) -> Result<Bitmap, String> {
    if data.len() < 13 {
        return Err("GIF 文件太短".into());
    }
    let sig = &data[..6];
    if sig != b"GIF87a" && sig != b"GIF89a" {
        return Err("不是 GIF（签名不符）".into());
    }
    let w = u16::from_le_bytes([data[6], data[7]]) as usize;
    let h = u16::from_le_bytes([data[8], data[9]]) as usize;
    if w == 0 || h == 0 {
        return Err("GIF 宽高为 0".into());
    }
    let flags = data[10];
    let bg_index = data[11] as usize;
    let mut p = 13;
    let mut global: Vec<[u8; 3]> = Vec::new();
    if flags & 0x80 != 0 {
        let n = 2usize << ((flags & 0x07) as usize);
        global = read_palette(data, &mut p, n)?;
    }

    let mut transparent: Option<usize> = None;
    let mut canvas = Bitmap::new(w, h, [0, 0, 0, 0]);
    let mut frames = 0usize;

    while p < data.len() {
        let block = data[p];
        p += 1;
        match block {
            0x21 => {
                // 扩展块
                if p >= data.len() {
                    break;
                }
                let label = data[p];
                p += 1;
                match label {
                    0xF9 => {
                        // 图形控制：透明色 / 处置方式
                        let mut chunks: Vec<u8> = Vec::new();
                        while p < data.len() && data[p] != 0 {
                            let n = data[p] as usize;
                            p += 1;
                            if p + n > data.len() {
                                break;
                            }
                            chunks.extend_from_slice(&data[p..p + n]);
                            p += n;
                        }
                        p += 1; // 块终止符
                        if chunks.len() >= 4 && chunks[0] & 0x01 != 0 {
                            transparent = Some(chunks[3] as usize);
                        }
                    }
                    _ => skip_sub_blocks(data, &mut p),
                }
            }
            0x2C => {
                // 图像描述符
                if p + 9 > data.len() {
                    break;
                }
                let ix = u16::from_le_bytes([data[p], data[p + 1]]) as usize;
                let iy = u16::from_le_bytes([data[p + 2], data[p + 3]]) as usize;
                let iw = u16::from_le_bytes([data[p + 4], data[p + 5]]) as usize;
                let ih = u16::from_le_bytes([data[p + 6], data[p + 7]]) as usize;
                let iflags = data[p + 8];
                p += 9;
                let mut palette = global.clone();
                if iflags & 0x80 != 0 {
                    let n = 2usize << ((iflags & 0x07) as usize);
                    palette = read_palette(data, &mut p, n)?;
                }
                if palette.is_empty() {
                    return Err("GIF 没有调色板".into());
                }
                let interlace = iflags & 0x40 != 0;
                let min_code = data
                    .get(p)
                    .copied()
                    .ok_or_else(|| "GIF 数据截断".to_string())?;
                p += 1;
                let mut lzw: Vec<u8> = Vec::new();
                while p < data.len() && data[p] != 0 {
                    let n = data[p] as usize;
                    p += 1;
                    if p + n > data.len() {
                        break;
                    }
                    lzw.extend_from_slice(&data[p..p + n]);
                    p += n;
                }
                p += 1;
                let indices = lzw_decode(&lzw, min_code, iw * ih)?;
                // 行序：隔行扫描时要按 0,8,16.. 的顺序重新排
                let rows: Vec<usize> = if interlace {
                    let mut r = Vec::with_capacity(ih);
                    for &(start, step) in &[(0usize, 8usize), (4, 8), (2, 4), (1, 2)] {
                        let mut y = start;
                        while y < ih {
                            r.push(y);
                            y += step;
                        }
                    }
                    r
                } else {
                    (0..ih).collect()
                };
                for (k, row) in rows.iter().enumerate() {
                    let cy = iy + *row;
                    if cy >= h {
                        continue;
                    }
                    for x in 0..iw {
                        let cx = ix + x;
                        if cx >= w {
                            continue;
                        }
                        let idx = indices[k * iw + x] as usize;
                        if Some(idx) == transparent {
                            continue;
                        }
                        let rgb = palette.get(idx).copied().unwrap_or_else(|| {
                            if idx == bg_index {
                                [255, 255, 255]
                            } else {
                                [0, 0, 0]
                            }
                        });
                        let o = (cy * w + cx) * 4;
                        canvas.data[o] = rgb[0];
                        canvas.data[o + 1] = rgb[1];
                        canvas.data[o + 2] = rgb[2];
                        canvas.data[o + 3] = 255;
                    }
                }
                frames += 1;
                if frames >= 1 {
                    // 截图只需要首帧，后面的直接跳过
                    break;
                }
            }
            0x3B => break,
            _ => break,
        }
    }

    if frames == 0 {
        return Err("GIF 里没有可解码的图像块".into());
    }
    Ok(canvas)
}

fn read_palette(data: &[u8], p: &mut usize, n: usize) -> Result<Vec<[u8; 3]>, String> {
    if *p + n * 3 > data.len() {
        return Err("GIF 调色板截断".into());
    }
    let mut v = Vec::with_capacity(n);
    for i in 0..n {
        let o = *p + i * 3;
        v.push([data[o], data[o + 1], data[o + 2]]);
    }
    *p += n * 3;
    Ok(v)
}

fn skip_sub_blocks(data: &[u8], p: &mut usize) {
    while *p < data.len() && data[*p] != 0 {
        let n = data[*p] as usize;
        *p += 1 + n;
    }
    *p += 1;
}

/// GIF 的 LZW：变长码从 min+1 位起步，码表满 4096 或遇到清屏码就重置。
/// 表里存 (前缀码, 末字节, 首字节)，首字节用来处理 KwKwK 特例。
fn lzw_decode(data: &[u8], min_code: u8, expect: usize) -> Result<Vec<u8>, String> {
    let min = min_code.max(2) as usize;
    let clear = 1usize << min;
    let eoi = clear + 1;
    let mut code_size = min + 1;
    let mut next = eoi + 1;
    let mut prefix = vec![0u16; 4096];
    let mut suffix = vec![0u8; 4096];
    let mut first = vec![0u8; 4096];
    for i in 0..clear {
        suffix[i] = i as u8;
        first[i] = i as u8;
    }

    let mut out: Vec<u8> = Vec::with_capacity(expect);
    let mut bitbuf: u32 = 0;
    let mut bits: u32 = 0;
    let mut pos = 0usize;
    let mut old: Option<usize> = None;
    let mut stack: Vec<u8> = Vec::with_capacity(4096);

    while out.len() < expect {
        while bits < code_size as u32 {
            let Some(&b) = data.get(pos) else {
                return Ok(out);
            };
            pos += 1;
            bitbuf |= (b as u32) << bits;
            bits += 8;
        }
        let code = (bitbuf & ((1u32 << code_size) - 1)) as usize;
        bitbuf >>= code_size;
        bits -= code_size as u32;

        if code == clear {
            code_size = min + 1;
            next = eoi + 1;
            old = None;
            continue;
        }
        if code == eoi {
            break;
        }
        let Some(o) = old else {
            if code >= clear {
                return Err("GIF LZW 码流损坏（首码非法）".into());
            }
            out.push(suffix[code]);
            old = Some(code);
            continue;
        };
        let start = if code < next {
            code
        } else if code == next {
            o
        } else {
            return Err("GIF LZW 码流损坏".into());
        };
        stack.clear();
        if code == next {
            stack.push(first[o]);
        }
        let mut c = start;
        loop {
            stack.push(suffix[c]);
            if c < clear {
                break;
            }
            let p = prefix[c] as usize;
            if p >= c {
                return Err("GIF LZW 码流损坏（前缀环）".into());
            }
            c = p;
            if stack.len() > 4096 {
                return Err("GIF LZW 码流损坏（串过长）".into());
            }
        }
        let fc = *stack.last().unwrap();
        while let Some(b) = stack.pop() {
            out.push(b);
            if out.len() >= expect {
                break;
            }
        }
        if next < 4096 {
            prefix[next] = o as u16;
            suffix[next] = fc;
            first[next] = first[o];
            next += 1;
            if next == (1usize << code_size) && code_size < 12 {
                code_size += 1;
            }
        }
        old = Some(code);
    }

    out.resize(expect, 0);
    Ok(out)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn rejects_non_gif() {
        assert!(decode(b"not a gif at all").is_err());
    }

    #[test]
    fn decodes_minimal_gif() {
        // 2x2 全红 GIF（调色板里 0=红），用最小块结构手工拼出
        let mut d: Vec<u8> = Vec::new();
        d.extend_from_slice(b"GIF89a");
        d.extend_from_slice(&[2, 0, 2, 0]);
        d.push(0x80); // 全局调色板，2 色（2^(0+1)）
        d.push(0);
        d.push(0);
        d.extend_from_slice(&[255, 0, 0, 0, 0, 0]);
        // 图像描述符
        d.push(0x2C);
        d.extend_from_slice(&[0, 0, 0, 0, 2, 0, 2, 0]);
        d.push(0);
        d.push(2); // min code size
        // LZW: clear=4, 两个像素 0,0 → 简单起见用码 4(clear),0,0,5(EOI)
        // 码长 3 bit；字节序低位在前：000 100 000 000 101 → 拼装
        // 100000 000000 101 -> 直接构造位流
        let mut bits: Vec<u8> = Vec::new();
        for code in [4u32, 0, 0, 5] {
            for b in 0..3 {
                bits.push(((code >> b) & 1) as u8);
            }
        }
        let mut byte: u8 = 0;
        let mut acc: Vec<u8> = Vec::new();
        for (i, b) in bits.iter().enumerate() {
            byte |= b << (i % 8);
            if i % 8 == 7 {
                acc.push(byte);
                byte = 0;
            }
        }
        if bits.len() % 8 != 0 {
            acc.push(byte);
        }
        d.push(acc.len() as u8);
        d.extend_from_slice(&acc);
        d.push(0);
        d.push(0x3B);
        let b = decode(&d).expect("应该能解码");
        assert_eq!((b.w, b.h), (2, 2));
        assert_eq!(&b.data[0..4], &[255, 0, 0, 255]);
    }
}
