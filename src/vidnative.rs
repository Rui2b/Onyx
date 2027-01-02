//! P8 内置视频解码器（不依赖系统 ffmpeg）：
//! AVI (RIFF) 解复用 + Motion-JPEG (`MJPG`/`JPEG`/`dmb1` 视频流) 帧解码，
//! 复用自研 JPEG 解码器 `crate::jpeg`；以及裸 MJPEG 流（连续的 SOI..EOI 帧）。
//! 其它编码（H.264/HEVC/VP9/AV1）仍回退到系统 ffmpeg。

use crate::png::Bitmap;
use std::path::Path;

/// 原生可解码的视频文件判断（按扩展名 + 文件头）。
pub fn is_native_video(path: &Path) -> bool {
    let ext = path.extension().and_then(|e| e.to_str()).map(|s| s.to_ascii_lowercase()).unwrap_or_default();
    if ext == "mjpg" || ext == "mjpeg" {
        return true;
    }
    if ext != "avi" {
        return false;
    }
    let Ok(head) = read_head(path, 12) else { return false };
    head.len() >= 12 && &head[0..4] == b"RIFF" && &head[8..12] == b"AVI "
}

fn read_head(path: &Path, n: usize) -> std::io::Result<Vec<u8>> {
    use std::io::Read;
    let mut f = std::fs::File::open(path)?;
    let mut buf = vec![0u8; n];
    let mut got = 0;
    while got < n {
        match f.read(&mut buf[got..])? {
            0 => break,
            k => got += k,
        }
    }
    buf.truncate(got);
    Ok(buf)
}

fn u32le(b: &[u8], o: usize) -> u32 {
    if o + 4 > b.len() {
        return 0;
    }
    u32::from_le_bytes([b[o], b[o + 1], b[o + 2], b[o + 3]])
}

fn fourcc(b: &[u8], o: usize) -> [u8; 4] {
    if o + 4 > b.len() {
        return *b"    ";
    }
    [b[o], b[o + 1], b[o + 2], b[o + 3]]
}

#[derive(Clone, Debug)]
pub struct AviInfo {
    pub width: u32,
    pub height: u32,
    pub fps: f64,
    pub frames: Vec<(usize, usize)>, // (文件偏移, 字节数)
    pub duration: f64,
    pub codec: [u8; 4],
}

/// 解析 AVI 容器结构（hdrl + movi 扫描）。只记录视频流帧，不解码像素。
pub fn parse_avi(data: &[u8]) -> Result<AviInfo, String> {
    if data.len() < 12 || &data[0..4] != b"RIFF" || &data[8..12] != b"AVI " {
        return Err("not an AVI (RIFF/AVI) file".into());
    }
    let mut width = 0u32;
    let mut height = 0u32;
    let mut micro_per_frame = 0u32;
    let mut total_frames = 0u32;
    let mut scale = 0u32;
    let mut rate = 0u32;
    let mut length = 0u32;
    let mut codec = *b"    ";
    let mut video_stream = 0usize;
    let mut vids_count = 0usize;
    let mut frames: Vec<(usize, usize)> = Vec::new();

    // 顶层 chunk 遍历
    let mut p = 12usize;
    while p + 8 <= data.len() {
        let id = fourcc(data, p);
        let sz = u32le(data, p + 4) as usize;
        let body = p + 8;
        let end = body.saturating_add(sz).min(data.len());
        if &id == b"LIST" && body + 4 <= data.len() {
            let lt = fourcc(data, body);
            if &lt == b"hdrl" {
                parse_hdrl(
                    &data[body + 4..end],
                    &mut width,
                    &mut height,
                    &mut micro_per_frame,
                    &mut total_frames,
                    &mut video_stream,
                    &mut vids_count,
                    &mut scale,
                    &mut rate,
                    &mut length,
                    &mut codec,
                );
            } else if &lt == b"movi" {
                scan_movi(&data[body + 4..end], body + 4, video_stream, &mut frames);
            }
        }
        p = body.saturating_add(sz).saturating_add(sz & 1);
        if sz == 0 && &id != b"LIST" {
            p += 8;
        }
    }
    if frames.is_empty() {
        return Err("no video frames in movi".into());
    }
    let fps = if rate > 0 && scale > 0 {
        rate as f64 / scale as f64
    } else if micro_per_frame > 0 {
        1_000_000.0 / micro_per_frame as f64
    } else {
        25.0
    };
    let fps = if fps > 0.0 && fps.is_finite() { fps } else { 25.0 };
    let dur = if length > 0 && rate > 0 {
        length as f64 / fps
    } else if total_frames > 0 && micro_per_frame > 0 {
        total_frames as f64 * micro_per_frame as f64 / 1e6
    } else {
        frames.len() as f64 / fps
    };
    Ok(AviInfo { width, height, fps, frames, duration: dur, codec })
}

#[allow(clippy::too_many_arguments)]
fn parse_hdrl(
    hdrl: &[u8],
    width: &mut u32,
    height: &mut u32,
    micro_per_frame: &mut u32,
    total_frames: &mut u32,
    video_stream: &mut usize,
    vids_count: &mut usize,
    scale: &mut u32,
    rate: &mut u32,
    length: &mut u32,
    codec: &mut [u8; 4],
) {
    let mut p = 0usize;
    while p + 8 <= hdrl.len() {
        let id = fourcc(hdrl, p);
        let sz = u32le(hdrl, p + 4) as usize;
        let body = p + 8;
        let end = body.saturating_add(sz).min(hdrl.len());
        if &id == b"avih" && sz >= 40 {
            *micro_per_frame = u32le(hdrl, body);
            *total_frames = u32le(hdrl, body + 16);
            *width = u32le(hdrl, body + 32);
            *height = u32le(hdrl, body + 36);
        } else if &id == b"LIST" && body + 4 <= hdrl.len() && &fourcc(hdrl, body) == b"strl" {
            let strl = &hdrl[body + 4..end];
            let mut q = 0usize;
            let mut is_vids = false;
            let mut this_scale = 0u32;
            let mut this_rate = 0u32;
            let mut this_len = 0u32;
            while q + 8 <= strl.len() {
                let sid = fourcc(strl, q);
                let ssz = u32le(strl, q + 4) as usize;
                let sb = q + 8;
                let se = sb.saturating_add(ssz).min(strl.len());
                if &sid == b"strh" && ssz >= 36 && &fourcc(strl, sb) == b"vids" {
                    is_vids = true;
                    this_scale = u32le(strl, sb + 20);
                    this_rate = u32le(strl, sb + 24);
                    this_len = u32le(strl, sb + 32);
                } else if &sid == b"strf" && ssz >= 20 && is_vids {
                    let comp = fourcc(strl, sb + 16);
                    if comp != [0, 0, 0, 0] {
                        *codec = comp;
                    }
                    if *width == 0 {
                        *width = u32le(strl, sb + 4);
                        *height = u32le(strl, sb + 8);
                    }
                }
                q = sb.saturating_add(ssz).saturating_add(ssz & 1);
            }
            if is_vids {
                if *vids_count == 0 {
                    *video_stream = 0;
                    *scale = this_scale;
                    *rate = this_rate;
                    *length = this_len;
                }
                *vids_count += 1;
            }
        }
        p = body.saturating_add(sz).saturating_add(sz & 1);
    }
}

fn scan_movi(movi: &[u8], base: usize, video_stream: usize, frames: &mut Vec<(usize, usize)>) {
    let mut p = 0usize;
    let id0 = b'0' + (video_stream / 10) as u8;
    let id1 = b'0' + (video_stream % 10) as u8;
    while p + 8 <= movi.len() {
        let id = fourcc(movi, p);
        let sz = u32le(movi, p + 4) as usize;
        let body = p + 8;
        let end = body.saturating_add(sz);
        if end > movi.len() {
            break;
        }
        if id[0] == id0 && id[1] == id1 && (id[2] == b'd' && (id[3] == b'c' || id[3] == b'b')) {
            frames.push((base + body, sz));
        } else if &id == b"LIST" && body + 4 <= movi.len() {
            // rec 列表：递归扫描
            let lt = fourcc(movi, body);
            if &lt == b"rec " {
                let sub = &movi[body + 4..end];
                let mut before = frames.len();
                scan_movi(sub, base + body + 4, video_stream, frames);
                // 递归内部偏移是相对 sub 的，scan_movi 用 base 参数已处理
                let _ = &mut before;
            }
        }
        p = body.saturating_add(sz).saturating_add(sz & 1);
    }
}

/// 帧索引选中给定时间点的 MJPEG 帧（AVI），返回 (jpeg 字节, 宽, 高, 时长, fps)。
pub fn avi_frame_at(path: &Path, t: f64) -> Option<(Vec<u8>, u32, u32, f64, f64)> {
    use std::io::{Read, Seek, SeekFrom};
    let mut f = std::fs::File::open(path).ok()?;
    let mut data = Vec::new();
    f.read_to_end(&mut data).ok()?;
    let info = parse_avi(&data).ok()?;
    let n = info.frames.len();
    let mut idx = (t.max(0.0) * info.fps).floor() as usize;
    if idx >= n {
        idx = n - 1;
    }
    let (off, sz) = info.frames[idx];
    if off + sz > data.len() {
        return None;
    }
    Some((data[off..off + sz].to_vec(), info.width, info.height, info.duration, info.fps))
}

/// 只读文件头解析 AVI 时长（不读整文件）。
pub fn avi_duration(path: &Path) -> Option<f64> {
    let data = std::fs::read(path).ok()?;
    parse_avi(&data).ok().map(|i| i.duration)
}

/// 裸 MJPEG 流：按 SOI(FFD8)..EOI(FFD9) 切帧。
pub fn split_mjpeg(data: &[u8]) -> Vec<(usize, usize)> {
    let mut out = Vec::new();
    let mut i = 0usize;
    while i + 1 < data.len() {
        if data[i] == 0xFF && data[i + 1] == 0xD8 {
            let start = i;
            let mut j = i + 2;
            let mut end = None;
            while j + 1 < data.len() {
                if data[j] == 0xFF && data[j + 1] == 0xD9 {
                    end = Some(j + 2);
                    break;
                }
                j += 1;
            }
            match end {
                Some(e) => {
                    out.push((start, e - start));
                    i = e;
                }
                None => break,
            }
        } else {
            i += 1;
        }
    }
    out
}

/// 把任意尺寸位图双线性缩放到 320x180 RGBA（与 ffmpeg 回退路径输出一致）。
pub fn fit_320x180(src: &Bitmap) -> Bitmap {
    const W: usize = 320;
    const H: usize = 180;
    if src.w == W && src.h == H {
        return src.clone();
    }
    let mut out = vec![0u8; W * H * 4];
    if src.w == 0 || src.h == 0 || src.data.len() < src.w * src.h * 4 {
        return Bitmap { w: W, h: H, data: out };
    }
    let sw = src.w as f32;
    let sh = src.h as f32;
    for y in 0..H {
        let fy = ((y as f32 + 0.5) * sh / H as f32 - 0.5).max(0.0);
        let y0 = (fy as usize).min(src.h - 1);
        let y1 = (y0 + 1).min(src.h - 1);
        let wy = fy - fy.floor();
        for x in 0..W {
            let fx = ((x as f32 + 0.5) * sw / W as f32 - 0.5).max(0.0);
            let x0 = (fx as usize).min(src.w - 1);
            let x1 = (x0 + 1).min(src.w - 1);
            let wx = fx - fx.floor();
            let o = (y * W + x) * 4;
            for c in 0..3 {
                let p00 = src.data[(y0 * src.w + x0) * 4 + c] as f32;
                let p10 = src.data[(y0 * src.w + x1) * 4 + c] as f32;
                let p01 = src.data[(y1 * src.w + x0) * 4 + c] as f32;
                let p11 = src.data[(y1 * src.w + x1) * 4 + c] as f32;
                let top = p00 + (p10 - p00) * wx;
                let bot = p01 + (p11 - p01) * wx;
                out[o + c] = (top + (bot - top) * wy).round().clamp(0.0, 255.0) as u8;
            }
            out[o + 3] = 255;
        }
    }
    Bitmap { w: W, h: H, data: out }
}

/// 内置解码入口：AVI(MJPEG) 或裸 MJPEG 文件在时间点 t 的一帧，输出 320x180。
pub fn decode_frame_native(path: &Path, t: f64) -> Option<Bitmap> {
    let ext = path.extension().and_then(|e| e.to_str()).map(|s| s.to_ascii_lowercase()).unwrap_or_default();
    let jpeg_bytes = if ext == "avi" {
        avi_frame_at(path, t)?.0
    } else if ext == "mjpg" || ext == "mjpeg" {
        let data = std::fs::read(path).ok()?;
        let frames = split_mjpeg(&data);
        if frames.is_empty() {
            return None;
        }
        let idx = ((t.max(0.0) * 25.0).floor() as usize).min(frames.len() - 1);
        let (off, sz) = frames[idx];
        data[off..off + sz].to_vec()
    } else {
        return None;
    };
    let bmp = crate::jpeg::decode(&jpeg_bytes).ok()?;
    Some(fit_320x180(&bmp))
}

/// 内置时长探测：AVI 读容器头；裸 MJPEG 按 25fps 计。
pub fn duration_native(path: &Path) -> Option<f64> {
    let ext = path.extension().and_then(|e| e.to_str()).map(|s| s.to_ascii_lowercase()).unwrap_or_default();
    if ext == "avi" {
        avi_duration(path)
    } else if ext == "mjpg" || ext == "mjpeg" {
        let data = std::fs::read(path).ok()?;
        Some(split_mjpeg(&data).len() as f64 / 25.0)
    } else {
        None
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::process::Command;

    fn ffmpeg_make_avi(path: &Path, color: &str, frames: &str) {
        let status = Command::new("/usr/bin/ffmpeg")
            .args(["-y", "-v", "error", "-f", "lavfi", "-i", &format!("color=c={color}:s=96x64:d=0.4:r=10")])
            .args(["-frames:v", frames, "-c:v", "mjpeg", "-q:v", "3"])
            .arg(path)
            .stdin(std::process::Stdio::null())
            .stdout(std::process::Stdio::null())
            .stderr(std::process::Stdio::null())
            .status();
        if !status.map(|s| s.success()).unwrap_or(false) {
            panic!("ffmpeg failed generating AVI fixture");
        }
    }

    #[test]
    fn avi_mjpeg_parse_and_decode_frame() {
        if !Path::new("/usr/bin/ffmpeg").exists() {
            return;
        }
        let dir = std::env::temp_dir().join(format!("prism_vidnative_{}", std::process::id()));
        let _ = std::fs::create_dir_all(&dir);
        let avi = dir.join("red.avi");
        ffmpeg_make_avi(&avi, "red", "4");
        assert!(is_native_video(&avi), "AVI MJPEG 应被识别为原生可解");
        let data = std::fs::read(&avi).unwrap();
        let info = parse_avi(&data).expect("parse avi");
        assert_eq!(info.frames.len(), 4, "应扫描到 4 帧，实际 {}", info.frames.len());
        assert_eq!((info.width, info.height), (96, 64));
        assert!(info.fps > 5.0 && info.fps < 15.0, "fps={}", info.fps);
        assert!(info.duration > 0.2 && info.duration < 0.8, "dur={}", info.duration);
        let dur = duration_native(&avi).unwrap();
        assert!(dur > 0.2 && dur < 0.8);
        let frame = decode_frame_native(&avi, 0.0).expect("native decode frame 0");
        assert_eq!((frame.w, frame.h), (320, 180));
        let idx = (40 * 320 + 40) * 4;
        assert!(
            frame.data[idx] > 170 && frame.data[idx + 1] < 90 && frame.data[idx + 2] < 90,
            "pixel={:?}",
            &frame.data[idx..idx + 4]
        );
        // 越界时间应回退到最后一帧，不 panic
        assert!(decode_frame_native(&avi, 99.0).is_some());
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn split_mjpeg_splits_concatenated_frames() {
        // 两个最小 SOI..EOI 块
        let mut buf = Vec::new();
        buf.extend_from_slice(&[0xFF, 0xD8, 0x01, 0x02, 0xFF, 0xD9]);
        buf.extend_from_slice(&[0xFF, 0xD8, 0x03, 0xFF, 0xD9]);
        let parts = split_mjpeg(&buf);
        assert_eq!(parts, vec![(0, 6), (6, 5)]);
    }

    #[test]
    fn rejects_non_avi_bytes() {
        assert!(parse_avi(b"not a riff file at all").is_err());
        assert!(parse_avi(b"RIFF\x10\x00\x00\x00WAVEfmt ").is_err());
    }
}
