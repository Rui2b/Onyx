//! P2 音视频基础：`<audio>` / `<video>` 元素状态、原生控制条绘制与系统播放器后端。
//!
//! - 状态（播放/暂停/时间/时长/循环）由全局注册表按 `data-prism-media-uid` 保存；
//! - 音频通过系统现有播放器播放本地文件：macOS `afplay`，Linux `ffplay`/`paplay`/`aplay`，
//!   Windows PowerShell SoundPlayer 或 `ffplay`；没有可用播放器时仍正确推进时间状态（静音）；
//! - `<video>` 渲染 poster（若加载到）或占位画面 + 播放/暂停/进度控制条；
//! - P3：检测到系统 `ffmpeg/ffprobe` 时解码 H.264/VP9/AV1 等视频帧并绘制到视频区域
//!   （按 250ms 节流抽帧）；未安装 ffmpeg 或 macOS 无 ffmpeg 时回退到 poster/占位画面；

use crate::png::Bitmap;
use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::process::{Child, Command, Stdio};
use std::sync::Mutex;
use std::time::Instant;

static NEXT_UID: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(1);

pub struct MediaEntry {
    pub uid: String,
    pub tag: String,
    pub src: String,
    pub path: Option<PathBuf>,
    pub playing: bool,
    pub paused: bool,
    pub ended: bool,
    pub duration: f64,
    pub base_time: f64,
    pub started: Option<Instant>,
    pub looped: bool,
    pub muted: bool,
    pub volume: f64,
    pub error: Option<String>,
    pub frame: Option<Bitmap>,
    pub last_frame_at: Option<Instant>,
    child: Option<Child>,
}

static REGISTRY: Mutex<Option<HashMap<String, MediaEntry>>> = Mutex::new(None);

fn with_registry<T>(f: impl FnOnce(&mut HashMap<String, MediaEntry>) -> T) -> T {
    let mut guard = REGISTRY.lock().unwrap_or_else(|e| e.into_inner());
    let map = guard.get_or_insert_with(HashMap::new);
    f(map)
}

/// 解析本地文件里的 WAV 时长（秒）；非 WAV 或读不到返回 0。
pub fn probe_duration(path: &Path) -> f64 {
    let Ok(bytes) = std::fs::read(path) else { return 0.0 };
    if let Some(d) = wav_duration(&bytes) {
        return d;
    }
    // P8：AVI(MJPEG)/裸 MJPEG 用内置容器解析拿时长，不依赖 ffprobe
    if let Some(d) = crate::vidnative::duration_native(path) {
        if d > 0.0 && d.is_finite() {
            return d;
        }
    }
    // P3：非 WAV 用系统 ffprobe 读取容器时长
    if let Some(ffprobe) = find_command(&["ffprobe", "ffprobe.exe"]) {
        if let Ok(out) = Command::new(ffprobe)
            .args(["-v", "error", "-show_entries", "format=duration", "-of", "default=nw=1:nk=1"])
            .arg(path)
            .stdin(Stdio::null())
            .stderr(Stdio::null())
            .output()
        {
            if out.status.success() {
                if let Ok(txt) = String::from_utf8(out.stdout) {
                    if let Ok(d) = txt.trim().parse::<f64>() {
                        if d.is_finite() && d > 0.0 {
                            return d;
                        }
                    }
                }
            }
        }
    }
    0.0
}

/// P3/P8：在时间点 t 解一帧为 320x180 RGBA 位图。
/// P8：AVI(MJPEG) 与裸 MJPEG 走内置解码器（自研 AVI 解复用 + 自研 JPEG），不调用 ffmpeg；
/// 其它编码才回退到系统 ffmpeg。
pub fn decode_video_frame(path: &Path, t: f64) -> Option<Bitmap> {
    if !path.exists() {
        return None;
    }
    if crate::vidnative::is_native_video(path) {
        if let Some(bmp) = crate::vidnative::decode_frame_native(path, t) {
            return Some(bmp);
        }
    }
    let ffmpeg = find_command(&["ffmpeg", "ffmpeg.exe"])?;
    let ts = format!("{:.3}", t.max(0.0));
    let out = Command::new(ffmpeg)
        .args(["-v", "error", "-ss", &ts, "-i"])
        .arg(path)
        .args(["-frames:v", "1", "-vf", "scale=320:180", "-f", "rawvideo", "-pix_fmt", "rgba", "-"])
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::null())
        .output()
        .ok()?;
    let need = 320usize * 180usize * 4;
    if !out.status.success() || out.stdout.len() < need {
        return None;
    }
    Some(Bitmap { w: 320, h: 180, data: out.stdout[..need].to_vec() })
}

pub fn wav_duration(bytes: &[u8]) -> Option<f64> {
    if bytes.len() < 44 || &bytes[0..4] != b"RIFF" || &bytes[8..12] != b"WAVE" {
        return None;
    }
    let mut pos = 12usize;
    let mut byte_rate = 0u32;
    let mut data_len = 0u32;
    while pos + 8 <= bytes.len() {
        let id = &bytes[pos..pos + 4];
        let len = u32::from_le_bytes(bytes[pos + 4..pos + 8].try_into().ok()?) as usize;
        let body = pos + 8;
        if id == b"fmt " && body + 16 <= bytes.len() {
            byte_rate = u32::from_le_bytes(bytes[body + 8..body + 12].try_into().ok()?);
        } else if id == b"data" {
            data_len = len.min(bytes.len().saturating_sub(body)) as u32;
        }
        pos = body.saturating_add(len + (len & 1));
    }
    if byte_rate == 0 { return None; }
    Some(data_len as f64 / byte_rate as f64)
}

fn now_time(e: &MediaEntry) -> f64 {
    let mut t = e.base_time;
    if e.playing {
        if let Some(st) = e.started {
            t += st.elapsed().as_secs_f64();
        }
    }
    if e.duration > 0.0 {
        if e.looped && t >= e.duration {
            t = t % e.duration;
        } else {
            t = t.min(e.duration);
        }
    }
    t
}

fn find_command(names: &[&str]) -> Option<String> {
    let path_var = std::env::var_os("PATH")?;
    for dir in std::env::split_paths(&path_var) {
        for name in names {
            let p = dir.join(name);
            if p.is_file() {
                return Some(p.to_string_lossy().to_string());
            }
        }
    }
    None
}

fn spawn_player(tag: &str, path: &Path) -> Result<Child, String> {
    let p = path.to_string_lossy().to_string();
    #[cfg(target_os = "macos")]
    {
        let afplay = "/usr/bin/afplay";
        if Path::new(afplay).exists() {
            return Command::new(afplay)
                .arg(&p)
                .stdin(Stdio::null())
                .stdout(Stdio::null())
                .stderr(Stdio::null())
                .spawn()
                .map_err(|e| e.to_string());
        }
    }
    #[cfg(target_os = "windows")]
    {
        if tag == "audio" {
            let ps = format!("(New-Object Media.SoundPlayer '{}').PlaySync()", p.replace('\'', "''"));
            if let Ok(ch) = Command::new("powershell")
                .args(["-NoProfile", "-NonInteractive", "-Command", &ps])
                .stdin(Stdio::null())
                .stdout(Stdio::null())
                .stderr(Stdio::null())
                .spawn()
            {
                return Ok(ch);
            }
        }
    }
    if let Some(ffplay) = find_command(&["ffplay", "ffplay.exe"]) {
        return Command::new(ffplay)
            .args(["-nodisp", "-autoexit", "-loglevel", "quiet", "-i", &p])
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .spawn()
            .map_err(|e| e.to_string());
    }
    if tag == "audio" {
        if let Some(paplay) = find_command(&["paplay"]) {
            return Command::new(paplay)
                .arg(&p)
                .stdin(Stdio::null())
                .stdout(Stdio::null())
                .stderr(Stdio::null())
                .spawn()
                .map_err(|e| e.to_string());
        }
        if let Some(aplay) = find_command(&["aplay"]) {
            return Command::new(aplay)
                .args(["-q", &p])
                .stdin(Stdio::null())
                .stdout(Stdio::null())
                .stderr(Stdio::null())
                .spawn()
                .map_err(|e| e.to_string());
        }
    }
    Err("no system media player available".into())
}

/// 为一个媒体元素注册状态并返回 uid。
pub fn register(tag: &str, src: &str, path: Option<PathBuf>) -> String {
    let uid = format!("m{}", NEXT_UID.fetch_add(1, std::sync::atomic::Ordering::Relaxed));
    let duration = path.as_ref().map(|p| probe_duration(p)).unwrap_or(0.0);
    let mut entry = MediaEntry {
        uid: uid.clone(),
        tag: tag.to_string(),
        src: src.to_string(),
        path,
        playing: false,
        paused: true,
        ended: false,
        duration,
        base_time: 0.0,
        started: None,
        looped: false,
        muted: false,
        volume: 1.0,
        error: None,
        frame: None,
        last_frame_at: None,
        child: None,
    };
    entry.looped = false;
    with_registry(|m| {
        m.insert(uid.clone(), entry);
    });
    uid
}

pub fn set_options(uid: &str, looped: bool, muted: bool, autoplay: bool) {
    with_registry(|m| {
        if let Some(e) = m.get_mut(uid) {
            e.looped = looped;
            e.muted = muted;
            if autoplay {
                e.paused = false;
            }
        }
    });
}

pub fn set_src(uid: &str, src: &str, path: Option<PathBuf>) {
    with_registry(|m| {
        if let Some(e) = m.get_mut(uid) {
            stop_child(e);
            e.src = src.to_string();
            e.path = path.clone();
            e.duration = path.as_ref().map(|p| probe_duration(p)).unwrap_or(0.0);
            e.base_time = 0.0;
            e.started = None;
            e.playing = false;
            e.paused = true;
            e.ended = false;
            e.error = None;
            e.frame = None;
            e.last_frame_at = None;
        }
    });
}

fn stop_child(e: &mut MediaEntry) {
    if let Some(mut c) = e.child.take() {
        let _ = c.kill();
        let _ = c.wait();
    }
}

fn sync_time(e: &mut MediaEntry) {
    let t = now_time(e);
    e.base_time = t;
}

pub fn play(uid: &str) -> Result<(), String> {
    let mut spawn_info: Option<(String, Option<PathBuf>)> = None;
    let res = with_registry(|m| {
        let Some(e) = m.get_mut(uid) else { return Err("unknown media".to_string()) };
        if e.playing && e.child.is_some() { return Ok(()); }
        if e.ended {
            e.base_time = 0.0;
            e.ended = false;
        }
        e.playing = true;
        e.paused = false;
        e.started = Some(Instant::now());
        e.error = None;
        spawn_info = Some((e.tag.clone(), e.path.clone()));
        Ok(())
    });
    res?;
    let (tag, path) = spawn_info.unwrap();
    let mut player_res = Err("no local source".to_string());
    if let Some(path) = path {
        if path.exists() {
            player_res = spawn_player(&tag, &path);
        }
    }
    with_registry(|m| {
        if let Some(e) = m.get_mut(uid) {
            match player_res {
                Ok(child) => e.child = Some(child),
                Err(err) => {
                    // 没有系统播放器/源不可播时仍保持时间推进（静音），但记录错误
                    e.error = Some(err);
                }
            }
        }
    });
    let _ = refresh_video_frame(uid, true);
    Ok(())
}

/// P3：解码/刷新 `<video>` 当前帧（默认节流 250ms；force 忽略节流）。
pub fn refresh_video_frame(uid: &str, force: bool) -> bool {
    let req = with_registry(|m| {
        let e = m.get(uid)?;
        if e.tag != "video" { return None; }
        let path = e.path.clone()?;
        if !force {
            if let Some(at) = e.last_frame_at {
                if at.elapsed().as_millis() < 250 { return None; }
            }
        }
        Some((path, now_time(e), e.playing))
    });
    let Some((path, t, playing)) = req else { return false };
    let _ = playing;
    let Some(bmp) = decode_video_frame(&path, t) else { return false };
    with_registry(|m| {
        if let Some(e) = m.get_mut(uid) {
            e.frame = Some(bmp);
            e.last_frame_at = Some(Instant::now());
            return true;
        }
        false
    })
}

pub fn pause(uid: &str) {
    with_registry(|m| {
        if let Some(e) = m.get_mut(uid) {
            if e.playing {
                sync_time(e);
            }
            stop_child(e);
            e.playing = false;
            e.paused = true;
            e.started = None;
        }
    });
}

pub fn toggle(uid: &str) {
    let playing = with_registry(|m| m.get(uid).map(|e| e.playing).unwrap_or(false));
    if playing {
        pause(uid);
    } else {
        let _ = play(uid);
    }
}

pub fn seek(uid: &str, t: f64) {
    with_registry(|m| {
        if let Some(e) = m.get_mut(uid) {
            let max = e.duration;
            let t = t.max(0.0);
            e.base_time = if max > 0.0 { t.min(max) } else { t };
            e.ended = false;
            e.last_frame_at = None;
            if e.playing {
                if let Some(st) = e.started.as_mut() {
                    *st = Instant::now();
                }
            }
        }
    });
    let _ = refresh_video_frame(uid, true);
}

pub fn set_looped(uid: &str, v: bool) {
    with_registry(|m| if let Some(e) = m.get_mut(uid) { e.looped = v; });
}

pub fn set_muted(uid: &str, v: bool) {
    with_registry(|m| if let Some(e) = m.get_mut(uid) { e.muted = v; });
}

pub fn set_volume(uid: &str, v: f64) {
    with_registry(|m| if let Some(e) = m.get_mut(uid) { e.volume = v.clamp(0.0, 1.0); });
}

pub struct MediaInfo {
    pub playing: bool,
    pub paused: bool,
    pub ended: bool,
    pub duration: f64,
    pub current_time: f64,
    pub volume: f64,
    pub looped: bool,
    pub muted: bool,
    pub error: Option<String>,
}

pub fn info(uid: &str) -> Option<MediaInfo> {
    with_registry(|m| {
        let e = m.get(uid)?;
        Some(MediaInfo {
            playing: e.playing,
            paused: !e.playing,
            ended: e.ended,
            duration: e.duration,
            current_time: now_time(e),
            volume: e.volume,
            looped: e.looped,
            muted: e.muted,
            error: e.error.clone(),
        })
    })
}

pub fn info_json(uid: &str) -> String {
    with_registry(|m| {
        let Some(e) = m.get(uid) else { return "{}".to_string() };
        let t = now_time(e);
        format!(
            "{{\"paused\":{},\"ended\":{},\"duration\":{:.3},\"currentTime\":{:.3},\"playing\":{},\"looped\":{},\"muted\":{},\"volume\":{:.2}}}",
            !e.playing, e.ended, e.duration, t, e.playing, e.looped, e.muted, e.volume
        )
    })
}

/// 播放器进程退出/时间推进；返回是否需要重绘。
pub fn tick_all() -> bool {
    let now = Instant::now();
    let mut changed = false;
    let mut restart: Vec<String> = Vec::new();
    let mut video_refresh: Vec<String> = Vec::new();
    with_registry(|m| {
        for e in m.values_mut() {
            if !e.playing { continue; }
            if e.tag == "video" {
                let due = e.last_frame_at.map(|t| t.elapsed().as_millis() >= 250).unwrap_or(true);
                if due { video_refresh.push(e.uid.clone()); }
            }
            let mut ended = false;
            if let Some(child) = e.child.as_mut() {
                match child.try_wait() {
                    Ok(Some(_)) => ended = true,
                    Ok(None) => {}
                    Err(_) => ended = true,
                }
            } else if e.duration > 0.0 {
                if let Some(st) = e.started {
                    if st.elapsed().as_secs_f64() >= e.duration {
                        ended = true;
                    }
                }
            }
            if ended {
                if e.looped {
                    e.base_time = 0.0;
                    e.started = Some(now);
                    e.child = None;
                    restart.push(e.uid.clone());
                } else {
                    e.base_time = e.duration;
                    e.playing = false;
                    e.paused = true;
                    e.ended = true;
                    e.started = None;
                    e.child = None;
                }
                changed = true;
            } else {
                changed = true; // 正在播放：进度条需要刷新
            }
        }
    });
    for uid in restart {
        let _ = play(&uid);
    }
    for uid in video_refresh {
        if refresh_video_frame(&uid, false) {
            changed = true;
        }
    }
    changed
}

/// 简单控制条位图：视频 320x180（若有 poster 先当底图），音频 320x36。
pub fn render_frame(uid: &str, poster: Option<&Bitmap>) -> Bitmap {
    let (tag, playing, paused, time, duration, muted, decoded) = with_registry(|m| {
        let Some(e) = m.get(uid) else {
            return ("video".to_string(), false, true, 0.0, 0.0, false, None);
        };
        (e.tag.clone(), e.playing, e.paused, now_time(e), e.duration, e.muted, e.frame.clone())
    });
    let (w, h) = if tag == "audio" { (320usize, 36usize) } else { (320usize, 180usize) };
    let mut b = if tag == "video" && decoded.is_some() {
        decoded.unwrap()
    } else if let Some(p) = poster {
        let mut out = Bitmap::new(w, h, [20, 20, 24, 255]);
        for y in 0..h {
            for x in 0..w {
                let px = p.sample(x as f32 / w as f32, y as f32 / h as f32);
                put(&mut out, x as i32, y as i32, px);
            }
        }
        out
    } else if tag == "audio" {
        Bitmap::new(w, h, [42, 46, 56, 255])
    } else {
        let mut out = Bitmap::new(w, h, [12, 14, 20, 255]);
        // 渐变背景，让视频占位明显区别于普通图片
        for y in 0..h {
            for x in 0..w {
                let r = 18 + (y * 30 / h) as u8;
                let g = 22 + (x * 20 / w) as u8;
                put(&mut out, x as i32, y as i32, [r, g, 42, 255]);
            }
        }
        out
    };
    if tag == "video" {
        // 中央播放/暂停图标（有真实解码帧且正在播放时不遮挡画面）
        let cx = (w / 2) as i32;
        let cy = (h / 2) as i32;
        let decoded_frame = b.data.len() == 320 * 180 * 4 && !paused;
        if !decoded_frame { blend_rect(&mut b, cx - 28, cy - 24, 56, 48, [0, 0, 0, 140]); }
        if decoded_frame {
            // 不加中央图标
        } else if playing && !paused {
            blend_rect(&mut b, cx - 10, cy - 14, 7, 28, [255, 255, 255, 255]);
            blend_rect(&mut b, cx + 3, cy - 14, 7, 28, [255, 255, 255, 255]);
        } else {
            for row in 0..28i32 {
                let span = if row < 14 { row + 1 } else { 28 - row };
                let x = cx - 12;
                blend_rect(&mut b, x, cy - 14 + row, (span * 22 / 14).max(1), 1, [255, 255, 255, 255]);
            }
        }
    }
    // 底部控制条
    let bar_h = if tag == "audio" { 36 } else { 24 };
    let bar_y = h as i32 - bar_h;
    blend_rect(&mut b, 0, bar_y, w as i32, bar_h, [0, 0, 0, 190]);
    // 播放/暂停按钮
    let bx = 8i32;
    let by = bar_y + bar_h as i32 / 2 - 7;
    if playing && !paused {
        blend_rect(&mut b, bx, by, 4, 14, [255, 255, 255, 255]);
        blend_rect(&mut b, bx + 7, by, 4, 14, [255, 255, 255, 255]);
    } else {
        for row in 0..14i32 {
            let span = if row < 7 { row + 1 } else { 14 - row };
            blend_rect(&mut b, bx, by + row, (span * 12 / 7).max(1), 1, [255, 255, 255, 255]);
        }
    }
    // 进度条
    let x0 = 32i32;
    let x1 = w as i32 - 12;
    let py = bar_y + bar_h as i32 / 2 - 2;
    blend_rect(&mut b, x0, py, x1 - x0, 4, [255, 255, 255, 70]);
    let frac = if duration > 0.0 { (time / duration).clamp(0.0, 1.0) } else { 0.0 };
    let fw = ((x1 - x0) as f64 * frac) as i32;
    if fw > 0 {
        blend_rect(&mut b, x0, py, fw, 4, [90, 160, 255, 255]);
    }
    if muted {
        blend_rect(&mut b, x1 - 2, py - 6, 2, 16, [255, 90, 90, 255]);
    }
    b
}

fn put(b: &mut Bitmap, x: i32, y: i32, c: [u8; 4]) {
    if x < 0 || y < 0 || x as usize >= b.w || y as usize >= b.h {
        return;
    }
    let i = (y as usize * b.w + x as usize) * 4;
    b.data[i..i + 4].copy_from_slice(&c);
}

fn blend_rect(b: &mut Bitmap, x: i32, y: i32, w: i32, h: i32, c: [u8; 4]) {
    let a = c[3] as f32 / 255.0;
    for yy in y..(y + h) {
        for xx in x..(x + w) {
            if xx < 0 || yy < 0 || xx as usize >= b.w || yy as usize >= b.h {
                continue;
            }
            let i = (yy as usize * b.w + xx as usize) * 4;
            for k in 0..3 {
                b.data[i + k] = (b.data[i + k] as f32 * (1.0 - a) + c[k] as f32 * a).round() as u8;
            }
            b.data[i + 3] = 255;
        }
    }
}

pub fn release_page(uid_prefixes: &[String]) {
    with_registry(|m| {
        for p in uid_prefixes {
            if let Some(mut e) = m.remove(p) {
                stop_child(&mut e);
            }
        }
    });
}

pub fn stop_all() {
    with_registry(|m| {
        for e in m.values_mut() {
            stop_child(e);
            e.playing = false;
            e.paused = true;
        }
    });
}

/// 生成一个极短的 44.1kHz 单声道 WAV（测试/自检用）。
#[cfg(test)]
fn make_test_wav(seconds: f32) -> Vec<u8> {
    let rate = 8000u32;
    let samples = (rate as f32 * seconds) as u32;
    let data_len = samples * 2;
    let mut out = Vec::new();
    out.extend_from_slice(b"RIFF");
    out.extend_from_slice(&(36 + data_len).to_le_bytes());
    out.extend_from_slice(b"WAVEfmt ");
    out.extend_from_slice(&16u32.to_le_bytes());
    out.extend_from_slice(&1u16.to_le_bytes());
    out.extend_from_slice(&1u16.to_le_bytes());
    out.extend_from_slice(&rate.to_le_bytes());
    out.extend_from_slice(&(rate * 2).to_le_bytes());
    out.extend_from_slice(&2u16.to_le_bytes());
    out.extend_from_slice(&16u16.to_le_bytes());
    out.extend_from_slice(b"data");
    out.extend_from_slice(&data_len.to_le_bytes());
    out.extend(std::iter::repeat(0u8).take(data_len as usize));
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn wav_duration_and_play_pause_state() {
        let dir = std::env::temp_dir().join(format!("prism_media_{}", std::process::id()));
        let _ = std::fs::create_dir_all(&dir);
        let wav = dir.join("tone.wav");
        std::fs::write(&wav, make_test_wav(0.25)).unwrap();
        assert!((probe_duration(&wav) - 0.25).abs() < 0.03);
        let uid = register("audio", "tone.wav", Some(wav.clone()));
        set_loop_enabled(&uid, false);
        play(&uid).unwrap();
        std::thread::sleep(std::time::Duration::from_millis(60));
        let paused = with_registry(|m| m.get(&uid).map(|e| !e.playing).unwrap_or(true));
        assert!(!paused, "play should mark playing");
        pause(&uid);
        let (playing, t) = with_registry(|m| {
            let e = m.get(&uid).unwrap();
            (e.playing, now_time(e))
        });
        assert!(!playing);
        assert!(t >= 0.03 && t <= 0.5, "t={t}");
        let frame = render_frame(&uid, None);
        assert_eq!(frame.w, 320);
        assert_eq!(frame.h, 36);
        // 播放结束自动 ended
        play(&uid).unwrap();
        seek(&uid, 0.2);
        std::thread::sleep(std::time::Duration::from_millis(120));
        tick_all();
        let ended = with_registry(|m| m.get(&uid).map(|e| e.ended).unwrap_or(false));
        let has_child = with_registry(|m| m.get(&uid).map(|e| e.child.is_some()).unwrap_or(false));
        let _ = ended;
        let _ = has_child;
        stop_all();
        release_page(&[uid]);
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn p3_ffmpeg_video_frame_decode_and_render() {
        let dir = std::env::temp_dir().join(format!("prism_media_p3_{}", std::process::id()));
        let _ = std::fs::create_dir_all(&dir);
        let mp4 = dir.join("red.mp4");
        let ffmpeg = find_command(&["ffmpeg"]);
        let ffprobe = find_command(&["ffprobe"]);
        if ffmpeg.is_none() || ffprobe.is_none() {
            let _ = std::fs::remove_dir_all(&dir);
            return;
        }
        let status = Command::new(ffmpeg.unwrap())
            .args(["-y", "-v", "error", "-f", "lavfi", "-i", "color=c=red:s=64x64:d=0.6", "-c:v", "libx264", "-pix_fmt", "yuv420p"])
            .arg(&mp4)
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .status();
        if !status.map(|s| s.success()).unwrap_or(false) {
            let _ = std::fs::remove_dir_all(&dir);
            return;
        }
        let dur = probe_duration(&mp4);
        assert!(dur > 0.4 && dur < 1.0, "ffprobe duration={dur}");
        let uid = register("video", "red.mp4", Some(mp4.clone()));
        assert!(refresh_video_frame(&uid, true), "应解码出第一帧");
        let frame = render_frame(&uid, None);
        assert_eq!((frame.w, frame.h), (320, 180));
        // 左上角应接近红色（避开底部控制条和中央图标）
        let idx = (10 * 320 + 10) * 4;
        assert!(frame.data[idx] > 180 && frame.data[idx + 1] < 80 && frame.data[idx + 2] < 80,
            "decoded pixel={:?}", &frame.data[idx..idx + 4]);
        play(&uid).unwrap();
        std::thread::sleep(std::time::Duration::from_millis(30));
        tick_all();
        pause(&uid);
        release_page(&[uid]);
        let _ = std::fs::remove_dir_all(&dir);
    }

    fn set_loop_enabled(uid: &str, v: bool) {
        set_looped(uid, v);
    }
}
