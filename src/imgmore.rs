//! Additional image decoders written from scratch: BMP, ICO/CUR, baseline TIFF.
//! Only 8-bit-per-channel RGB/RGBA/gray data is produced, matching `png::Bitmap`.

use crate::png::Bitmap;

fn rd16le(d: &[u8], i: usize) -> u16 { (d.get(i).copied().unwrap_or(0) as u16) | ((d.get(i + 1).copied().unwrap_or(0) as u16) << 8) }
fn rd32le(d: &[u8], i: usize) -> u32 {
    (d.get(i).copied().unwrap_or(0) as u32)
        | ((d.get(i + 1).copied().unwrap_or(0) as u32) << 8)
        | ((d.get(i + 2).copied().unwrap_or(0) as u32) << 16)
        | ((d.get(i + 3).copied().unwrap_or(0) as u32) << 24)
}
fn rd16be(d: &[u8], i: usize) -> u16 { ((d.get(i).copied().unwrap_or(0) as u16) << 8) | d.get(i + 1).copied().unwrap_or(0) as u16 }
fn rd32be(d: &[u8], i: usize) -> u32 {
    ((d.get(i).copied().unwrap_or(0) as u32) << 24)
        | ((d.get(i + 1).copied().unwrap_or(0) as u32) << 16)
        | ((d.get(i + 2).copied().unwrap_or(0) as u32) << 8)
        | d.get(i + 3).copied().unwrap_or(0) as u32
}

// ------------------------------------------------------------------ BMP

/// Decode a BMP DIB starting at `dib_off` (BITMAPINFOHEADER and later variants).
/// `ico_mode`: ICO stores doubled height and an AND mask after the XOR bitmap.
fn decode_dib(data: &[u8], dib_off: usize, ico_mode: bool) -> Result<Bitmap, String> {
    if dib_off + 40 > data.len() { return Err("BMP header truncated".into()); }
    let hdr_size = rd32le(data, dib_off) as usize;
    if hdr_size < 12 || dib_off + hdr_size > data.len() { return Err("BMP DIB header invalid".into()); }
    let (w, mut h, bpp, compression, colors_used) = if hdr_size == 12 {
        let w = rd16le(data, dib_off + 4) as i32;
        let h = rd16le(data, dib_off + 6) as i32;
        let planes = rd16le(data, dib_off + 8);
        let bpp = rd16le(data, dib_off + 10) as u16;
        if planes != 1 { return Err("BMP planes != 1".into()); }
        (w, h, bpp, 0u32, 0u32)
    } else {
        let w = rd32le(data, dib_off + 4) as i32;
        let h = rd32le(data, dib_off + 8) as i32;
        let planes = rd16le(data, dib_off + 12);
        let bpp = rd16le(data, dib_off + 14);
        let comp = rd32le(data, dib_off + 16);
        let used = rd32le(data, dib_off + 32);
        if planes != 1 { return Err("BMP planes != 1".into()); }
        (w, h, bpp, comp, used)
    };
    if w <= 0 || h == 0 || w > 20000 || h.abs() > 40000 { return Err("BMP dimensions invalid".into()); }
    let top_down = h < 0 && !ico_mode;
    if h < 0 { h = -h; }
    if ico_mode { h = h / 2; }
    if h <= 0 || h > 20000 { return Err("BMP height invalid".into()); }
    let width = w as usize;
    let height = h as usize;
    if !matches!(bpp, 1 | 4 | 8 | 16 | 24 | 32) { return Err(format!("BMP bpp {bpp} unsupported")); }
    if !matches!(compression, 0 | 3 | 6) { return Err(format!("BMP compression {compression} unsupported")); }

    // Palette for indexed formats.
    let mut palette: Vec<[u8; 3]> = Vec::new();
    let mut pal_start = dib_off + hdr_size;
    let mut masks: [u32; 4] = [0; 4];
    if hdr_size == 40 && compression == 3 {
        // BI_BITFIELDS masks follow the 40-byte header (3 dwords)
        if dib_off + 40 + 12 <= data.len() {
            masks[0] = rd32le(data, dib_off + 40);
            masks[1] = rd32le(data, dib_off + 44);
            masks[2] = rd32le(data, dib_off + 48);
            pal_start += 12;
        }
    } else if hdr_size >= 56 {
        masks[0] = rd32le(data, dib_off + 40);
        masks[1] = rd32le(data, dib_off + 44);
        masks[2] = rd32le(data, dib_off + 48);
        masks[3] = rd32le(data, dib_off + 52);
    }
    if bpp <= 8 {
        let n = if colors_used != 0 { colors_used as usize } else { 1usize << bpp };
        for i in 0..n {
            let o = pal_start + i * 4;
            if o + 3 > data.len() { break; }
            palette.push([data[o + 2], data[o + 1], data[o]]);
        }
    }
    let pixels_off = if ico_mode { pal_start + palette.len() * 4 } else { pal_start + if hdr_size >= 56 { 0 } else if compression == 3 && hdr_size == 40 { 0 } else { 0 } };
    // For ICO palette lives directly after header (and masks); pixels follow.
    let pixels_off = if ico_mode {
        let mut o = dib_off + hdr_size;
        if hdr_size == 40 && compression == 3 { o += 12; }
        o + palette.len() * 4
    } else {
        pixels_off
    };
    let _ = pixels_off;
    let pixel_off = if ico_mode {
        let mut o = dib_off + hdr_size;
        if hdr_size == 40 && compression == 3 { o += 12; }
        o + palette.len() * 4
    } else {
        // For file BMP caller passes data starting at DIB; pixel start passed by wrapping header offset.
        let mut o = pal_start;
        if compression == 3 && hdr_size == 40 { o += 0; } // pal_start already skipped masks
        o + palette.len() * 4
    };
    let row_size = ((width * bpp as usize + 31) / 32) * 4;
    let pixel_bytes = row_size.saturating_mul(height);
    if pixel_off + pixel_bytes > data.len() { return Err("BMP pixel data truncated".into()); }
    let mut bmp = Bitmap::new(width, height, [0, 0, 0, 255]);

    let mask_shift = |m: u32| -> u32 { if m == 0 { 0 } else { m.trailing_zeros() } };
    let mask_bits = |m: u32| -> u32 { if m == 0 { 0 } else { 32 - m.leading_zeros() - m.trailing_zeros() } };
    let scale = |v: u32, bits: u32| -> u8 { if bits == 0 { 0 } else { ((v as u64 * 255) / ((1u64 << bits) - 1)) as u8 } };

    for row in 0..height {
        let sy = if top_down || ico_mode { row } else { height - 1 - row };
        let src_row = pixel_off + row * row_size;
        let dst_row = sy * width;
        if bpp <= 8 {
            let per_byte = 8 / bpp as usize;
            let mask = (1u32 << bpp) - 1;
            for byte_i in 0..row_size {
                let byte = data[src_row + byte_i];
                for k in 0..per_byte {
                    let px = byte_i * per_byte + k;
                    if px >= width { break; }
                    let shift = 8 - bpp as usize * (k + 1);
                    let idx = ((byte as usize >> shift) & mask as usize) as usize;
                    let c = palette.get(idx).copied().unwrap_or([0, 0, 0]);
                    let di = dst_row + px;
                    bmp.data[di * 4] = c[0]; bmp.data[di * 4 + 1] = c[1]; bmp.data[di * 4 + 2] = c[2]; bmp.data[di * 4 + 3] = 255;
                }
            }
            continue;
        }
        for px in 0..width {
            let (mut r, mut g, mut b, mut a): (u8, u8, u8, u8);
            match bpp {
                16 => {
                    let v = rd16le(data, src_row + px * 2) as u32;
                    if compression == 0 {
                        let r5 = (v >> 10) & 31; let g5 = (v >> 5) & 31; let b5 = v & 31;
                        r = (r5 * 255 / 31) as u8; g = (g5 * 255 / 31) as u8; b = (b5 * 255 / 31) as u8; a = 255;
                    } else {
                        let m = if masks[0] == 0 { [0x7c00, 0x03e0, 0x001f, 0] } else { masks };
                        let rv = (v & m[0]) >> mask_shift(m[0]);
                        let gv = (v & m[1]) >> mask_shift(m[1]);
                        let bv = (v & m[2]) >> mask_shift(m[2]);
                        r = scale(rv, mask_bits(m[0])); g = scale(gv, mask_bits(m[1])); b = scale(bv, mask_bits(m[2])); a = 255;
                    }
                }
                24 => {
                    let o = src_row + px * 3;
                    b = data[o]; g = data[o + 1]; r = data[o + 2]; a = 255;
                }
                32 => {
                    let o = src_row + px * 4;
                    b = data[o]; g = data[o + 1]; r = data[o + 2]; a = data[o + 3];
                    if compression == 3 || compression == 6 {
                        let v = rd32le(data, o);
                        let m = if masks[0] == 0 { [0x00ff0000, 0x0000ff00, 0x000000ff, 0xff000000] } else { masks };
                        r = scale((v & m[0]) >> mask_shift(m[0]), mask_bits(m[0]));
                        g = scale((v & m[1]) >> mask_shift(m[1]), mask_bits(m[1]));
                        b = scale((v & m[2]) >> mask_shift(m[2]), mask_bits(m[2]));
                        if m[3] != 0 { a = scale((v & m[3]) >> mask_shift(m[3]), mask_bits(m[3])); } else { a = 255; }
                    } else if hdr_size == 40 && compression == 0 && a == 0 {
                        a = 255;
                    }
                }
                _ => unreachable!(),
            }
            let di = dst_row + px;
            bmp.data[di * 4] = r; bmp.data[di * 4 + 1] = g; bmp.data[di * 4 + 2] = b; bmp.data[di * 4 + 3] = a;
        }
    }
    Ok(bmp)
}

pub fn decode_bmp(data: &[u8]) -> Result<Bitmap, String> {
    if data.len() < 26 || &data[0..2] != b"BM" { return Err("not a BMP".into()); }
    let off = rd32le(data, 10) as usize;
    if off < 14 || off > data.len() { return Err("BMP pixel offset invalid".into()); }
    let dib_off = 14usize;
    // Pixel offset from the file header pins where the pixel array starts; pass a slice
    // where DIB starts at 14 and pixel data is at `off` by padding the header with the gap.
    // Our decoder derives pixel start from header+palette, so compute the extra gap.
    let hdr_size = rd32le(data, dib_off) as usize;
    let bpp = rd16le(data, dib_off + 14) as u32;
    let comp = rd32le(data, dib_off + 16);
    let used = rd32le(data, dib_off + 32);
    let mut pal_n = if bpp <= 8 { if used != 0 { used as usize } else { 1usize << bpp } } else { 0 };
    let mut hdr_extra = 0usize;
    if hdr_size == 40 && comp == 3 { hdr_extra = 12; }
    let derived = dib_off + hdr_size + hdr_extra + pal_n * 4;
    // If actual pixel array is later, rebuild a synthetic buffer with padding.
    if off > derived {
        let mut buf = Vec::with_capacity(14 + data.len() - off + (off - 14));
        buf.extend_from_slice(&data[..off]);
        // Insert padding right before pixel data: decoder expects pixels at derived.
        let pad = off.saturating_sub(derived);
        // Actually decoder computes pixel_off from DIB header; easiest: move pixel bytes
        // to the derived offset (which is <= off) and truncate the gap.
        let mut out = Vec::with_capacity(data.len() - pad);
        out.extend_from_slice(&data[..derived]);
        out.extend_from_slice(&data[off..]);
        let _ = (buf, &mut pal_n);
        return decode_dib(&out, 14, false);
    }
    decode_dib(data, 14, false)
}

// ------------------------------------------------------------------ ICO

pub fn decode_ico(data: &[u8]) -> Result<Bitmap, String> {
    if data.len() < 6 { return Err("ICO truncated".into()); }
    let count = rd16le(data, 4) as usize;
    if count == 0 { return Err("ICO has no images".into()); }
    let mut best: Option<(u32, usize, usize)> = None;
    for i in 0..count {
        let e = 6 + i * 16;
        if e + 16 > data.len() { break; }
        let w = if data[e] == 0 { 256u32 } else { data[e] as u32 };
        let h = if data[e + 1] == 0 { 256u32 } else { data[e + 1] as u32 };
        let size = rd32le(data, e + 8) as usize;
        let off = rd32le(data, e + 12) as usize;
        if off + size > data.len() { continue; }
        let score = w * h * 100 + (data[e + 6] as u32);
        if best.map_or(true, |(s, _, _)| score > s) {
            best = Some((score, off, size));
        }
    }
    let Some((_, off, size)) = best else { return Err("ICO entries invalid".into()); };
    let blob = &data[off..off + size];
    if blob.len() >= 8 && &blob[0..8] == b"\x89PNG\r\n\x1a\n" {
        return crate::png::decode(blob);
    }
    decode_dib(blob, 0, true)
}

// ------------------------------------------------------------------ TIFF

fn packbits_decode(src: &[u8], out: &mut Vec<u8>, expected: usize) {
    let mut i = 0usize;
    while i < src.len() && out.len() < expected {
        let n = src[i] as i8;
        i += 1;
        if n >= 0 {
            let cnt = n as usize + 1;
            let end = (i + cnt).min(src.len());
            out.extend_from_slice(&src[i..end]);
            i = end;
        } else if n != -128 {
            let cnt = (1 - n as isize) as usize;
            if i < src.len() {
                let b = src[i];
                i += 1;
                out.extend(std::iter::repeat(b).take(cnt));
            }
        }
    }
}

fn lzw_decode_tiff(src: &[u8], expected: usize) -> Vec<u8> {
    // TIFF LZW: MSB-first codes starting at 9 bits, Clear=256, EOI=257, early change.
    let mut out = Vec::with_capacity(expected);
    let mut table: Vec<Vec<u8>> = Vec::with_capacity(4096);
    let reset = |t: &mut Vec<Vec<u8>>| {
        t.clear();
        for i in 0..256 { t.push(vec![i as u8]); }
        t.push(Vec::new()); // 256 clear
        t.push(Vec::new()); // 257 EOI
    };
    reset(&mut table);
    let mut code_size = 9usize;
    let mut bit_pos = 0usize;
    let mut prev: Option<Vec<u8>> = None;
    let total_bits = src.len() * 8;
    while bit_pos + code_size <= total_bits {
        let mut code = 0usize;
        for k in 0..code_size {
            let bp = bit_pos + k;
            let bit = (src[bp / 8] >> (7 - (bp % 8))) & 1;
            code = (code << 1) | bit as usize;
        }
        bit_pos += code_size;
        if code == 256 {
            reset(&mut table);
            code_size = 9;
            prev = None;
            continue;
        }
        if code == 257 { break; }
        let entry: Vec<u8> = if code < table.len() {
            table[code].clone()
        } else if let Some(p) = &prev {
            let mut e = p.clone();
            e.push(p[0]);
            e
        } else {
            break;
        };
        out.extend_from_slice(&entry);
        if let Some(p) = &prev {
            let mut ne = p.clone();
            ne.push(entry[0]);
            if table.len() < 4096 { table.push(ne); }
        }
        prev = Some(entry);
        let n = table.len();
        code_size = if n + 1 >= 4096 { 12 } else if n + 1 >= 2048 { 12 } else if n + 1 >= 1024 { 11 } else if n + 1 >= 512 { 10 } else { 9 };
        if out.len() >= expected { break; }
    }
    out
}

pub fn decode_tiff(data: &[u8]) -> Result<Bitmap, String> {
    if data.len() < 8 { return Err("TIFF truncated".into()); }
    let le = &data[0..2] == b"II";
    let r16 = |i: usize| if le { rd16le(data, i) } else { rd16be(data, i) };
    let r32 = |i: usize| if le { rd32le(data, i) } else { rd32be(data, i) };
    if r16(2) != 42 { return Err("unsupported TIFF variant".into()); }
    let ifd = r32(4) as usize;
    if ifd + 2 > data.len() { return Err("TIFF IFD truncated".into()); }
    let n = r16(ifd) as usize;
    let mut width = 0usize;
    let mut height = 0usize;
    let mut bits: Vec<usize> = Vec::new();
    let mut compression = 1usize;
    let mut photometric = 1usize;
    let mut strips: Vec<usize> = Vec::new();
    let mut counts: Vec<usize> = Vec::new();
    let mut spp = 1usize;
    let mut planar = 1usize;
    let mut extra = 0usize;
    let read_vals = |typ: u16, cnt: usize, val_off: usize| -> Vec<usize> {
        let mut out = Vec::new();
        let size = match typ { 1 | 2 | 6 | 7 => 1, 3 | 8 => 2, 4 | 9 => 4, _ => 4 };
        let total = size * cnt;
        let base = if total <= 4 { val_off } else { r32(val_off) as usize };
        for k in 0..cnt {
            let o = base + k * size;
            let v = match size {
                1 => data.get(o).copied().unwrap_or(0) as usize,
                2 => if o + 2 <= data.len() { r16(o) as usize } else { 0 },
                _ => if o + 4 <= data.len() { r32(o) as usize } else { 0 },
            };
            out.push(v);
        }
        out
    };
    for i in 0..n {
        let e = ifd + 2 + i * 12;
        if e + 12 > data.len() { break; }
        let tag = r16(e);
        let typ = r16(e + 2);
        let cnt = r32(e + 4) as usize;
        let val_off = e + 8;
        let vals = read_vals(typ, cnt.min(4096), val_off);
        match tag {
            256 => width = vals.first().copied().unwrap_or(0),
            257 => height = vals.first().copied().unwrap_or(0),
            258 => bits = vals,
            259 => compression = vals.first().copied().unwrap_or(1),
            262 => photometric = vals.first().copied().unwrap_or(1),
            273 => strips = vals,
            277 => spp = vals.first().copied().unwrap_or(1),
            278 => {}
            279 => counts = vals,
            284 => planar = vals.first().copied().unwrap_or(1),
            338 => extra = vals.first().copied().unwrap_or(0),
            _ => {}
        }
    }
    if width == 0 || height == 0 || width > 20000 || height > 20000 { return Err("TIFF dimensions invalid".into()); }
    if planar != 1 { return Err("TIFF planar config unsupported".into()); }
    if bits.is_empty() { bits = vec![8; spp]; }
    if bits.iter().any(|&b| b != 8) { return Err("TIFF bits per sample must be 8".into()); }
    if !matches!(compression, 1 | 5 | 32773) { return Err(format!("TIFF compression {compression} unsupported")); }
    if strips.is_empty() { return Err("TIFF no strips".into()); }
    let row_bytes = width * spp;
    let expected = row_bytes * height;
    let mut raw = Vec::with_capacity(expected);
    for (i, &off) in strips.iter().enumerate() {
        let cnt = counts.get(i).copied().unwrap_or(0);
        if off >= data.len() { break; }
        let end = (off + cnt).min(data.len());
        let chunk = &data[off..end];
        match compression {
            1 => raw.extend_from_slice(chunk),
            32773 => packbits_decode(chunk, &mut raw, expected),
            5 => { let d = lzw_decode_tiff(chunk, expected); raw.extend_from_slice(&d); }
            _ => {}
        }
        if raw.len() >= expected { break; }
    }
    if raw.len() < expected { return Err("TIFF strip data truncated".into()); }
    let mut bmp = Bitmap::new(width, height, [0, 0, 0, 255]);
    let has_alpha = spp >= 4 && (extra == 1 || extra == 2);
    for y in 0..height {
        for x in 0..width {
            let o = y * row_bytes + x * spp;
            let di = (y * width + x) * 4;
            let px = &raw[o..o + spp];
            let (r, g, b, a) = match spp {
                1 => {
                    let v = match photometric { 0 => 255 - px[0], _ => px[0] };
                    (v, v, v, 255)
                }
                2 => { let (v, a) = (px[0], px[1]); (v, v, v, a) }
                3 => (px[0], px[1], px[2], 255),
                _ => {
                    let a = if has_alpha { px[3] } else { 255 };
                    (px[0], px[1], px[2], a)
                }
            };
            bmp.data[di] = r; bmp.data[di + 1] = g; bmp.data[di + 2] = b; bmp.data[di + 3] = a;
        }
    }
    Ok(bmp)
}



/// P4：检测 PATH 中是否有可用的 ffmpeg（用于 AVIF/HEIF/JPEG XL 等系统解码兜底）。
pub fn ffmpeg_available() -> bool {
    let Some(path) = std::env::var_os("PATH") else { return false };
    for dir in std::env::split_paths(&path) {
        if dir.join("ffmpeg").is_file() || dir.join("ffmpeg.exe").is_file() {
            return true;
        }
    }
    false
}

fn find_ffmpeg_tool(name: &str) -> Option<String> {
    let path = std::env::var_os("PATH")?;
    for dir in std::env::split_paths(&path) {
        let p = dir.join(name);
        if p.is_file() { return Some(p.to_string_lossy().to_string()); }
        let pe = dir.join(format!("{name}.exe"));
        if pe.is_file() { return Some(pe.to_string_lossy().to_string()); }
    }
    None
}

/// P4：用外部 ffmpeg/ffprobe 解码内置解码器不支持的图片格式（AVIF/HEIF/JXL 等）。
pub fn ffmpeg_decode_image(bytes: &[u8]) -> Option<Bitmap> {
    use std::process::{Command, Stdio};
    if bytes.is_empty() { return None; }
    let ffmpeg = find_ffmpeg_tool("ffmpeg")?;
    let ffprobe = find_ffmpeg_tool("ffprobe")?;
    static SEQ: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(1);
    let tmp = std::env::temp_dir().join(format!(
        "prism_img_{}_{}.img", std::process::id(),
        SEQ.fetch_add(1, std::sync::atomic::Ordering::Relaxed)
    ));
    if std::fs::write(&tmp, bytes).is_err() { return None; }
    let result = (|| -> Option<Bitmap> {
        let probe = Command::new(&ffprobe)
            .args(["-v", "error", "-select_streams", "v:0", "-show_entries", "stream=width,height", "-of", "csv=p=0"])
            .arg(&tmp)
            .stdin(Stdio::null())
            .stderr(Stdio::null())
            .output().ok()?;
        if !probe.status.success() { return None; }
        let txt = String::from_utf8_lossy(&probe.stdout);
        let line = txt.lines().next()?.trim();
        let mut it = line.split(',');
        let w: usize = it.next()?.trim().parse().ok()?;
        let h: usize = it.next()?.trim().parse().ok()?;
        if w == 0 || h == 0 || w > 16384 || h > 16384 || w.saturating_mul(h) > 64_000_000 {
            return None;
        }
        let out = Command::new(&ffmpeg)
            .args(["-v", "error", "-i"])
            .arg(&tmp)
            .args(["-frames:v", "1", "-f", "rawvideo", "-pix_fmt", "rgba", "-"])
            .stdin(Stdio::null())
            .stderr(Stdio::null())
            .output().ok()?;
        let need = w * h * 4;
        if !out.status.success() || out.stdout.len() < need { return None; }
        Some(Bitmap { w, h, data: out.stdout[..need].to_vec() })
    })();
    let _ = std::fs::remove_file(&tmp);
    result
}

#[cfg(test)]
mod tests {
    use super::*;

    fn bmp24(width: i32, height: i32, top_down: bool, pixels_bgr: &[[u8; 3]]) -> Vec<u8> {
        let h = height.abs() as usize;
        let row_pad = (4 - (width as usize * 3) % 4) % 4;
        let pixel_bytes = h * (width as usize * 3 + row_pad);
        let off = 14 + 40;
        let mut out = Vec::new();
        out.extend_from_slice(b"BM");
        out.extend_from_slice(&((off + pixel_bytes) as u32).to_le_bytes());
        out.extend_from_slice(&0u32.to_le_bytes());
        out.extend_from_slice(&(off as u32).to_le_bytes());
        out.extend_from_slice(&40u32.to_le_bytes());
        out.extend_from_slice(&width.to_le_bytes());
        out.extend_from_slice(&(if top_down { -height } else { height }).to_le_bytes());
        out.extend_from_slice(&1u16.to_le_bytes());
        out.extend_from_slice(&24u16.to_le_bytes());
        out.extend_from_slice(&0u32.to_le_bytes());
        out.extend_from_slice(&(pixel_bytes as u32).to_le_bytes());
        out.extend_from_slice(&2835i32.to_le_bytes());
        out.extend_from_slice(&2835i32.to_le_bytes());
        out.extend_from_slice(&0u32.to_le_bytes());
        out.extend_from_slice(&0u32.to_le_bytes());
        let rows = if top_down { h } else { h };
        for row in 0..rows {
            let src_row = if top_down { row } else { h - 1 - row };
            for x in 0..width as usize {
                let p = pixels_bgr[src_row * width as usize + x];
                out.extend_from_slice(&p);
            }
            out.extend(std::iter::repeat(0u8).take(row_pad));
        }
        out
    }

    #[test]
    fn bmp_24bit_bottom_up_and_top_down() {
        // 2x2: 顶行红、绿；底行蓝、白（BGR 存盘）
        let px = [[0u8, 0, 255], [0, 255, 0], [255, 0, 0], [255, 255, 255]];
        for top_down in [false, true] {
            let data = bmp24(2, 2, top_down, &px);
            let b = decode_bmp(&data).unwrap();
            assert_eq!((b.w, b.h), (2, 2));
            assert_eq!(&b.data[0..4], &[255, 0, 0, 255]);
            assert_eq!(&b.data[4..8], &[0, 255, 0, 255]);
            assert_eq!(&b.data[8..12], &[0, 0, 255, 255]);
            assert_eq!(&b.data[12..16], &[255, 255, 255, 255]);
        }
    }

    #[test]
    fn bmp_rejects_truncated_and_bad_magic() {
        let px = [[1u8, 2, 3], [4, 5, 6], [7, 8, 9], [10, 11, 12]];
        let mut data = bmp24(2, 2, false, &px);
        let full = decode_bmp(&data).unwrap();
        assert_eq!((full.w, full.h), (2, 2));
        data.truncate(data.len() - 3);
        assert!(decode_bmp(&data).is_err());
        assert!(decode_bmp(b"not bmp data").is_err());
    }

    #[test]
    fn ico_with_dib_payload() {
        // 1x1 24bpp DIB，ICO 高度是实际的两倍（XOR + AND）
        let mut dib = Vec::new();
        dib.extend_from_slice(&40u32.to_le_bytes());
        dib.extend_from_slice(&1i32.to_le_bytes());
        dib.extend_from_slice(&2i32.to_le_bytes());
        dib.extend_from_slice(&1u16.to_le_bytes());
        dib.extend_from_slice(&24u16.to_le_bytes());
        dib.extend_from_slice(&0u32.to_le_bytes());
        dib.extend_from_slice(&8u32.to_le_bytes());
        dib.extend_from_slice(&[0u8; 16]);
        dib.extend_from_slice(&[10, 20, 30, 0]); // BGR + pad
        dib.extend_from_slice(&[0, 0, 0, 0]); // AND mask
        let mut ico = Vec::new();
        ico.extend_from_slice(&0u16.to_le_bytes());
        ico.extend_from_slice(&1u16.to_le_bytes());
        ico.extend_from_slice(&1u16.to_le_bytes());
        ico.push(1);
        ico.push(1);
        ico.push(0);
        ico.push(0);
        ico.extend_from_slice(&1u16.to_le_bytes());
        ico.extend_from_slice(&24u16.to_le_bytes());
        ico.extend_from_slice(&(dib.len() as u32).to_le_bytes());
        ico.extend_from_slice(&22u32.to_le_bytes());
        ico.extend_from_slice(&dib);
        let b = decode_ico(&ico).unwrap();
        assert_eq!((b.w, b.h), (1, 1));
        assert_eq!(&b.data[0..4], &[30, 20, 10, 255]);
    }

    fn tiff_uncompressed(le: bool, w: u32, h: u32, rgb: &[u8]) -> Vec<u8> {
        let e16 = |v: u16| if le { v.to_le_bytes() } else { v.to_be_bytes() };
        let e32 = |v: u32| if le { v.to_le_bytes() } else { v.to_be_bytes() };
        let entries: Vec<(u16, u16, u32, u32)> = vec![
            (256, 4, 1, w), // ImageWidth
            (257, 4, 1, h), // ImageLength
            (258, 3, 3, 0), // BitsPerSample -> 后面补数据
            (259, 3, 1, 1), // Compression none
            (262, 3, 1, 2), // RGB
            (273, 4, 1, 0), // StripOffsets -> 稍后补
            (277, 3, 1, 3), // SamplesPerPixel
            (278, 4, 1, h), // RowsPerStrip
            (279, 4, 1, rgb.len() as u32), // StripByteCounts
        ];
        let ifd_off = 8u32;
        let entries_size = 2 + entries.len() as u32 * 12 + 4;
        let bps_off = ifd_off + entries_size;
        let strip_off = bps_off + 6;
        let mut out = Vec::new();
        if le { out.extend_from_slice(b"II"); } else { out.extend_from_slice(b"MM"); }
        out.extend_from_slice(&e16(42));
        out.extend_from_slice(&e32(ifd_off));
        out.extend_from_slice(&e16(entries.len() as u16));
        for (tag, typ, cnt, val) in entries {
            out.extend_from_slice(&e16(tag));
            out.extend_from_slice(&e16(typ));
            out.extend_from_slice(&e32(cnt));
            if tag == 258 {
                out.extend_from_slice(&e32(bps_off));
            } else if tag == 273 {
                out.extend_from_slice(&e32(strip_off));
            } else if typ == 3 && cnt == 1 {
                out.extend_from_slice(&e16(val as u16));
                out.extend_from_slice(&e16(0));
            } else {
                out.extend_from_slice(&e32(val));
            }
        }
        out.extend_from_slice(&e32(0));
        for _ in 0..3 { out.extend_from_slice(&e16(8)); }
        out.extend_from_slice(rgb);
        out
    }

    #[test]
    fn tiff_rgb_little_and_big_endian() {
        let rgb: Vec<u8> = vec![255, 0, 0, 0, 255, 0, 0, 0, 255, 9, 8, 7];
        for le in [true, false] {
            let data = tiff_uncompressed(le, 2, 2, &rgb);
            let b = decode_tiff(&data).unwrap();
            assert_eq!((b.w, b.h), (2, 2));
            assert_eq!(&b.data[0..4], &[255, 0, 0, 255]);
            assert_eq!(&b.data[4..8], &[0, 255, 0, 255]);
            assert_eq!(&b.data[8..12], &[0, 0, 255, 255]);
            assert_eq!(&b.data[12..16], &[9, 8, 7, 255]);
        }
        assert!(decode_tiff(b"II*\x00").is_err());
    }

    #[test]
    fn p4_ffmpeg_image_fallback_decodes_ppm() {
        if find_ffmpeg_tool("ffprobe").is_none() { return; }
        let ppm: &[u8] = b"P6\n2 2\n255\n\xff\x00\x00\x00\xff\x00\x00\x00\xff\xff\xff\x00";
        let Some(bmp) = ffmpeg_decode_image(ppm) else { return; };
        assert_eq!((bmp.w, bmp.h), (2, 2));
        assert_eq!(&bmp.data[0..3], &[255, 0, 0]);
        assert_eq!(&bmp.data[12..15], &[255, 255, 0]);
    }
}
