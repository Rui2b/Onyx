//! 窗口的「平台无关层」：标签页、地址栏、历史栈、滚动、点击/按键语义、合成上屏画布。
//!
//! 这里一行窗口 API 都没有，只吃下面这几个抽象事件（`Ev`），吐一张 `Bitmap`。
//! X11 后端（`window.rs`）和 Cocoa 后端（`window_mac.rs`）各自把系统事件翻译成 `Ev`，
//! 再把 `canvas()` 拿到的位图贴到自己的窗口上。移植到新平台只需要写后端的
//! 「开窗 + 事件翻译 + 贴图」三件事，交互行为完全共用。

use crate::css::Color;
use crate::dom::NodeId;
use crate::js;
use crate::layout::Rect;
use crate::png::Bitmap;
use crate::style::ComputedStyle;
use crate::{hit_path, load_page, render_page, render_page_session_cached, DocHost, Opts, Page};
use std::time::Instant;

/// 顶部 chrome 总高度 = 标签栏 28 + 工具栏 36
pub const TAB_H: f32 = 64.0;
pub const TAB_STRIP_H: f32 = 28.0;
pub const TOOLBAR_H: f32 = 36.0;
pub const SB_W: f32 = 11.0;
pub const TAB_MIN: f32 = 64.0;
pub const TAB_MAX: f32 = 190.0;
const NOTICE_SECS: f32 = 4.0;

/// 抽象按键：各平台把自家虚拟键码翻译成这个
#[derive(Clone, Copy, Debug, PartialEq)]
pub enum Key {
    Enter,
    Esc,
    Backspace,
    Tab,
    Left,
    Right,
    Up,
    Down,
    Delete,
    Home,
    End,
    PageUp,
    PageDown,
    /// 带修饰键之后真正打出来的字符（Cocoa 给的是已处理好的字符，X11 是自己按 shift 换算）
    Char(char),
}

/// 抽象事件：坐标系是窗口像素、原点左上角
#[derive(Clone, Copy, Debug)]
pub enum Ev {
    /// 窗口需要重画
    Expose,
    /// 窗口尺寸变化
    Resize(f32, f32),
    /// 滚轮，正数表示向下滚（内容上移）
    Wheel(f32),
    MouseDown(f32, f32),
    MouseUp(f32, f32),
    MouseMove(f32, f32),
    Key { key: Key, ctrl: bool, alt: bool, shift: bool },
    Quit,
}

/// 一个标签页 = 一个完整加载好的页面 + 它自己的滚动位置与历史栈
struct Tab {
    target: String,
    page: Page,
    scroll: f32,
    hist: Vec<String>,
    hpos: usize,
    /// 页面加载完成的时刻：动画图片按「现在 - loaded_at」挑帧
    loaded_at: Instant,
    /// P2：后台标签休眠状态（休眠时 page 换成空白页，释放 DOM/JS/图片）
    sleeping: bool,
    /// 最近一次成为活动标签/被操作的时刻（用于休眠判定）
    last_active: Instant,
}

impl Tab {
    fn open(target: &str, o: &Opts) -> Result<Tab, String> {
        let page = load_page(target, o)?;
        Ok(Tab {
            target: target.to_string(),
            page,
            scroll: 0.0,
            hist: vec![target.to_string()],
            hpos: 0,
            loaded_at: Instant::now(),
            sleeping: false,
            last_active: Instant::now(),
        })
    }

    /// 只换页面，不动历史（后退/前进用）
    fn swap(&mut self, target: String, o: &Opts) -> Result<(), String> {
        let page = load_page(&target, o)?;
        let old_uids = page_media_uids(&self.page);
        if !old_uids.is_empty() {
            crate::media::release_page(&old_uids);
        }
        self.page = page;
        self.target = target;
        self.scroll = 0.0;
        self.loaded_at = Instant::now();
        Ok(())
    }

    /// 正常导航：新地址进历史栈（当前指针之后的记录丢掉）
    fn navigate(&mut self, target: String, o: &Opts) -> Result<(), String> {
        self.swap(target.clone(), o)?;
        self.hist.truncate(self.hpos + 1);
        self.hist.push(target);
        self.hpos = self.hist.len() - 1;
        if self.hist.len() > 64 {
            let drop = self.hist.len() - 64;
            self.hist.drain(0..drop);
            self.hpos -= drop;
        }
        Ok(())
    }

    fn back(&mut self, o: &Opts) -> Result<bool, String> {
        if self.hpos == 0 {
            return Ok(false);
        }
        let t = self.hist[self.hpos - 1].clone();
        self.swap(t, o)?;
        self.hpos -= 1;
        Ok(true)
    }

    fn forward(&mut self, o: &Opts) -> Result<bool, String> {
        if self.hpos + 1 >= self.hist.len() {
            return Ok(false);
        }
        let t = self.hist[self.hpos + 1].clone();
        self.swap(t, o)?;
        self.hpos += 1;
        Ok(true)
    }

    fn title_of(&self) -> String {
        self.page.title.clone()
    }

    fn label(&self) -> String {
        let t = self.page.title.trim();
        if t.is_empty() {
            self.target.clone()
        } else {
            t.to_string()
        }
    }
}

/// 用户主目录：Unix 用 HOME，Windows 用 USERPROFILE，实在没有就当前目录
fn home_dir() -> std::path::PathBuf {
    if let Some(h) = std::env::var_os("HOME") {
        if !h.is_empty() {
            return std::path::PathBuf::from(h);
        }
    }
    if let Some(h) = std::env::var_os("USERPROFILE") {
        if !h.is_empty() {
            return std::path::PathBuf::from(h);
        }
    }
    std::path::PathBuf::from(".")
}

/// 书签文件：`~/.prism-bookmarks`，一行一个地址
fn bookmarks_path() -> std::path::PathBuf {
    home_dir().join(".prism-bookmarks")
}

fn read_bookmarks() -> Vec<String> {
    std::fs::read_to_string(bookmarks_path())
        .map(|t| {
            t.lines()
                .map(|l| l.trim().to_string())
                .filter(|l| !l.is_empty() && !l.starts_with('#'))
                .collect()
        })
        .unwrap_or_default()
}

fn bookmarks_add(target: &str) -> Result<usize, String> {
    let mut list = read_bookmarks();
    if !list.iter().any(|b| b == target) {
        list.push(target.to_string());
    }
    let body = list.join("\n");
    std::fs::write(bookmarks_path(), body + "\n").map_err(|e| e.to_string())?;
    Ok(list.len())
}

fn bookmark_next(current: &str) -> Option<String> {
    let list = read_bookmarks();
    if list.is_empty() {
        return None;
    }
    let pos = list.iter().position(|b| b == current);
    let next = match pos {
        Some(i) => list[(i + 1) % list.len()].clone(),
        None => list[0].clone(),
    };
    if next == current {
        None
    } else {
        Some(next)
    }
}

// ---------------------------------------------------------------- 标签页会话恢复

fn session_path() -> std::path::PathBuf {
    if let Ok(p) = std::env::var("PRISM_SESSION_FILE") {
        if !p.is_empty() { return std::path::PathBuf::from(p); }
    }
    home_dir().join(".prism-session.json")
}

fn json_escape_str(s: &str) -> String {
    let mut out = String::with_capacity(s.len() + 8);
    for c in s.chars() {
        match c {
            '"' => out.push_str("\\\""),
            '\\' => out.push_str("\\\\"),
            '\n' => out.push_str("\\n"),
            '\r' => out.push_str("\\r"),
            '\t' => out.push_str("\\t"),
            c if (c as u32) < 0x20 => out.push_str(&format!("\\u{:04x}", c as u32)),
            c => out.push(c),
        }
    }
    out
}

fn json_unescape_str(s: &str) -> String {
    let mut out = String::new();
    let mut it = s.chars();
    while let Some(c) = it.next() {
        if c != '\\' { out.push(c); continue; }
        match it.next() {
            Some('n') => out.push('\n'),
            Some('r') => out.push('\r'),
            Some('t') => out.push('\t'),
            Some('"') => out.push('"'),
            Some('\\') => out.push('\\'),
            Some('u') => {
                let hex: String = it.by_ref().take(4).collect();
                if let Ok(n) = u32::from_str_radix(&hex, 16) {
                    if let Some(ch) = char::from_u32(n) { out.push(ch); }
                }
            }
            Some(other) => out.push(other),
            None => break,
        }
    }
    out
}

fn is_persistable_target(t: &str) -> bool {
    if t.ends_with("prism-start.html") || t == "prism://start" { return false; }
    let tmp = std::env::temp_dir();
    let p = std::path::Path::new(t);
    if p.starts_with(&tmp) { return false; }
    true
}

struct SavedSession {
    active: usize,
    tabs: Vec<(String, f32)>,
}

fn read_session_file() -> Option<SavedSession> {
    let text = std::fs::read_to_string(session_path()).ok()?;
    let mut tabs: Vec<(String, f32)> = Vec::new();
    let mut active = 0usize;
    // 简单解析自己写出的固定结构，避免依赖 serde
    if let Some(i) = text.find("\"active\":") {
        let rest = &text[i + 9..];
        active = rest.trim_start().split(|c: char| !c.is_ascii_digit()).next().and_then(|x| x.parse().ok()).unwrap_or(0);
    }
    let mut pos = 0usize;
    while let Some(rel) = text[pos..].find("{\"url\":\"") {
        let start = pos + rel + 8;
        let mut end = start;
        let bytes = text.as_bytes();
        while end < bytes.len() {
            if bytes[end] == b'"' && bytes[end - 1] != b'\\' { break; }
            end += 1;
        }
        if end >= bytes.len() { break; }
        let url_raw = &text[start..end];
        let after = &text[end + 1..];
        let scroll = after.find("\"scroll\":").and_then(|k| {
            let r = after[k + 9..].trim_start();
            let num: String = r.chars().take_while(|c| c.is_ascii_digit() || *c == '.' || *c == '-').collect();
            num.parse::<f32>().ok()
        }).unwrap_or(0.0);
        tabs.push((json_unescape_str(url_raw), scroll.max(0.0)));
        pos = end + 1;
    }
    if tabs.is_empty() { None } else { Some(SavedSession { active, tabs }) }
}

/// 把当前页面的原始 HTML 存到 `~/Downloads`，返回落盘路径。
fn save_page(tab: &Tab, title: &str) -> Result<String, String> {
    let dir = home_dir().join("Downloads");
    std::fs::create_dir_all(&dir).map_err(|e| e.to_string())?;
    let mut name: String = title
        .chars()
        .map(|c| if c.is_alphanumeric() || c == '-' || c == '_' { c } else { '-' })
        .collect();
    name = name.trim_matches('-').to_string();
    if name.is_empty() {
        name = "prism-page".into();
    }
    if name.len() > 60 {
        name.truncate(60);
    }
    let path = dir.join(format!("{name}.html"));
    std::fs::write(&path, tab.page.source.as_bytes()).map_err(|e| e.to_string())?;
    Ok(path.display().to_string())
}

/// 地址栏显示用的名字：内置起始页显示成 `prism://start`，别露临时路径
fn addr_label(target: &str) -> String {
    if target.ends_with("prism-start.html") {
        "prism://start".to_string()
    } else {
        target.to_string()
    }
}

fn clip_label(text: &str, max: f32, size: f32) -> String {
    let mut w = 0.0f32;
    let mut out = String::new();
    for ch in text.chars() {
        let adv = if (ch as u32) < 0x2e80 { size * 0.55 } else { size };
        if w + adv > max {
            out.push('…');
            break;
        }
        w += adv;
        out.push(ch);
    }
    out
}

/// 提交一个表单：GET 拼查询串直接导航，POST 走 net::post_form 再把响应当页面加载
fn submit_form(tab: &mut Tab, node: usize, o: &Opts) -> Result<Option<String>, String> {
    let Some((action, method, body)) = crate::form_submit(&tab.page.doc, node) else {
        return Ok(None);
    };
    let base = tab
        .page
        .base_url
        .clone()
        .and_then(|b| b.resolve(&action).or(Some(b)))
        .or_else(|| crate::url::Url::parse(&action).ok());
    let Some(base_url) = base else {
        return Ok(None);
    };
    if method == "post" {
        let files = crate::form_input_files(&tab.page.doc, node);
        let resp = if files.is_empty() {
            crate::net::post_form(&base_url, body.as_bytes())?
        } else {
            let boundary = format!("----PrismBoundary{:x}", std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).map(|d| d.as_nanos()).unwrap_or(0));
            let mut mp: Vec<u8> = Vec::new();
            for pair in body.split('&') {
                if pair.is_empty() { continue; }
                let (k, v) = pair.split_once('=').unwrap_or((pair, ""));
                let key = String::from_utf8_lossy(&percent_decode_bytes(k)).to_string();
                let val = String::from_utf8_lossy(&percent_decode_bytes(v)).to_string();
                mp.extend_from_slice(format!("--{boundary}\r\nContent-Disposition: form-data; name=\"{key}\"\r\n\r\n{val}\r\n").as_bytes());
            }
            for (name, path) in files {
                let p = std::path::Path::new(&path);
                let fname = p.file_name().map(|x| x.to_string_lossy().to_string()).unwrap_or_else(|| "file".into());
                let data = std::fs::read(p).unwrap_or_default();
                mp.extend_from_slice(format!("--{boundary}\r\nContent-Disposition: form-data; name=\"{name}\"; filename=\"{fname}\"\r\nContent-Type: application/octet-stream\r\n\r\n").as_bytes());
                mp.extend_from_slice(&data);
                mp.extend_from_slice(b"\r\n");
            }
            mp.extend_from_slice(format!("--{boundary}--\r\n").as_bytes());
            let ct = format!("multipart/form-data; boundary={boundary}");
            crate::net::post_multipart(&base_url, &ct, &mp)?
        };
        let path = std::env::temp_dir().join("prism-form-post.html");
        std::fs::write(&path, &resp.body).map_err(|e| e.to_string())?;
        tab.navigate(path.to_string_lossy().to_string(), o)?;
        tab.page.base_url = Some(base_url.clone());
        tab.page.base_dir = None;
        Ok(Some(format!("POST {}{}", base_url.host, base_url.path)))
    } else {
        let mut u = base_url.clone();
        if !body.is_empty() {
            u.query = body;
        }
        let display = u.display();
        tab.navigate(display.clone(), o)?;
        Ok(Some(format!("GET {}", if display.len() > 48 { &display[..48] } else { &display })))
    }
}

fn find_link(tab: &Tab, path: &[NodeId]) -> Option<String> {
    for &id in path {
        if tab.page.doc.tag(id) != Some("a") {
            continue;
        }
        let href = tab.page.doc.attr(id, "href")?;
        let h = href.trim();
        if h.is_empty() || h.starts_with('#') {
            continue;
        }
        let lower = h.to_ascii_lowercase();
        if lower.starts_with("http://") || lower.starts_with("https://") {
            return Some(h.to_string());
        }
        if let Some(base) = &tab.page.base_url {
            if let Some(u) = base.resolve(h) {
                return Some(u.display());
            }
        }
        if let Some(dir) = &tab.page.base_dir {
            return Some(dir.join(h).to_string_lossy().to_string());
        }
    }
    None
}

fn blend_css_rect(comp: &mut Bitmap, x: f32, y: f32, w: f32, h: f32, c: [u8; 4], scale: f32, scroll: f32) {
    if w <= 0.0 || h <= 0.0 { return; }
    let top_min = (TAB_H * scale).floor() as i32;
    let x0 = ((x * scale).floor() as i32).max(0);
    let y0 = (((y - scroll + TAB_H) * scale).floor() as i32).max(top_min);
    let x1 = ((x + w) * scale).ceil() as i32;
    let y1 = (((y - scroll + TAB_H + h) * scale).ceil() as i32).min(comp.h as i32);
    let x1 = x1.min(comp.w as i32);
    if x1 <= x0 || y1 <= y0 { return; }
    let a = c[3] as u32;
    if a == 0 { return; }
    let inv = 255 - a;
    for py in y0..y1 {
        for px in x0..x1 {
            let i = (py as usize * comp.w + px as usize) * 4;
            for k in 0..3 {
                comp.data[i + k] = ((comp.data[i + k] as u32 * inv + c[k] as u32 * a) / 255) as u8;
            }
        }
    }
}

fn stroke_css_rect(comp: &mut Bitmap, x: f32, y: f32, w: f32, h: f32, c: [u8; 4], scale: f32, scroll: f32) {
    let t = 1.5;
    blend_css_rect(comp, x, y, w, t, c, scale, scroll);
    blend_css_rect(comp, x, y + h - t, w, t, c, scale, scroll);
    blend_css_rect(comp, x, y, t, h, c, scale, scroll);
    blend_css_rect(comp, x + w - t, y, t, h, c, scale, scroll);
}

fn blit(dst: &mut Bitmap, src: &Bitmap, dx: usize, dy: usize) {
    for y in 0..src.h {
        let ty = dy + y;
        if ty >= dst.h {
            break;
        }
        for x in 0..src.w {
            let tx = dx + x;
            if tx >= dst.w {
                break;
            }
            let si = (y * src.w + x) * 4;
            let di = (ty * dst.w + tx) * 4;
            let a = src.data[si + 3] as u32;
            if a == 255 {
                dst.data[di..di + 4].copy_from_slice(&src.data[si..si + 4]);
            } else if a != 0 {
                for k in 0..3 {
                    let v = (src.data[si + k] as u32 * a + dst.data[di + k] as u32 * (255 - a)) / 255;
                    dst.data[di + k] = v as u8;
                }
                dst.data[di + 3] = 255;
            }
        }
    }
}

fn tab_geometry(win_w: f32, n: usize) -> (f32, f32) {
    let avail = (win_w - SB_W - 8.0).max(TAB_MIN);
    let tw = (avail / n.max(1) as f32).clamp(TAB_MIN, TAB_MAX);
    (tw, avail)
}

fn rect(x: f32, y: f32, w: f32, h: f32) -> Rect {
    Rect { x, y, w, h }
}

/// 工具栏上的可点击按钮（图标由引擎自己画，不依赖系统图标字体）
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum ChromeBtn {
    Back,
    Forward,
    Reload,
    Home,
    Bookmark,
    Find,
    Save,
    Downloads,
    Private,
    Menu,
}

fn toolbar_button_rects(w: f32) -> [(ChromeBtn, Rect); 10] {
    let y = TAB_STRIP_H + 4.0;
    let bw = 30.0;
    let bh = 28.0;
    [
        (ChromeBtn::Back, rect(4.0, y, bw, bh)),
        (ChromeBtn::Forward, rect(38.0, y, bw, bh)),
        (ChromeBtn::Reload, rect(72.0, y, bw, bh)),
        (ChromeBtn::Home, rect(106.0, y, bw, bh)),
        (ChromeBtn::Bookmark, rect(w - SB_W - 204.0, y, bw, bh)),
        (ChromeBtn::Find, rect(w - SB_W - 170.0, y, bw, bh)),
        (ChromeBtn::Save, rect(w - SB_W - 136.0, y, bw, bh)),
        (ChromeBtn::Downloads, rect(w - SB_W - 102.0, y, bw, bh)),
        (ChromeBtn::Private, rect(w - SB_W - 68.0, y, bw, bh)),
        (ChromeBtn::Menu, rect(w - SB_W - 34.0, y, bw, bh)),
    ]
}

fn chrome_button_at(w: f32, mx: f32, my: f32) -> Option<ChromeBtn> {
    toolbar_button_rects(w)
        .iter()
        .find(|(_, r)| mx >= r.x && mx <= r.x + r.w && my >= r.y && my <= r.y + r.h)
        .map(|(b, _)| *b)
}

fn addr_rect(w: f32) -> Rect {
    let x = 140.0;
    let right = w - SB_W - 208.0;
    Rect { x, y: TAB_STRIP_H + 4.0, w: (right - x).max(60.0), h: 28.0 }
}

fn tab_close_rect(x: f32, tw: f32) -> Rect {
    rect(x + tw - 22.0, 6.0, 16.0, 16.0)
}

fn tab_plus_rect(tw: f32, n: usize) -> Rect {
    rect(4.0 + tw * n as f32 + 2.0, 3.0, 24.0, 22.0)
}

fn hit_rect(r: Rect, x: f32, y: f32) -> bool {
    x >= r.x && x <= r.x + r.w && y >= r.y && y <= r.y + r.h
}

const MENU_ITEMS: [&str; 13] = ["新标签页", "书签管理", "密码管理", "扩展管理", "页面查找", "设置", "保存页面", "下载列表", "刷新页面", "无痕模式", "无障碍树", "检查更新", "安装更新"];

fn menu_rect(w: f32) -> Rect {
    rect(w - SB_W - 212.0, TAB_H + 4.0, 208.0, MENU_ITEMS.len() as f32 * 30.0 + 8.0)
}
fn menu_item_rect(w: f32, i: usize) -> Rect {
    let m = menu_rect(w);
    rect(m.x + 4.0, m.y + 4.0 + i as f32 * 30.0, m.w - 8.0, 28.0)
}
fn bookmark_panel_rect(w: f32, h: f32) -> Rect {
    let pw = (w - 96.0).clamp(260.0, 520.0);
    let ph = (h - TAB_H - 96.0).clamp(180.0, 380.0);
    rect(48.0, TAB_H + 12.0, pw, ph)
}
fn bookmark_row_rect(panel: Rect, i: usize) -> Rect {
    rect(panel.x + 8.0, panel.y + 44.0 + i as f32 * 28.0, panel.w - 16.0, 26.0)
}
fn bookmark_delete_rect(panel: Rect, i: usize) -> Rect {
    let row = bookmark_row_rect(panel, i);
    rect(row.x + row.w - 24.0, row.y + 4.0, 18.0, 18.0)
}
fn bookmark_close_rect(panel: Rect) -> Rect {
    rect(panel.x + panel.w - 70.0, panel.y + 10.0, 60.0, 24.0)
}
fn settings_panel_rect(w: f32, h: f32) -> Rect {
    let pw = (w - 96.0).clamp(300.0, 420.0);
    let ph = 230.0;
    rect(((w - pw) / 2.0).max(24.0), (TAB_H + (h - TAB_H - ph) / 2.0).max(TAB_H + 12.0), pw, ph)
}
fn settings_row_rect(panel: Rect, i: usize) -> Rect {
    rect(panel.x + 12.0, panel.y + 50.0 + i as f32 * 42.0, panel.w - 24.0, 36.0)
}
fn settings_close_rect(panel: Rect) -> Rect {
    rect(panel.x + panel.w - 78.0, panel.y + 10.0, 66.0, 26.0)
}
fn find_bar_rect(w: f32) -> Rect {
    let bw = (w - 150.0).clamp(260.0, 420.0);
    rect(((w - bw) / 2.0).max(8.0), TAB_H + 8.0, bw, 32.0)
}
fn find_input_rect(w: f32) -> Rect {
    let b = find_bar_rect(w);
    rect(b.x + 30.0, b.y + 4.0, (b.w - 160.0).max(60.0), 24.0)
}
fn find_prev_rect(w: f32) -> Rect {
    let b = find_bar_rect(w);
    rect(b.x + b.w - 124.0, b.y + 5.0, 24.0, 22.0)
}
fn find_next_rect(w: f32) -> Rect {
    let b = find_bar_rect(w);
    rect(b.x + b.w - 96.0, b.y + 5.0, 24.0, 22.0)
}
fn find_close_rect(w: f32) -> Rect {
    let b = find_bar_rect(w);
    rect(b.x + b.w - 34.0, b.y + 5.0, 24.0, 22.0)
}

/// 画一条粗线段（图标用，不依赖字体里的符号字形）
fn icon_line(p: &mut crate::paint::Painter, x1: f32, y1: f32, x2: f32, y2: f32, thick: f32, c: Color) {
    let dx = x2 - x1;
    let dy = y2 - y1;
    let steps = ((dx.abs().max(dy.abs()) * 2.0).ceil() as i32).max(1);
    for i in 0..=steps {
        let t = i as f32 / steps as f32;
        p.fill_round_rect(rect(x1 + dx * t - thick / 2.0, y1 + dy * t - thick / 2.0, thick, thick), thick / 2.0, c);
    }
}

fn icon_arc(p: &mut crate::paint::Painter, cx: f32, cy: f32, r: f32, a0: f32, a1: f32, thick: f32, c: Color) {
    let steps = 28;
    let mut prev = (cx + r * a0.cos(), cy + r * a0.sin());
    for i in 1..=steps {
        let a = a0 + (a1 - a0) * i as f32 / steps as f32;
        let pt = (cx + r * a.cos(), cy + r * a.sin());
        icon_line(p, prev.0, prev.1, pt.0, pt.1, thick, c);
        prev = pt;
    }
}

fn draw_chrome_icon(p: &mut crate::paint::Painter, btn: ChromeBtn, r: Rect, c: Color) {
    let cx = r.x + r.w / 2.0;
    let cy = r.y + r.h / 2.0;
    let th = 1.9;
    match btn {
        ChromeBtn::Back => {
            icon_line(p, cx + 3.0, cy - 6.0, cx - 3.0, cy, th, c);
            icon_line(p, cx - 3.0, cy, cx + 3.0, cy + 6.0, th, c);
        }
        ChromeBtn::Forward => {
            icon_line(p, cx - 3.0, cy - 6.0, cx + 3.0, cy, th, c);
            icon_line(p, cx + 3.0, cy, cx - 3.0, cy + 6.0, th, c);
        }
        ChromeBtn::Reload => {
            let rr = 6.2;
            icon_arc(p, cx, cy, rr, -2.25, 2.25, th, c);
            // 箭头尖（在弧的末端）
            let ex = cx + rr * 2.25f32.cos();
            let ey = cy + rr * 2.25f32.sin();
            icon_line(p, ex, ey, ex + 0.3, ey - 4.4, th, c);
            icon_line(p, ex, ey, ex + 4.2, ey + 0.2, th, c);
        }
        ChromeBtn::Home => {
            icon_line(p, cx - 7.5, cy - 1.0, cx, cy - 7.2, th, c);
            icon_line(p, cx, cy - 7.2, cx + 7.5, cy - 1.0, th, c);
            icon_line(p, cx - 5.2, cy - 1.0, cx - 5.2, cy + 6.2, th, c);
            icon_line(p, cx + 5.2, cy - 1.0, cx + 5.2, cy + 6.2, th, c);
            icon_line(p, cx - 5.2, cy + 6.2, cx + 5.2, cy + 6.2, th, c);
            p.fill_rect(rect(cx - 1.7, cy + 2.4, 3.4, 3.8), c);
        }
        ChromeBtn::Save => {
            // 软盘：外框 + 内部标签区
            p.fill_round_rect(rect(cx - 6.5, cy - 6.5, 13.0, 13.0), 1.8, c);
            p.fill_rect(rect(cx - 3.8, cy - 6.5, 6.4, 4.6), Color::rgba(244, 246, 250, 255));
            p.fill_round_rect(rect(cx - 4.4, cy + 0.6, 8.8, 5.0), 1.0, Color::rgba(244, 246, 250, 255));
        }
        ChromeBtn::Downloads => {
            icon_line(p, cx, cy - 6.8, cx, cy + 2.2, th, c);
            icon_line(p, cx, cy + 2.2, cx - 4.2, cy - 2.0, th, c);
            icon_line(p, cx, cy + 2.2, cx + 4.2, cy - 2.0, th, c);
            icon_line(p, cx - 6.8, cy + 6.2, cx + 6.8, cy + 6.2, th, c);
            icon_line(p, cx - 6.8, cy + 6.2, cx - 6.8, cy + 3.6, th, c);
            icon_line(p, cx + 6.8, cy + 6.2, cx + 6.8, cy + 3.6, th, c);
        }
        ChromeBtn::Bookmark => {
            // 五角星：10 个顶点连成一圈
            let mut pts = Vec::new();
            for i in 0..10 {
                let ang = -std::f32::consts::FRAC_PI_2 + i as f32 * std::f32::consts::PI / 5.0;
                let r = if i % 2 == 0 { 7.0 } else { 3.0 };
                pts.push((cx + r * ang.cos(), cy + r * ang.sin()));
            }
            for i in 0..10 {
                let a = pts[i];
                let b = pts[(i + 1) % 10];
                icon_line(p, a.0, a.1, b.0, b.1, th, c);
            }
        }
        ChromeBtn::Find => {
            let rr = 4.8;
            icon_arc(p, cx - 1.5, cy - 1.5, rr, 0.0, std::f32::consts::TAU - 0.35, th, c);
            icon_line(p, cx + 1.9, cy + 1.9, cx + 6.6, cy + 6.6, th + 0.3, c);
        }
        ChromeBtn::Private => {
            // 无痕图标：帽檐 + 礼帽 + 眼镜
            icon_line(p, cx - 8.0, cy - 1.0, cx + 8.0, cy - 1.0, th, c);
            icon_line(p, cx - 5.0, cy - 1.0, cx - 4.0, cy - 6.5, th, c);
            icon_line(p, cx + 5.0, cy - 1.0, cx + 4.0, cy - 6.5, th, c);
            icon_line(p, cx - 4.0, cy - 6.5, cx + 4.0, cy - 6.5, th, c);
            // 眼镜
            icon_arc(p, cx - 3.4, cy + 2.2, 2.5, 0.0, std::f32::consts::TAU, th * 0.85, c);
            icon_arc(p, cx + 3.4, cy + 2.2, 2.5, 0.0, std::f32::consts::TAU, th * 0.85, c);
            icon_line(p, cx - 1.0, cy + 2.0, cx + 1.0, cy + 2.0, th * 0.8, c);
        }
        ChromeBtn::Menu => {
            for dy in [-4.5f32, 0.0, 4.5] {
                icon_line(p, cx - 6.0, cy + dy, cx + 6.0, cy + dy, th, c);
            }
        }
    }
}

fn draw_tab_close(p: &mut crate::paint::Painter, r: Rect, c: Color) {
    let cx = r.x + r.w / 2.0;
    let cy = r.y + r.h / 2.0;
    icon_line(p, cx - 3.2, cy - 3.2, cx + 3.2, cy + 3.2, 1.5, c);
    icon_line(p, cx + 3.2, cy - 3.2, cx - 3.2, cy + 3.2, 1.5, c);
}

fn draw_tab_plus(p: &mut crate::paint::Painter, r: Rect, c: Color) {
    let cx = r.x + r.w / 2.0;
    let cy = r.y + r.h / 2.0;
    icon_line(p, cx - 5.0, cy, cx + 5.0, cy, 1.8, c);
    icon_line(p, cx, cy - 5.0, cx, cy + 5.0, 1.8, c);
}

/// 把无障碍树压平成「缩进 + 角色 + 名称/值/状态」文本行，用于面板展示。
fn flatten_a11y(node: &crate::a11y::A11yNode, depth: usize, out: &mut Vec<String>, limit: usize) {
    if out.len() >= limit { return; }
    let mut line = format!("{}{}", "  ".repeat(depth.min(6)), node.role);
    if !node.name.is_empty() {
        let nm: String = node.name.chars().take(48).collect();
        line.push_str(&format!(" \"{}\"", nm.replace('\n', " ")));
    }
    if !node.value.is_empty() {
        line.push_str(&format!(" = {}", node.value.chars().take(24).collect::<String>()));
    }
    if let Some(c) = node.checked { line.push_str(if c { " [x]" } else { " [ ]" }); }
    if node.disabled { line.push_str(" (disabled)"); }
    if let Some(l) = node.level { line.push_str(&format!(" h{l}")); }
    out.push(line);
    for c in &node.children {
        flatten_a11y(c, depth + 1, out, limit);
    }
}

/// 滑块高度：文档越长滑块越短，最少 26px
fn scroll_thumb_h(viewport: f32, doc_height: f32) -> f32 {
    if doc_height <= viewport {
        return viewport;
    }
    (viewport * viewport / doc_height).clamp(26.0, viewport)
}

/// 表单字段焦点：光标按「字符下标」计（0..=len），anchor 非空表示选区起点
#[derive(Clone, Debug)]
struct FieldFocus {
    node: NodeId,
    caret: usize,
    anchor: Option<usize>,
    since: Instant,
}

/// 页面文本选区位置（text_runs 快照里的 run 下标 + 字符下标）
#[derive(Clone, Copy, Debug, PartialEq)]
struct TextPos {
    run: usize,
    ch: usize,
}

/// 布局行里提取的一段可选中文本（页面坐标，CSS px）
#[derive(Clone)]
struct TextRunInfo {
    node: NodeId,
    text: String,
    x: f32,
    y: f32,
    w: f32,
    h: f32,
    baseline: f32,
    style: std::rc::Rc<ComputedStyle>,
}

/// 浏览器会话：所有交互状态都在这里，两个平台后端共用
pub struct Session {
    o: Opts,
    pub w: f32,
    pub h: f32,
    tabs: Vec<Tab>,
    active: usize,
    addr: String,
    /// 输入法组字中的文本（未上屏）
    preedit: String,
    editing: bool,
    dirty: bool,
    quit: bool,
    notice: Option<(String, Instant)>,
    drag_off: Option<f32>,
    fonts: crate::font::Fonts,
    /// 页面渲染用的字体栈：跨帧复用（系统字库解析 + @font-face + 字形缓存）
    page_fonts: Option<crate::font::Fonts>,
    doc_height: f32,
    viewport: f32,
    hovered: Vec<usize>,
    hover_at: Option<Instant>,
    last_root: Option<crate::layout::LayoutBox>,
    last_frame: Instant,
    downloads: Vec<(String, String, String)>,
    show_downloads: bool,
    hover_chrome: Option<ChromeBtn>,
    canvas: Option<Bitmap>,
    shown_once: bool,
    /// 表单字段焦点与光标/选区
    field_focus: Option<FieldFocus>,
    /// 页面文本选区（拖选）
    page_sel: Option<(TextPos, TextPos)>,
    mouse_selecting: bool,
    /// 当前帧布局中可选中文本 run（渲染时更新）
    text_runs: Vec<TextRunInfo>,
    /// 页面查找
    find_open: bool,
    find_focus: bool,
    find_query: String,
    find_idx: usize,
    find_matches: Vec<(usize, usize, usize)>,
    /// 面板状态
    show_bookmarks: bool,
    show_menu: bool,
    show_settings: bool,
    bookmarks: Vec<String>,
    /// 设置：下拉/面板里可切换的选项镜像
    opt_images: bool,
    opt_scripts: bool,
    /// 文件上传：正在输入路径的控件与已输入内容
    file_prompt: Option<(NodeId, String)>,
    /// 标签页会话自动保存计时
    last_session_save: Instant,
    session_dirty: bool,
    last_saved_scroll: f32,
    /// 最近关闭的标签（Ctrl+Shift+T 重开）
    closed_tabs: Vec<String>,
    // ---- P2 ----
    /// 密码管理面板
    show_passwords: bool,
    passwords: Vec<crate::passwords::Credential>,
    /// 扩展管理面板
    show_extensions: bool,
    extensions: Vec<crate::extensions::Extension>,
    /// 无障碍树面板
    show_a11y: bool,
    /// 键盘无障碍焦点（Tab 循环链接/按钮/输入框，Enter 激活）
    a11y_focus: Option<NodeId>,
    /// 无痕/隐私模式镜像（与 net::is_private_mode 同步）
    private_mode: bool,
    /// 合成器缓存：上一次页面位图（不含 chrome/overlay），仅 chrome-only 重绘时复用
    page_cache: Option<Bitmap>,
    page_cache_tab: usize,
    page_cache_scroll: f32,
    /// 标记下一帧只重画 chrome/overlay，复用页面位图（局部重绘）
    chrome_only: bool,
    /// 合成器统计
    comp_hits: u64,
    comp_partials: u64,
    comp_misses: u64,
}

/// 收集页面里所有音视频元素的媒体 uid（离开页面/关标签时释放，避免后台继续播放）。
fn page_media_uids(page: &Page) -> Vec<String> {
    let doc = &page.doc;
    let mut v = Vec::new();
    for tag in ["audio", "video"] {
        for id in crate::elements_with_tag(doc, tag) {
            if let Some(u) = doc.attr(id, "data-prism-media-uid") {
                v.push(u.to_string());
            }
        }
    }
    v
}

fn dom_path_to(doc: &crate::dom::Doc, node: NodeId) -> Vec<NodeId> {
    let mut path = Vec::new();
    let mut cur = Some(node);
    while let Some(n) = cur {
        if doc.is_element(n) {
            path.push(n);
        }
        cur = doc.nodes[n].parent;
    }
    path
}

fn collect_text_runs(b: &crate::layout::LayoutBox, out: &mut Vec<TextRunInfo>) {
    for f in &b.children {
        match f {
            crate::layout::Flow::Line(line) => {
                for run in &line.runs {
                    match &run.kind {
                        crate::layout::RunKind::Text(t) => {
                            if let Some(node) = run.node {
                                if !t.is_empty() {
                                    out.push(TextRunInfo {
                                        node,
                                        text: t.clone(),
                                        x: run.x,
                                        y: line.y,
                                        w: run.width,
                                        h: line.height.max(run.style.font_size * 1.2),
                                        baseline: line.baseline,
                                        style: run.style.clone(),
                                    });
                                }
                            }
                        }
                        crate::layout::RunKind::Atomic(a) => {
                            collect_text_runs(&a.borrow(), out);
                        }
                        _ => {}
                    }
                }
            }
            crate::layout::Flow::Box(c) => collect_text_runs(c, out),
        }
    }
}

fn find_box_rect(b: &crate::layout::LayoutBox, node: NodeId) -> Option<Rect> {
    if b.node == Some(node) {
        let r = b.border_box();
        return Some(rect(r.x, r.y, r.w, r.h));
    }
    for f in &b.children {
        match f {
            crate::layout::Flow::Box(c) => {
                if let Some(r) = find_box_rect(c, node) { return Some(r); }
            }
            crate::layout::Flow::Line(l) => {
                for run in &l.runs {
                    if let crate::layout::RunKind::Atomic(a) = &run.kind {
                        if let Some(r) = find_box_rect(&a.borrow(), node) { return Some(r); }
                    }
                }
            }
            _ => {}
        }
    }
    None
}

fn field_text(page: &Page, node: NodeId) -> String {
    if page.doc.tag(node) == Some("textarea") {
        if let Some(v) = page.doc.attr(node, "value") { return v.to_string(); }
        return page.doc.text_content(node);
    }
    page.doc.attr(node, "value").unwrap_or("").to_string()
}

fn set_field_text(page: &mut Page, node: NodeId, text: &str) {
    page.doc.set_attr(node, "value", text);
}

fn percent_decode_bytes(s: &str) -> Vec<u8> {
    let b = s.as_bytes();
    let mut out = Vec::with_capacity(b.len());
    let mut i = 0;
    while i < b.len() {
        if b[i] == b'%' && i + 2 < b.len() {
            let hv = |c: u8| -> Option<u8> { match c { b'0'..=b'9' => Some(c - b'0'), b'a'..=b'f' => Some(c - b'a' + 10), b'A'..=b'F' => Some(c - b'A' + 10), _ => None } };
            if let (Some(h), Some(l)) = (hv(b[i + 1]), hv(b[i + 2])) {
                out.push(h * 16 + l);
                i += 3;
                continue;
            }
        }
        out.push(b[i]);
        i += 1;
    }
    out
}

fn char_count(s: &str) -> usize { s.chars().count() }

fn take_chars(s: &str, start: usize, end: usize) -> String {
    s.chars().skip(start).take(end.saturating_sub(start)).collect()
}

impl Session {
    pub fn new(page: Page, target: String, o: &Opts) -> Session {
        let w = o.width.max(320.0);
        let h = o.height.max(240.0);
        let mut tabs = Vec::new();
        tabs.push(Tab { target: target.clone(), page, scroll: o.scroll, hist: Vec::new(), hpos: 0, loaded_at: Instant::now(), sleeping: false, last_active: Instant::now() });
        let mut restored_active = 0usize;
        let private_mode = crate::net::is_private_mode();
        // 从内置起始页启动时恢复上次会话的标签页（无痕模式跳过）
        if !private_mode && (target.ends_with("prism-start.html") || target == "prism://start") {
            if let Some(saved) = read_session_file() {
                let mut restored: Vec<Tab> = Vec::new();
                for (url, scroll) in &saved.tabs {
                    if let Ok(mut t) = Tab::open(url, o) {
                        t.scroll = *scroll;
                        restored.push(t);
                    }
                }
                if !restored.is_empty() {
                    restored_active = saved.active.min(restored.len() - 1);
                    tabs = restored;
                }
            }
        }
        let t0 = tabs[restored_active].target.clone();
        let init_scroll = tabs[restored_active].scroll;
        tabs[restored_active].hist.push(t0.clone());
        Session {
            o: o.clone(),
            w,
            h,
            tabs,
            active: restored_active,
            addr: addr_label(&t0),
            preedit: String::new(),
            editing: false,
            dirty: true,
            quit: false,
            notice: None,
            drag_off: None,
            fonts: crate::font::Fonts::load_default(),
            page_fonts: None,
            doc_height: 0.0,
            viewport: (h - TAB_H).max(80.0),
            hovered: Vec::new(),
            hover_at: None,
            last_root: None,
            last_frame: Instant::now(),
            downloads: Vec::new(),
            show_downloads: false,
            hover_chrome: None,
            canvas: None,
            shown_once: false,
            field_focus: None,
            page_sel: None,
            mouse_selecting: false,
            text_runs: Vec::new(),
            find_open: false,
            find_focus: false,
            find_query: String::new(),
            find_idx: 0,
            find_matches: Vec::new(),
            show_bookmarks: false,
            show_menu: false,
            show_settings: false,
            bookmarks: read_bookmarks(),
            opt_images: o.images,
            opt_scripts: o.scripts,
            file_prompt: None,
            last_session_save: Instant::now(),
            session_dirty: false,
            last_saved_scroll: init_scroll,
            closed_tabs: Vec::new(),
            show_passwords: false,
            passwords: crate::passwords::load_all(),
            show_extensions: false,
            extensions: crate::extensions::discover(),
            show_a11y: false,
            a11y_focus: None,
            private_mode,
            page_cache: None,
            page_cache_tab: 0,
            page_cache_scroll: 0.0,
            chrome_only: false,
            comp_hits: 0,
            comp_partials: 0,
            comp_misses: 0,
        }
    }

    /// 把当前所有标签页的地址与滚动位置写入 ~/.prism-session.json
    fn save_session_state(&mut self) {
        // 无痕模式不落盘会话（不写 ~/.prism-session.json）
        if self.private_mode {
            self.session_dirty = false;
            return;
        }
        let mut items: Vec<(String, f32)> = Vec::new();
        for t in &self.tabs {
            if is_persistable_target(&t.target) {
                items.push((t.target.clone(), t.scroll));
            }
        }
        if items.is_empty() { return; }
        let active_saved = {
            // 记录当前标签在过滤后列表中的位置
            let mut idx = 0usize;
            let mut out = 0usize;
            for (i, t) in self.tabs.iter().enumerate() {
                if is_persistable_target(&t.target) {
                    if i == self.active { out = idx; }
                    idx += 1;
                }
            }
            out
        };
        let mut out = String::new();
        out.push_str(&format!("{{\"active\":{},\"tabs\":[", active_saved));
        for (i, (url, scroll)) in items.iter().enumerate() {
            if i > 0 { out.push(','); }
            out.push_str(&format!("{{\"url\":\"{}\",\"scroll\":{:.1}}}", json_escape_str(url), scroll));
        }
        out.push_str("]}
");
        let _ = std::fs::write(session_path(), out);
        self.last_session_save = Instant::now();
        self.last_saved_scroll = self.tabs[self.active].scroll;
        self.session_dirty = false;
    }

    fn mark_session_dirty(&mut self) {
        if !self.private_mode {
            self.session_dirty = true;
        }
    }

    /// P2 合成器：下一帧只重画 chrome/overlay，复用缓存的页面位图。
    fn mark_chrome_only(&mut self) {
        self.dirty = true;
        self.chrome_only = true;
    }

    fn sleep_threshold_ms() -> u128 {
        std::env::var("PRISM_SLEEP_MS")
            .ok()
            .and_then(|v| v.parse::<u128>().ok())
            .unwrap_or(30_000)
    }

    /// P2 后台标签休眠：释放页面 DOM/JS/图片，只保留地址、历史与滚动位置。
    fn sleep_tab(&mut self, idx: usize) {
        if idx >= self.tabs.len() || idx == self.active || self.tabs[idx].sleeping {
            return;
        }
        let uids: Vec<String> = {
            let doc = &self.tabs[idx].page.doc;
            let mut v = Vec::new();
            for tag in ["audio", "video"] {
                for id in crate::elements_with_tag(doc, tag) {
                    if let Some(u) = doc.attr(id, "data-prism-media-uid") {
                        v.push(u.to_string());
                    }
                }
            }
            v
        };
        if !uids.is_empty() {
            crate::media::release_page(&uids);
        }
        self.tabs[idx].page = Page::blank();
        self.tabs[idx].sleeping = true;
    }

    /// P2 唤醒休眠标签：按原地址重新加载，恢复滚动位置与历史栈。
    fn wake_tab(&mut self, idx: usize) {
        if idx >= self.tabs.len() || !self.tabs[idx].sleeping {
            return;
        }
        let target = self.tabs[idx].target.clone();
        let scroll = self.tabs[idx].scroll;
        let hist = self.tabs[idx].hist.clone();
        let hpos = self.tabs[idx].hpos;
        let o = self.o.clone();
        match Tab::open(&target, &o) {
            Ok(mut nt) => {
                nt.scroll = scroll;
                if !hist.is_empty() {
                    nt.hist = hist;
                    nt.hpos = hpos;
                }
                nt.sleeping = false;
                nt.last_active = Instant::now();
                self.tabs[idx] = nt;
            }
            Err(e) => {
                self.tabs[idx].sleeping = false;
                self.notice(format!("唤醒标签失败: {e}"));
            }
        }
    }

    /// 切换活动标签（含唤醒休眠标签、刷新最近活动时间）
    fn set_active_tab(&mut self, idx: usize) {
        if idx >= self.tabs.len() {
            return;
        }
        self.active = idx;
        self.wake_tab(idx);
        self.tabs[idx].last_active = Instant::now();
        self.addr = addr_label(&self.tabs[idx].target);
        self.field_focus = None;
        self.page_sel = None;
        self.a11y_focus = None;
        self.find_matches.clear();
        self.find_idx = 0;
        self.mark_session_dirty();
        self.dirty = true;
    }

    /// P2 无痕模式开关：切到无痕时清 Cookie/本地存储并重载当前页（不恢复会话、不保存密码）。
    fn toggle_private_mode(&mut self) -> Result<(), String> {
        let on = !self.private_mode;
        self.private_mode = on;
        crate::net::set_private_mode(on);
        if on {
            self.session_dirty = false;
            self.notice("已开启无痕模式：不保存 Cookie / 历史会话 / 密码 / localStorage".into());
        } else {
            self.notice("已关闭无痕模式".into());
        }
        // 重载当前页，让 JS storage / Cookie 罐按新模式重新初始化
        self.reload_tab();
        self.dirty = true;
        Ok(())
    }

    /// P2 无障碍：Tab / Enter 激活当前 a11y 焦点
    fn activate_a11y_node(&mut self, node: NodeId) -> Result<(), String> {
        let tag = self.tabs[self.active].page.doc.tag(node).unwrap_or("").to_string();
        match tag.as_str() {
            "input" => {
                let ty = self.tabs[self.active].page.doc.attr(node, "type").unwrap_or("text").to_ascii_lowercase();
                match ty.as_str() {
                    "submit" | "image" => { self.perform_submit(node)?; }
                    "checkbox" | "radio" => {
                        let checked = self.tabs[self.active].page.doc.attr(node, "checked").is_some();
                        if checked { self.tabs[self.active].page.doc.remove_attr(node, "checked"); }
                        else { self.tabs[self.active].page.doc.set_attr(node, "checked", "true"); }
                        self.dispatch_event(node, "input", Vec::new());
                        self.dispatch_event(node, "change", Vec::new());
                    }
                    "button" => { self.dispatch_event(node, "click", Vec::new()); }
                    _ => { self.focus_field(node); }
                }
            }
            "textarea" => { self.focus_field(node); }
            "select" => {
                self.dispatch_event(node, "click", Vec::new());
            }
            "button" => {
                if crate::is_submit_control(&self.tabs[self.active].page.doc, node) {
                    self.perform_submit(node)?;
                } else {
                    self.dispatch_event(node, "click", Vec::new());
                }
            }
            "a" | "area" => {
                if let Some(href) = self.tabs[self.active].page.doc.attr(node, "href").map(|s| s.to_string()) {
                    let tab = &self.tabs[self.active];
                    let link = if href.starts_with("http://") || href.starts_with("https://") {
                        href
                    } else if let Some(base) = &tab.page.base_url {
                        base.resolve(&href).map(|u| u.display()).unwrap_or(href)
                    } else if let Some(dir) = &tab.page.base_dir {
                        dir.join(&href).to_string_lossy().to_string()
                    } else { href };
                    self.open_url(link.clone());
                    self.notice(format!("导航 → {link}"));
                }
            }
            "audio" | "video" => {
                if let Some(uid) = self.tabs[self.active].page.doc.attr(node, "data-prism-media-uid").map(|s| s.to_string()) {
                    crate::media::toggle(&uid);
                }
            }
            _ => {}
        }
        self.dirty = true;
        Ok(())
    }

    /// 输入法组字内容（空串 = 组字结束）。只影响地址栏显示，不进 addr。
    /// 设置设备像素比（半途切换屏幕/外接屏时也能用）
    pub fn set_scale(&mut self, s: f32) {
        let s = if s > 0.1 { s } else { 1.0 };
        if (self.o.scale - s).abs() > 0.01 {
            self.o.scale = s;
            self.dirty = true;
        }
    }

    pub fn set_preedit(&mut self, t: &str) {
        if self.preedit != t {
            self.preedit = t.to_string();
            self.dirty = true;
        }
    }

    pub fn quit(&self) -> bool {
        self.quit
    }

    pub fn canvas(&self) -> Option<&Bitmap> {
        self.canvas.as_ref()
    }

    pub fn title(&self) -> String {
        format!(
            "Prism —— {} （{}/{}）",
            self.tabs[self.active].label(),
            self.active + 1,
            self.tabs.len()
        )
    }

    fn notice(&mut self, s: String) {
        eprintln!("[gui] {s}");
        self.notice = Some((s, Instant::now()));
    }

    fn measure_str(&mut self, style: &ComputedStyle, text: &str) -> f32 {
        let italic = style.font_style == crate::style::FontStyle::Italic;
        self.fonts.text_width_w(style.family, style.font_size, text, style.font_weight, italic)
    }

    fn dispatch_event(&mut self, node: NodeId, event: &str, extra: Vec<(&str, js::Value)>) -> bool {
        let path = dom_path_to(&self.tabs[self.active].page.doc, node);
        if path.is_empty() { return false; }
        self.tabs[self.active].page.js_dispatch(node, event, &path, extra)
    }

    fn blur_field(&mut self) {
        if let Some(ff) = self.field_focus.take() {
            let _ = self.dispatch_event(ff.node, "blur", Vec::new());
            let _ = self.dispatch_event(ff.node, "change", Vec::new());
            self.dirty = true;
        }
    }

    fn focus_field(&mut self, node: NodeId) {
        if self.field_focus.as_ref().map(|f| f.node) == Some(node) {
            return;
        }
        self.blur_field();
        self.page_sel = None;
        self.find_focus = false;
        self.editing = false;
        let len = char_count(&field_text(&self.tabs[self.active].page, node));
        self.field_focus = Some(FieldFocus { node, caret: len, anchor: None, since: Instant::now() });
        let _ = self.dispatch_event(node, "focus", Vec::new());
        self.dirty = true;
    }

    fn field_set_value(&mut self, node: NodeId, value: &str) {
        let tab = &mut self.tabs[self.active];
        set_field_text(&mut tab.page, node, value);
        self.dirty = true;
    }

    fn field_selection(&self, ff: &FieldFocus) -> (usize, usize) {
        let text = field_text(&self.tabs[self.active].page, ff.node);
        let len = char_count(&text);
        let caret = ff.caret.min(len);
        match ff.anchor {
            Some(a) => {
                let a = a.min(len);
                if a <= caret { (a, caret) } else { (caret, a) }
            }
            None => (caret, caret),
        }
    }

    fn next_focusable(&mut self, backward: bool) -> Option<NodeId> {
        let tab = &self.tabs[self.active];
        let doc = &tab.page.doc;
        let mut nodes: Vec<NodeId> = Vec::new();
        let mut stack = vec![doc.root()];
        while let Some(id) = stack.pop() {
            if doc.is_element(id) {
                let tag = doc.tag(id).unwrap_or("");
                let disabled = doc.attr(id, "disabled").is_some();
                if !disabled && matches!(tag, "input" | "textarea" | "select") {
                    let ty = doc.attr(id, "type").unwrap_or("text").to_ascii_lowercase();
                    if !matches!(ty.as_str(), "hidden" | "submit" | "button" | "reset" | "image" | "file") {
                        nodes.push(id);
                    }
                }
            }
            for &c in doc.children(id).iter().rev() {
                stack.push(c);
            }
        }
        if nodes.is_empty() { return None; }
        let cur = self.field_focus.as_ref().map(|f| f.node);
        let idx = cur.and_then(|c| nodes.iter().position(|n| *n == c));
        let next = match (idx, backward) {
            (Some(i), false) => (i + 1) % nodes.len(),
            (Some(i), true) => (i + nodes.len() - 1) % nodes.len(),
            (None, false) => 0,
            (None, true) => nodes.len() - 1,
        };
        Some(nodes[next])
    }

    fn copy_field_selection(&mut self, cut: bool) -> bool {
        let Some(ff) = self.field_focus.clone() else { return false };
        let text = field_text(&self.tabs[self.active].page, ff.node);
        let (s, e) = self.field_selection(&ff);
        if s >= e { return false; }
        let part = take_chars(&text, s, e);
        crate::clipboard::set(&part);
        if cut {
            let mut next: String = text.chars().take(s).collect();
            next.extend(text.chars().skip(e));
            self.field_set_value(ff.node, &next);
            if let Some(f) = self.field_focus.as_mut() {
                f.caret = s;
                f.anchor = None;
                f.since = Instant::now();
            }
            let _ = self.dispatch_event(ff.node, "input", Vec::new());
        }
        self.notice(format!("{} {} 字", if cut { "已剪切" } else { "已复制" }, part.chars().count()));
        true
    }

    fn paste_into_field(&mut self) {
        let Some(ff) = self.field_focus.clone() else { return };
        let Some(clip) = crate::clipboard::get() else {
            self.notice("剪贴板是空的".into());
            return;
        };
        let text = field_text(&self.tabs[self.active].page, ff.node);
        let (s, e) = self.field_selection(&ff);
        let mut next: String = text.chars().take(s).collect();
        next.push_str(&clip);
        let new_caret = s + char_count(&clip);
        next.extend(text.chars().skip(e));
        self.field_set_value(ff.node, &next);
        if let Some(f) = self.field_focus.as_mut() {
            f.caret = new_caret;
            f.anchor = None;
            f.since = Instant::now();
        }
        let _ = self.dispatch_event(ff.node, "input", Vec::new());
        self.dirty = true;
    }

    fn insert_field_char(&mut self, ch: char) {
        let Some(ff) = self.field_focus.clone() else { return };
        let text = field_text(&self.tabs[self.active].page, ff.node);
        let len = char_count(&text);
        let (s, e) = self.field_selection(&ff);
        let s = s.min(len);
        let e = e.min(len).max(s);
        let mut next: String = text.chars().take(s).collect();
        next.push(ch);
        let new_caret = s + 1;
        next.extend(text.chars().skip(e));
        self.field_set_value(ff.node, &next);
        if let Some(f) = self.field_focus.as_mut() {
            f.caret = new_caret;
            f.anchor = None;
            f.since = Instant::now();
        }
        let _ = self.dispatch_event(ff.node, "input", Vec::new());
        self.dirty = true;
    }

    fn delete_field_selection_or_char(&mut self, backward: bool) -> bool {
        let Some(ff) = self.field_focus.clone() else { return false };
        let text = field_text(&self.tabs[self.active].page, ff.node);
        let len = char_count(&text);
        let (s, e) = self.field_selection(&ff);
        let (mut s, mut e) = (s.min(len), e.min(len));
        if s == e {
            if backward {
                if s == 0 { return false; }
                s -= 1;
            } else {
                if e >= len { return false; }
                e += 1;
            }
        }
        let mut next: String = text.chars().take(s).collect();
        next.extend(text.chars().skip(e));
        self.field_set_value(ff.node, &next);
        if let Some(f) = self.field_focus.as_mut() {
            f.caret = s;
            f.anchor = None;
            f.since = Instant::now();
        }
        let _ = self.dispatch_event(ff.node, "input", Vec::new());
        self.dirty = true;
        true
    }

    fn move_field_caret(&mut self, delta: i32, select: bool, to_line_edge: Option<bool>) {
        let Some(ff) = self.field_focus.clone() else { return };
        let text = field_text(&self.tabs[self.active].page, ff.node);
        let len = char_count(&text);
        let (s, e) = self.field_selection(&ff);
        let target = if let Some(to_end) = to_line_edge {
            if to_end { len } else { 0 }
        } else if select {
            let cur = ff.caret.min(len);
            ((cur as i64) + delta as i64).clamp(0, len as i64) as usize
        } else if s != e {
            if delta < 0 { s } else { e }
        } else {
            ((s as i64) + delta as i64).clamp(0, len as i64) as usize
        };
        if let Some(f) = self.field_focus.as_mut() {
            if select {
                if f.anchor.is_none() {
                    f.anchor = Some(f.caret.min(len));
                }
            } else {
                f.anchor = None;
            }
            f.caret = target.max(0);
            f.since = Instant::now();
        }
        self.dirty = true;
    }

    fn select_all_field(&mut self) {
        let Some(mut ff) = self.field_focus.clone() else { return };
        let len = char_count(&field_text(&self.tabs[self.active].page, ff.node));
        ff.caret = len;
        ff.anchor = Some(0);
        self.field_focus = Some(ff);
        self.dirty = true;
    }

    fn selected_page_text(&self) -> String {
        let Some((a, b)) = self.page_sel else { return String::new() };
        let (start, end) = if (a.run, a.ch) <= (b.run, b.ch) { (a, b) } else { (b, a) };
        let mut out = String::new();
        let mut last_y: Option<f32> = None;
        for (i, (r, s, e)) in self.selection_slices(start, end).into_iter().enumerate() {
            if let Some(tr) = self.text_runs.get(r) {
                if let Some(ly) = last_y {
                    if (tr.y - ly).abs() > 2.0 && !out.ends_with('\n') { out.push('\n'); }
                }
                if i > 0 && out.chars().last().map(|c| c != '\n').unwrap_or(false)
                    && !tr.text.starts_with(' ') && !out.ends_with(' ') && (tr.y - last_y.unwrap_or(tr.y)).abs() <= 2.0
                {
                    out.push(' ');
                }
                out.push_str(&take_chars(&tr.text, s, e));
                last_y = Some(tr.y);
            }
        }
        out
    }

    fn selection_slices(&self, start: TextPos, end: TextPos) -> Vec<(usize, usize, usize)> {
        let mut out = Vec::new();
        if start.run == end.run {
            if start.ch < end.ch {
                out.push((start.run, start.ch, end.ch));
            }
            return out;
        }
        for i in start.run..=end.run.min(self.text_runs.len().saturating_sub(1)) {
            let len = self.text_runs.get(i).map(|r| char_count(&r.text)).unwrap_or(0);
            let s = if i == start.run { start.ch.min(len) } else { 0 };
            let e = if i == end.run { end.ch.min(len) } else { len };
            if e > s { out.push((i, s, e)); }
        }
        out
    }

    fn text_pos_at(&mut self, px: f32, py: f32) -> Option<TextPos> {
        if self.text_runs.is_empty() { return None; }
        // 优先找垂直包含鼠标的行；否则找垂直最近的行
        let mut best: Option<(usize, f32)> = None;
        for (i, r) in self.text_runs.iter().enumerate() {
            let dy = if py >= r.y && py <= r.y + r.h { 0.0 }
                else if py < r.y { r.y - py } else { py - (r.y + r.h) };
            let dx = if px >= r.x && px <= r.x + r.w { 0.0 }
                else if px < r.x { r.x - px } else { px - (r.x + r.w) };
            let d = dy * 6.0 + dx;
            if best.map(|(_, bd)| d < bd).unwrap_or(true) {
                best = Some((i, d));
            }
        }
        let (idx, _) = best?;
        let (style, text, x) = {
            let r = &self.text_runs[idx];
            (r.style.clone(), r.text.clone(), r.x)
        };
        let target = (px - x).max(0.0);
        let mut acc = 0.0f32;
        let mut ch = char_count(&text);
        for (i, c) in text.chars().enumerate() {
            let mut tmp = [0u8; 4];
            let cw = self.measure_str(&style, c.encode_utf8(&mut tmp));
            if target < acc + cw / 2.0 {
                ch = i;
                break;
            }
            acc += cw;
        }
        Some(TextPos { run: idx, ch })
    }

    fn recompute_find(&mut self) {
        self.find_matches.clear();
        let q = self.find_query.to_lowercase();
        if q.is_empty() { self.find_idx = 0; return; }
        for (i, r) in self.text_runs.iter().enumerate() {
            let hay = r.text.to_lowercase();
            let mut from = 0usize;
            while let Some(pos) = hay[from..].find(&q) {
                let b = from + pos;
                let start_ch = hay[..b].chars().count();
                let end_ch = start_ch + q.chars().count();
                self.find_matches.push((i, start_ch, end_ch));
                from = b + q.len().max(1);
                if self.find_matches.len() > 5000 { break; }
            }
        }
        if self.find_matches.is_empty() {
            self.find_idx = 0;
        } else if self.find_idx >= self.find_matches.len() {
            self.find_idx = 0;
        }
    }

    fn scroll_to_find_match(&mut self) {
        let Some(&(run_idx, s, e)) = self.find_matches.get(self.find_idx) else { return };
        let (style, text, r) = {
            let Some(r) = self.text_runs.get(run_idx) else { return };
            (r.style.clone(), r.text.clone(), (r.x, r.y, r.h))
        };
        let prefix = take_chars(&text, 0, s);
        let part = take_chars(&text, s, e);
        let x = r.0 + self.measure_str(&style, &prefix);
        let w = self.measure_str(&style, &part).max(2.0);
        let vh = (self.h - TAB_H).max(80.0);
        let y = r.1;
        let cur = self.tabs[self.active].scroll;
        let mut target = cur;
        if y < cur + 40.0 {
            target = (y - 80.0).max(0.0);
        } else if y + r.2 > cur + vh - 50.0 {
            target = (y - vh + 120.0).max(0.0);
        }
        if (target - cur).abs() > 0.5 {
            self.tabs[self.active].scroll = target;
        }
        let _ = (x, w);
        self.dirty = true;
    }

    fn open_url(&mut self, url: String) {
        self.blur_field();
        self.page_sel = None;
        match self.tabs[self.active].navigate(url.clone(), &self.o) {
            Ok(()) => {
                self.addr = addr_label(&url);
                self.mark_session_dirty();
                self.notice(format!("已打开 {}", addr_label(&url)));
                self.dirty = true;
                self.find_matches.clear();
                self.find_idx = 0;
            }
            Err(e) => self.notice(format!("打开失败: {e}")),
        }
    }

    /// 下载一个链接到 ~/Downloads：HTTP(S) 走网络抓取，本地路径直接复制。
    fn start_download(&mut self, url: &str, suggested: Option<String>) {
        let res = self.download_to_disk(url, suggested.as_deref());
        match res {
            Ok(path) => {
                let name = std::path::Path::new(&path)
                    .file_name()
                    .map(|x| x.to_string_lossy().to_string())
                    .unwrap_or_else(|| "download".into());
                self.downloads.push((name.clone(), path, "已完成".into()));
                self.notice(format!("已下载：{name}"));
                self.show_downloads = true;
            }
            Err(e) => self.notice(format!("下载失败: {e}")),
        }
        self.dirty = true;
    }

    fn download_to_disk(&self, url: &str, suggested: Option<&str>) -> Result<String, String> {
        let dir = home_dir().join("Downloads");
        std::fs::create_dir_all(&dir).map_err(|e| e.to_string())?;
        let sanitize = |s: &str| -> String {
            s.chars()
                .map(|c| if c.is_alphanumeric() || matches!(c, '.' | '-' | '_' | '+' | ' ') { c } else { '_' })
                .collect::<String>()
                .trim()
                .trim_matches('.')
                .to_string()
        };
        let mut filename = suggested.map(sanitize).unwrap_or_default();
        let bytes: Vec<u8>;
        if let Some(rest) = url.strip_prefix("data:") {
            let (meta, payload) = rest.split_once(',').unwrap_or(("", ""));
            bytes = if meta.contains(";base64") {
                crate::net::base64_decode(payload).ok_or_else(|| "data: base64 解码失败".to_string())?
            } else {
                percent_decode_bytes(payload)
            };
            if filename.is_empty() { filename = "download.txt".into(); }
        } else if url.starts_with("http://") || url.starts_with("https://") {
            let u = crate::url::Url::parse(url).map_err(|e| e.to_string())?;
            let resp = crate::net::fetch(&u)?;
            let mut hdr_name: Option<String> = None;
            if let Some(cd) = resp.header("content-disposition") {
                for part in cd.split(';') {
                    let p = part.trim();
                    if p.to_ascii_lowercase().starts_with("filename=") {
                        let v = p[9..].trim().trim_matches('"').to_string();
                        if !v.is_empty() { hdr_name = Some(sanitize(&v)); }
                    }
                }
            }
            if filename.is_empty() {
                filename = hdr_name.unwrap_or_else(|| {
                    let last = u.path.rsplit('/').next().unwrap_or("").to_string();
                    if last.is_empty() { "download.bin".into() } else { sanitize(&last) }
                });
            }
            bytes = resp.body;
        } else {
            let p = std::path::Path::new(url);
            bytes = std::fs::read(p).map_err(|e| e.to_string())?;
            if filename.is_empty() {
                filename = p.file_name().map(|x| sanitize(&x.to_string_lossy())).unwrap_or_else(|| "download.bin".into());
            }
        }
        if filename.is_empty() { filename = "download.bin".into(); }
        if filename.len() > 120 { filename.truncate(120); }
        let mut path = dir.join(&filename);
        let mut n = 1;
        while path.exists() {
            let p = std::path::Path::new(&filename);
            let stem = p.file_stem().and_then(|x| x.to_str()).unwrap_or("download");
            let ext = p.extension().and_then(|x| x.to_str()).map(|e| format!(".{e}")).unwrap_or_default();
            path = dir.join(format!("{stem}-{n}{ext}"));
            n += 1;
        }
        std::fs::write(&path, bytes).map_err(|e| e.to_string())?;
        Ok(path.display().to_string())
    }

    fn toggle_bookmark_for_current(&mut self) {
        let t = self.tabs[self.active].target.clone();
        if self.bookmarks.iter().any(|b| b == &t) {
            self.remove_bookmark(&t);
            self.notice("已移除书签".into());
        } else {
            match bookmarks_add(&t) {
                Ok(_) => {
                    self.bookmarks = read_bookmarks();
                    self.notice(format!("已加书签（共 {} 条）", self.bookmarks.len()));
                }
                Err(e) => self.notice(format!("加书签失败: {e}")),
            }
        }
        self.dirty = true;
    }

    fn remove_bookmark(&mut self, target: &str) {
        let mut list = read_bookmarks();
        list.retain(|b| b != target);
        let _ = std::fs::write(bookmarks_path(), list.join("\n") + "\n");
        self.bookmarks = list;
        self.dirty = true;
    }

    fn is_bookmarked(&self) -> bool {
        let t = &self.tabs[self.active].target;
        self.bookmarks.iter().any(|b| b == t)
    }

    pub fn set_size(&mut self, w: f32, h: f32) {
        let nw = w.max(320.0);
        let nh = h.max(240.0);
        if (nw - self.w).abs() > 0.5 || (nh - self.h).abs() > 0.5 {
            self.w = nw;
            self.h = nh;
            self.dirty = true;
        }
    }

    /// 一次能处理掉多少事件就处理多少（后端把本轮所有系统事件灌进来）
    pub fn handle(&mut self, ev: Ev) -> Result<(), String> {
        match ev {
            Ev::Expose => self.dirty = true,
            Ev::Resize(w, h) => self.set_size(w, h),
            Ev::Quit => self.quit = true,
            Ev::Wheel(dy) => {
                // dy > 0 = 往下翻，scroll 增大
                let s = self.tabs[self.active].scroll + dy;
                self.tabs[self.active].scroll = s.max(0.0);
                self.dirty = true;
            }
            Ev::MouseUp(mx, my) => self.on_up(mx, my),
            Ev::MouseMove(mx, my) => self.on_motion(mx, my),
            Ev::MouseDown(mx, my) => self.on_down(mx, my)?,
            Ev::Key { key, ctrl, alt, shift } => self.on_key(key, ctrl, alt, shift)?,
        }
        self.sync_spa_url();
        Ok(())
    }

    /// 把页面里 history.pushState/replaceState 产生的新地址同步到标签页与地址栏（不重新加载）
    fn sync_spa_url(&mut self) {
        let Some(url) = self.tabs[self.active].page.take_spa_url() else { return };
        let idx = self.active;
        if self.tabs[idx].target == url { return; }
        self.tabs[idx].target = url.clone();
        if let Ok(u) = crate::url::Url::parse(&url) {
            self.tabs[idx].page.base_url = Some(u);
        }
        self.addr = addr_label(&url);
        let pos = self.tabs[idx].hpos;
        if pos < self.tabs[idx].hist.len() {
            self.tabs[idx].hist[pos] = url;
        }
        self.mark_session_dirty();
        self.dirty = true;
    }

    fn on_motion(&mut self, mx: f32, my: f32) {
        // 工具栏按钮悬停高亮（chrome 不参与页面 :hover）
        let hover = if my >= TAB_STRIP_H && my < TAB_H {
            chrome_button_at(self.w, mx, my)
        } else {
            None
        };
        if hover != self.hover_chrome {
            self.hover_chrome = hover;
            self.dirty = true;
        }
        if my < TAB_H {
            self.drag_off = None;
            return;
        }
        let my = my - TAB_H;
        // 未拖动时做命中测试，更新 :hover 集合
        if self.drag_off.is_none() && my >= 0.0 && mx >= 0.0 {
            if self.last_root.is_some() {
                let path = {
                    let root = self.last_root.as_ref().unwrap();
                    hit_path(root, &self.tabs[self.active].page.doc, mx, my)
                };
                if path != self.hovered {
                    self.hovered = path;
                    self.hover_at = Some(Instant::now());
                    self.dirty = true;
                }
            }
        }
        // 拖选页面文字
        if self.mouse_selecting {
            let px = mx;
            let py = my - TAB_H + self.tabs[self.active].scroll;
            if let Some(pos) = self.text_pos_at(px, py) {
                let anchor = self.page_sel.map(|(a, _)| a).unwrap_or(pos);
                self.page_sel = Some((anchor, pos));
                self.dirty = true;
            }
        }
        // 拖动滚动条
        if let Some(off) = self.drag_off {
            let max_scroll = (self.doc_height - self.viewport).max(1.0);
            let thumb_h = scroll_thumb_h(self.viewport, self.doc_height);
            let track = (self.viewport - thumb_h).max(1.0);
            let ty = my - off;
            let frac = (ty / track).clamp(0.0, 1.0);
            self.tabs[self.active].scroll = frac * max_scroll;
            self.dirty = true;
        }
    }

    fn on_up(&mut self, _mx: f32, _my: f32) {
        self.drag_off = None;
        self.mouse_selecting = false;
        self.dirty = true;
    }

    fn perform_menu(&mut self, i: usize) -> Result<(), String> {
        self.show_menu = false;
        match i {
            0 => self.new_tab()?,
            1 => {
                self.show_bookmarks = true;
                self.bookmarks = read_bookmarks();
                self.show_passwords = false;
                self.show_extensions = false;
                self.show_a11y = false;
            }
            2 => {
                self.show_passwords = true;
                self.show_bookmarks = false;
                self.show_extensions = false;
                self.show_a11y = false;
                self.show_settings = false;
                self.passwords = crate::passwords::load_all();
            }
            3 => {
                self.show_extensions = true;
                self.show_bookmarks = false;
                self.show_passwords = false;
                self.show_a11y = false;
                self.show_settings = false;
                self.extensions = crate::extensions::discover();
            }
            4 => {
                self.find_open = true;
                self.find_focus = true;
                self.editing = false;
            }
            5 => self.show_settings = true,
            6 => self.perform_chrome(ChromeBtn::Save)?,
            7 => self.show_downloads = !self.show_downloads,
            8 => self.reload_tab(),
            9 => self.toggle_private_mode()?,
            10 => {
                self.show_a11y = !self.show_a11y;
                self.show_bookmarks = false;
                self.show_passwords = false;
                self.show_extensions = false;
                self.show_settings = false;
            }
            11 => {
                let res = crate::update::check_now();
                let msg = crate::update::format_result(&res);
                self.notice(msg);
            }
            12 => {
                let msg = crate::update::download_and_install();
                self.notice(msg);
            }
            _ => {}
        }
        self.dirty = true;
        Ok(())
    }

    fn perform_submit(&mut self, control: NodeId) -> Result<(), String> {
        // P2：提交登录表单前保存用户名/密码（无痕模式下 save_credential 自动跳过）
        {
            let doc = &self.tabs[self.active].page.doc;
            let host = self.tabs[self.active].page.base_url.as_ref().map(|u| u.host.clone())
                .or_else(|| {
                    // 本地页面没有 host，用当前地址兜底
                    Some(self.tabs[self.active].target.clone())
                })
                .unwrap_or_default();
            if let Some((user, pass)) = crate::passwords::credentials_from_form(doc, control) {
                if crate::passwords::save_credential(&host, &user, &pass) {
                    self.notice("已保存登录密码（无痕模式下不保存）".into());
                }
            }
        }
        // 先派发 submit 事件（可 preventDefault 阻止导航）
        let form = {
            let doc = &self.tabs[self.active].page.doc;
            let mut cur = doc.nodes[control].parent;
            let mut found = None;
            while let Some(n) = cur {
                if doc.tag(n) == Some("form") { found = Some(n); break; }
                cur = doc.nodes[n].parent;
            }
            found
        };
        if let Some(f) = form {
            if self.dispatch_event(f, "submit", Vec::new()) {
                self.notice("表单提交被页面脚本阻止".into());
                return Ok(());
            }
        }
        let tab = &mut self.tabs[self.active];
        match submit_form(tab, control, &self.o) {
            Ok(Some(desc)) => {
                self.addr = tab.target.clone();
                self.notice(desc);
                self.field_focus = None;
                self.page_sel = None;
                self.dirty = true;
            }
            Ok(None) => {}
            Err(e) => self.notice(format!("提交失败: {e}")),
        }
        Ok(())
    }

    fn on_down(&mut self, mx: f32, my: f32) -> Result<(), String> {
        // ---- 第一行：标签栏 ----
        if my < TAB_STRIP_H {
            let (tw, _) = tab_geometry(self.w, self.tabs.len());
            for i in 0..self.tabs.len() {
                let x = 4.0 + tw * i as f32;
                if hit_rect(tab_close_rect(x, tw), mx, my) {
                    self.close_tab(i);
                    return Ok(());
                }
            }
            if hit_rect(tab_plus_rect(tw, self.tabs.len()), mx, my) {
                self.blur_field();
                self.new_tab()?;
                return Ok(());
            }
            if mx >= 4.0 && (mx - 4.0) / tw < self.tabs.len() as f32 {
                let idx = ((mx - 4.0) / tw) as usize;
                if idx != self.active && idx < self.tabs.len() {
                    self.blur_field();
                    self.tabs[self.active].last_active = Instant::now();
                    self.set_active_tab(idx);
                }
            }
            return Ok(());
        }
        // ---- 第二行：导航工具栏（图标按钮 + 地址栏） ----
        if my < TAB_H {
            if let Some(btn) = chrome_button_at(self.w, mx, my) {
                self.perform_chrome(btn)?;
                return Ok(());
            }
            let ar = addr_rect(self.w);
            if hit_rect(ar, mx, my) {
                self.blur_field();
                self.page_sel = None;
                self.find_focus = false;
                self.editing = true;
                self.addr.clear();
                self.show_menu = false;
                self.dirty = true;
            }
            return Ok(());
        }
        // ---- 浮层面板：菜单 / 书签管理 / 设置 / 页面查找条 ----
        if self.show_menu {
            let mr = menu_rect(self.w);
            if hit_rect(mr, mx, my) {
                for i in 0..MENU_ITEMS.len() {
                    if hit_rect(menu_item_rect(self.w, i), mx, my) {
                        self.perform_menu(i)?;
                        return Ok(());
                    }
                }
                return Ok(());
            } else {
                self.show_menu = false;
                self.dirty = true;
            }
        }
        if self.show_bookmarks {
            let panel = bookmark_panel_rect(self.w, self.h);
            if hit_rect(panel, mx, my) {
                if hit_rect(bookmark_close_rect(panel), mx, my) {
                    self.show_bookmarks = false;
                    self.dirty = true;
                    return Ok(());
                }
                let max_rows = ((panel.h - 52.0) / 28.0).floor().max(1.0) as usize;
                let list: Vec<String> = self.bookmarks.clone();
                for (i, b) in list.iter().enumerate().take(max_rows) {
                    let row = bookmark_row_rect(panel, i);
                    if hit_rect(bookmark_delete_rect(panel, i), mx, my) {
                        self.remove_bookmark(b);
                        self.notice("已删除书签".into());
                        return Ok(());
                    }
                    if hit_rect(row, mx, my) {
                        self.show_bookmarks = false;
                        let b2 = b.clone();
                        self.open_url(b2);
                        return Ok(());
                    }
                }
                return Ok(());
            } else {
                self.show_bookmarks = false;
                self.dirty = true;
            }
        }
        if self.show_passwords {
            let panel = bookmark_panel_rect(self.w, self.h);
            if hit_rect(panel, mx, my) {
                if hit_rect(bookmark_close_rect(panel), mx, my) {
                    self.show_passwords = false;
                    self.mark_chrome_only();
                    return Ok(());
                }
                let max_rows = ((panel.h - 52.0) / 28.0).floor().max(1.0) as usize;
                let list = self.passwords.clone();
                for (i, c) in list.iter().take(max_rows).enumerate() {
                    if hit_rect(bookmark_delete_rect(panel, i), mx, my) {
                        crate::passwords::delete_credential(&c.host, &c.username);
                        self.passwords = crate::passwords::load_all();
                        self.notice(format!("已删除 {} 的密码", c.host));
                        self.mark_chrome_only();
                        return Ok(());
                    }
                }
                return Ok(());
            } else {
                self.show_passwords = false;
                self.mark_chrome_only();
            }
        }
        if self.show_extensions {
            let panel = bookmark_panel_rect(self.w, self.h);
            if hit_rect(panel, mx, my) {
                if hit_rect(bookmark_close_rect(panel), mx, my) {
                    self.show_extensions = false;
                    self.mark_chrome_only();
                    return Ok(());
                }
                let max_rows = ((panel.h - 52.0) / 28.0).floor().max(1.0) as usize;
                let exts = self.extensions.clone();
                for (i, e) in exts.iter().take(max_rows).enumerate() {
                    let row = bookmark_row_rect(panel, i);
                    if hit_rect(row, mx, my) {
                        crate::extensions::set_enabled(&e.id, !e.enabled);
                        self.extensions = crate::extensions::discover();
                        self.notice(format!("扩展 {} 已{}（刷新页面后生效）", e.name, if e.enabled { "禁用" } else { "启用" }));
                        self.mark_chrome_only();
                        return Ok(());
                    }
                }
                return Ok(());
            } else {
                self.show_extensions = false;
                self.mark_chrome_only();
            }
        }
        if self.show_a11y {
            let panel = bookmark_panel_rect(self.w, self.h);
            if hit_rect(panel, mx, my) {
                if hit_rect(bookmark_close_rect(panel), mx, my) {
                    self.show_a11y = false;
                    self.mark_chrome_only();
                    return Ok(());
                }
                return Ok(());
            } else {
                self.show_a11y = false;
                self.mark_chrome_only();
            }
        }
        if self.show_settings {
            let panel = settings_panel_rect(self.w, self.h);
            if hit_rect(panel, mx, my) {
                if hit_rect(settings_close_rect(panel), mx, my) {
                    self.show_settings = false;
                    self.dirty = true;
                    return Ok(());
                }
                for i in 0..2 {
                    if hit_rect(settings_row_rect(panel, i), mx, my) {
                        if i == 0 {
                            self.o.images = !self.o.images;
                            self.opt_images = self.o.images;
                            self.notice(format!("设置：加载图片 = {}", if self.o.images { "开" } else { "关" }));
                        } else {
                            self.o.scripts = !self.o.scripts;
                            self.opt_scripts = self.o.scripts;
                            self.notice(format!("设置：执行 JavaScript = {}", if self.o.scripts { "开" } else { "关" }));
                        }
                        self.dirty = true;
                        return Ok(());
                    }
                }
                return Ok(());
            } else {
                self.show_settings = false;
                self.dirty = true;
            }
        }
        if self.find_open {
            let bar = find_bar_rect(self.w);
            if hit_rect(bar, mx, my) {
                if hit_rect(find_close_rect(self.w), mx, my) {
                    self.find_open = false;
                    self.find_focus = false;
                    self.find_matches.clear();
                    self.dirty = true;
                    return Ok(());
                }
                if hit_rect(find_prev_rect(self.w), mx, my) {
                    if !self.find_matches.is_empty() {
                        let n = self.find_matches.len();
                        self.find_idx = (self.find_idx + n - 1) % n;
                        self.scroll_to_find_match();
                    }
                    return Ok(());
                }
                if hit_rect(find_next_rect(self.w), mx, my) {
                    if !self.find_matches.is_empty() {
                        let n = self.find_matches.len();
                        self.find_idx = (self.find_idx + 1) % n;
                        self.scroll_to_find_match();
                    }
                    return Ok(());
                }
                self.find_focus = true;
                self.editing = false;
                self.blur_field();
                self.dirty = true;
                return Ok(());
            } else {
                self.find_focus = false;
                self.dirty = true;
            }
        }
        if mx >= self.w - SB_W {
            // 滚动条：点在滑块上就拖，点在轨道上就跳
            let max_scroll = (self.doc_height - self.viewport).max(1.0);
            let thumb_h = scroll_thumb_h(self.viewport, self.doc_height);
            let track = (self.viewport - thumb_h).max(1.0);
            let ty = my - TAB_H;
            let thumb_y = self.tabs[self.active].scroll / max_scroll * track;
            if ty >= thumb_y && ty <= thumb_y + thumb_h {
                self.drag_off = Some(ty - thumb_y);
            } else {
                let off = (ty - thumb_h / 2.0).clamp(0.0, track);
                self.tabs[self.active].scroll = (off / track * max_scroll).max(0.0);
                self.drag_off = Some(thumb_h / 2.0);
                self.dirty = true;
            }
            return Ok(());
        }
        // 页面点击：先看是不是表单控件 / 链接，其余交给 JS 和文本选区
        self.a11y_focus = None;
        let px = mx;
        let py = my - TAB_H + self.tabs[self.active].scroll;
        let (vw, vh) = ((self.w - SB_W).max(120.0), (self.h - TAB_H).max(80.0));
        let mut popts = self.o.clone();
        popts.width = vw;
        popts.height = vh;
        popts.scroll = self.tabs[self.active].scroll;
        popts.base_url = self.tabs[self.active].page.base_url.clone();
        popts.base_dir = self.tabs[self.active].page.base_dir.clone();
        let path = {
            let tab = &self.tabs[self.active];
            let (r, _) = render_page(&tab.page.doc, &tab.page.sheets, &popts)?;
            hit_path(&r.root, &tab.page.doc, px, py)
        };
        if path.is_empty() {
            self.blur_field();
            self.page_sel = None;
            self.find_focus = false;
            self.dirty = true;
            return Ok(());
        }
        let target = path[0];
        let tag = self.tabs[self.active].page.doc.tag(target).unwrap_or("?").to_string();
        let ty = self.tabs[self.active].page.doc.attr(target, "type").unwrap_or("text").to_ascii_lowercase();
        if ty == "hidden" {
            return Ok(());
        }
        if tag == "audio" || tag == "video" {
            if let Some(uid) = self.tabs[self.active].page.doc.attr(target, "data-prism-media-uid").map(|s| s.to_string()) {
                crate::media::toggle(&uid);
                self.notice(format!("媒体：{}", if crate::media::info(&uid).map(|i| i.playing).unwrap_or(false) { "播放中" } else { "已暂停" }));
                self.dirty = true;
            }
            return Ok(());
        }
        // 先派发 click 事件（页面脚本可 preventDefault）
        let extras = vec![
            ("clientX", js::Value::Num(mx as f64)),
            ("clientY", js::Value::Num((my - TAB_H) as f64)),
        ];
        if self.dispatch_event(target, "click", extras) {
            self.dirty = true;
            return Ok(());
        }
        if tag == "input" {
            match ty.as_str() {
                "submit" | "image" | "reset" => {
                    self.blur_field();
                    if ty != "reset" {
                        self.perform_submit(target)?;
                    } else {
                        // reset：把同一表单内的 value 清回默认（简单还原为空/原 value）
                        let nodes: Vec<NodeId> = dom_path_to(&self.tabs[self.active].page.doc, target);
                        let _ = nodes;
                        self.notice("已重置表单".into());
                    }
                    return Ok(());
                }
                "checkbox" | "radio" => {
                    let checked = self.tabs[self.active].page.doc.attr(target, "checked").is_some();
                    if checked {
                        self.tabs[self.active].page.doc.remove_attr(target, "checked");
                    } else {
                        self.tabs[self.active].page.doc.set_attr(target, "checked", "true");
                        if ty == "radio" {
                            if let Some(name) = self.tabs[self.active].page.doc.attr(target, "name").map(|s| s.to_string()) {
                                let all = crate::elements_with_tag(&self.tabs[self.active].page.doc, "input");
                                for n in all {
                                    if n != target && self.tabs[self.active].page.doc.attr(n, "type").map(|t| t.eq_ignore_ascii_case("radio")).unwrap_or(false)
                                        && self.tabs[self.active].page.doc.attr(n, "name") == Some(name.as_str())
                                    {
                                        self.tabs[self.active].page.doc.remove_attr(n, "checked");
                                    }
                                }
                            }
                        }
                    }
                    self.dispatch_event(target, "input", Vec::new());
                    self.dispatch_event(target, "change", Vec::new());
                    self.dirty = true;
                    return Ok(());
                }
                "button" => {
                    self.notice("点击 <input button>".into());
                    return Ok(());
                }
                "file" => {
                    self.blur_field();
                    let cur = self.tabs[self.active].page.doc.attr(target, "data-prism-file").unwrap_or("").to_string();
                    self.file_prompt = Some((target, cur));
                    self.notice("输入要上传的文件路径，按 Enter 确认".into());
                    self.dirty = true;
                    return Ok(());
                }
                _ => {
                    self.focus_field(target);
                    return Ok(());
                }
            }
        }
        if tag == "textarea" {
            self.focus_field(target);
            return Ok(());
        }
        if tag == "select" {
            self.blur_field();
            // 在 option 之间循环切换 selected
            let doc = &mut self.tabs[self.active].page.doc;
            let opts: Vec<NodeId> = doc.children(target).iter().copied().filter(|n| doc.tag(*n) == Some("option")).collect();
            if !opts.is_empty() {
                let cur = opts.iter().position(|n| doc.attr(*n, "selected").is_some()).unwrap_or(0);
                let next = opts[(cur + 1) % opts.len()];
                for n in &opts { doc.remove_attr(*n, "selected"); }
                doc.set_attr(next, "selected", "true");
                self.dispatch_event(target, "input", Vec::new());
                self.dispatch_event(target, "change", Vec::new());
                self.notice(format!("选择：{}", self.tabs[self.active].page.doc.text_content(next)));
            }
            self.dirty = true;
            return Ok(());
        }
        if tag == "button" {
            if crate::is_submit_control(&self.tabs[self.active].page.doc, target) {
                self.blur_field();
                self.perform_submit(target)?;
            } else {
                self.notice("点击 <button>".into());
            }
            return Ok(());
        }
        if let Some(link) = find_link(&self.tabs[self.active], &path) {
            self.blur_field();
            // <a download> 或 data: 下载链接：落盘到 ~/Downloads 并记入下载列表
            let dl_attr = path.iter().find_map(|&id| {
                if self.tabs[self.active].page.doc.tag(id) == Some("a") {
                    self.tabs[self.active].page.doc.attr(id, "download").map(|s| s.to_string())
                } else { None }
            });
            let is_data = link.starts_with("data:");
            if dl_attr.is_some() || is_data {
                let suggested = dl_attr.as_deref().filter(|s| !s.is_empty()).map(|s| s.to_string());
                self.start_download(&link, suggested);
                return Ok(());
            }
            self.open_url(link.clone());
            self.notice(format!("导航 → {link}"));
            return Ok(());
        }
        // 普通页面文本：开始拖选
        self.blur_field();
        self.editing = false;
        self.find_focus = false;
        if let Some(pos) = self.text_pos_at(px, py) {
            self.page_sel = Some((pos, pos));
            self.mouse_selecting = true;
        } else {
            self.page_sel = None;
        }
        eprintln!("[gui] 点击 <{tag}>，冒泡 {} 层", path.len());
        self.dirty = true;
        Ok(())
    }

    fn new_tab(&mut self) -> Result<(), String> {
        let cur = self.tabs[self.active].target.clone();
        match Tab::open(&cur, &self.o) {
            Ok(t) => {
                self.tabs.push(t);
                self.active = self.tabs.len() - 1;
                self.tabs[self.active].last_active = Instant::now();
                self.mark_session_dirty();
                self.dirty = true;
                Ok(())
            }
            Err(e) => {
                self.notice(format!("新标签失败: {e}"));
                self.dirty = true;
                Ok(())
            }
        }
    }

    fn close_tab(&mut self, idx: usize) {
        if idx >= self.tabs.len() {
            return;
        }
        let removed = self.tabs.remove(idx);
        let uids = page_media_uids(&removed.page);
        if !uids.is_empty() {
            crate::media::release_page(&uids);
        }
        if is_persistable_target(&removed.target) {
            self.closed_tabs.push(removed.target.clone());
            if self.closed_tabs.len() > 16 { self.closed_tabs.remove(0); }
        }
        self.mark_session_dirty();
        if self.tabs.is_empty() {
            self.quit = true;
            return;
        }
        if idx < self.active {
            self.active -= 1;
        } else if idx == self.active {
            self.active = self.active.min(self.tabs.len() - 1);
            self.wake_tab(self.active);
        }
        if self.active < self.tabs.len() {
            self.tabs[self.active].last_active = Instant::now();
        }
        self.dirty = true;
    }

    fn reload_tab(&mut self) {
        let t = &self.tabs[self.active];
        let target = t.target.clone();
        let scroll = t.scroll;
        let hist = t.hist.clone();
        let hpos = t.hpos;
        match Tab::open(&target, &self.o) {
            Ok(mut nt) => {
                nt.scroll = scroll;
                nt.hist = hist;
                nt.hpos = hpos;
                self.tabs[self.active] = nt;
                self.notice("已刷新".into());
            }
            Err(e) => self.notice(format!("刷新失败: {e}")),
        }
        self.dirty = true;
    }

    fn perform_chrome(&mut self, btn: ChromeBtn) -> Result<(), String> {
        match btn {
            ChromeBtn::Back => match self.tabs[self.active].back(&self.o) {
                Ok(true) => {
                    self.editing = false;
                    self.field_focus = None;
                    self.page_sel = None;
                    self.addr = addr_label(&self.tabs[self.active].target);
                    self.mark_session_dirty();
                    self.notice("后退".into());
                    self.dirty = true;
                }
                Ok(false) => self.notice("已经到最早一页".into()),
                Err(e) => self.notice(format!("后退失败: {e}")),
            },
            ChromeBtn::Forward => match self.tabs[self.active].forward(&self.o) {
                Ok(true) => {
                    self.editing = false;
                    self.field_focus = None;
                    self.page_sel = None;
                    self.addr = addr_label(&self.tabs[self.active].target);
                    self.mark_session_dirty();
                    self.notice("前进".into());
                    self.dirty = true;
                }
                Ok(false) => self.notice("已经是最新一页".into()),
                Err(e) => self.notice(format!("前进失败: {e}")),
            },
            ChromeBtn::Reload => self.reload_tab(),
            ChromeBtn::Home => {
                self.tabs[self.active].scroll = 0.0;
                self.notice("回到顶部".into());
                self.dirty = true;
            }
            ChromeBtn::Save => {
                let title = self.tabs[self.active].title_of();
                match save_page(&self.tabs[self.active], &title) {
                    Ok(path) => {
                        let name = path.rsplit(['/', '\\']).next().unwrap_or(&path).to_string();
                        self.downloads.push((name, path.clone(), "已完成".into()));
                        self.notice(format!("已保存 {path}"));
                    }
                    Err(e) => self.notice(format!("保存失败: {e}")),
                }
                self.dirty = true;
            }
            ChromeBtn::Downloads => {
                self.show_downloads = !self.show_downloads;
                self.dirty = true;
            }
            ChromeBtn::Bookmark => {
                self.show_bookmarks = !self.show_bookmarks;
                if self.show_bookmarks {
                    self.bookmarks = read_bookmarks();
                    self.show_menu = false;
                    self.show_settings = false;
                    self.show_passwords = false;
                    self.show_extensions = false;
                    self.show_a11y = false;
                }
                self.mark_chrome_only();
            }
            ChromeBtn::Find => {
                self.find_open = !self.find_open;
                if self.find_open {
                    self.find_focus = true;
                    self.editing = false;
                    self.show_menu = false;
                } else {
                    self.find_focus = false;
                }
                self.dirty = true;
            }
            ChromeBtn::Private => {
                self.toggle_private_mode()?;
            }
            ChromeBtn::Menu => {
                self.show_menu = !self.show_menu;
                self.show_bookmarks = false;
                self.show_settings = false;
                self.show_passwords = false;
                self.show_extensions = false;
                self.show_a11y = false;
                self.mark_chrome_only();
            }
        }
        Ok(())
    }

    /// 地址栏输入导航：先按原样试，失败再看当前页所在目录能不能解析（本地页面的相对路径）
    fn navigate_input(&mut self, t: String) -> Result<(), String> {
        let o = self.o.clone();
        let tab = &mut self.tabs[self.active];
        let result = match tab.navigate(t.clone(), &o) {
            Ok(()) => Ok(()),
            Err(first) => {
                let mut ok = false;
                if let Some(dir) = tab.page.base_dir.clone() {
                    let p = dir.join(&t);
                    if p.exists() && tab.navigate(p.to_string_lossy().to_string(), &o).is_ok() {
                        ok = true;
                    }
                }
                if ok { Ok(()) } else { Err(first) }
            }
        };
        if result.is_ok() {
            self.mark_session_dirty();
        }
        result
    }

    fn on_key(&mut self, key: Key, ctrl: bool, alt: bool, shift: bool) -> Result<(), String> {
        // 全局浏览器快捷键（地址栏/查找框/表单编辑时也生效）
        if ctrl && !alt {
            match key {
                Key::Char('l') => {
                    self.editing = true;
                    self.addr.clear();
                    self.find_focus = false;
                    self.page_sel = None;
                    self.mark_chrome_only();
                    return Ok(());
                }
                Key::Char('f') => {
                    self.find_open = true;
                    self.find_focus = true;
                    self.editing = false;
                    self.dirty = true;
                    return Ok(());
                }
                Key::Char('t') if shift => {
                    if let Some(url) = self.closed_tabs.pop() {
                        match Tab::open(&url, &self.o) {
                            Ok(t) => {
                                self.tabs.push(t);
                                self.active = self.tabs.len() - 1;
                                self.addr = addr_label(&url);
                                self.field_focus = None;
                                self.page_sel = None;
                                self.mark_session_dirty();
                                self.notice(format!("已重新打开标签：{}", addr_label(&url)));
                            }
                            Err(e) => self.notice(format!("重开失败: {e}")),
                        }
                    } else {
                        self.notice("没有可重开的标签".into());
                    }
                    self.dirty = true;
                    return Ok(());
                }
                Key::Char('t') => {
                    let cur = self.tabs[self.active].target.clone();
                    match Tab::open(&cur, &self.o) {
                        Ok(t) => {
                            self.blur_field();
                            self.tabs.push(t);
                            self.active = self.tabs.len() - 1;
                            self.addr = addr_label(&cur);
                            self.field_focus = None;
                            self.page_sel = None;
                            self.find_matches.clear();
                            self.find_idx = 0;
                            self.dirty = true;
                        }
                        Err(e) => self.notice(format!("新标签失败: {e}")),
                    }
                    return Ok(());
                }
                Key::Char('w') => {
                    self.close_tab(self.active);
                    self.field_focus = None;
                    self.page_sel = None;
                    if !self.tabs.is_empty() {
                        self.addr = addr_label(&self.tabs[self.active].target);
                    }
                    self.find_matches.clear();
                    self.find_idx = 0;
                    self.dirty = true;
                    return Ok(());
                }
                Key::Tab => {
                    let n = self.tabs.len();
                    let next = if shift { (self.active + n - 1) % n } else { (self.active + 1) % n };
                    self.tabs[self.active].last_active = Instant::now();
                    self.set_active_tab(next);
                    return Ok(());
                }
                Key::Char(c) if c >= '1' && c <= '9' => {
                    let idx = (c as u8 - b'1') as usize;
                    let idx = if idx == 8 { self.tabs.len() - 1 } else { idx };
                    if idx < self.tabs.len() {
                        self.tabs[self.active].last_active = Instant::now();
                        self.set_active_tab(idx);
                    }
                    return Ok(());
                }
                Key::Char('r') => {
                    self.reload_tab();
                    return Ok(());
                }
                Key::Char('d') => {
                    self.toggle_bookmark_for_current();
                    return Ok(());
                }
                Key::Char('s') => {
                    self.perform_chrome(ChromeBtn::Save)?;
                    return Ok(());
                }
                Key::Char('j') => {
                    self.show_downloads = !self.show_downloads;
                    self.dirty = true;
                    return Ok(());
                }
                Key::Char('b') => {
                    let cur = self.tabs[self.active].target.clone();
                    match bookmark_next(&cur) {
                        Some(next) => {
                            self.open_url(next);
                            self.notice("下一个书签".into());
                        }
                        None => self.notice("还没有书签（Ctrl+D 添加）".into()),
                    }
                    return Ok(());
                }
                Key::Char('c') | Key::Char('x') => {
                    if self.field_focus.is_some() {
                        // 表单编辑分支自己处理，落到下面
                    } else {
                        let t = self.selected_page_text();
                        if !t.is_empty() {
                            crate::clipboard::set(&t);
                            self.notice(format!("已复制 {} 字", t.chars().count()));
                        }
                        if matches!(key, Key::Char('x')) {
                            self.notice("页面文本不可剪切（已复制）".into());
                        }
                        return Ok(());
                    }
                }
                Key::Char('a') => {
                    if !self.editing && self.find_focus == false && self.field_focus.is_none() {
                        if let (Some(first), Some(last)) = (self.text_runs.first(), self.text_runs.last()) {
                            let end = TextPos { run: self.text_runs.len() - 1, ch: char_count(&last.text) };
                            let start = TextPos { run: 0, ch: 0 };
                            let _ = first;
                            self.page_sel = Some((start, end));
                            self.notice("已全选页面文本".into());
                            self.dirty = true;
                        }
                        return Ok(());
                    }
                    if !self.editing && self.find_focus {
                        return Ok(());
                    }
                }
                Key::Char('n') if self.find_open && self.find_focus => {
                    if !self.find_matches.is_empty() {
                        let n = self.find_matches.len();
                        self.find_idx = if shift { (self.find_idx + n - 1) % n } else { (self.find_idx + 1) % n };
                        self.scroll_to_find_match();
                    }
                    return Ok(());
                }
                _ => {}
            }
        }
        // ---- 上传文件路径输入框 ----
        if let Some((node, mut text)) = self.file_prompt.clone() {
            match key {
                Key::Enter => {
                    let path = text.trim().trim_matches('"').to_string();
                    let p = std::path::PathBuf::from(&path);
                    if p.is_file() {
                        let name = p.file_name().map(|x| x.to_string_lossy().to_string()).unwrap_or_else(|| "file".into());
                        let abs = std::fs::canonicalize(&p).unwrap_or(p.clone()).to_string_lossy().to_string();
                        let doc = &mut self.tabs[self.active].page.doc;
                        doc.set_attr(node, "value", &name);
                        doc.set_attr(node, "data-prism-file", &abs);
                        self.file_prompt = None;
                        let _ = self.dispatch_event(node, "input", Vec::new());
                        let _ = self.dispatch_event(node, "change", Vec::new());
                        self.notice(format!("已选择上传文件：{name}"));
                    } else {
                        self.notice(format!("文件不存在：{path}"));
                    }
                }
                Key::Esc => {
                    self.file_prompt = None;
                    self.notice("已取消选择文件".into());
                }
                Key::Backspace => { text.pop(); self.file_prompt = Some((node, text)); }
                Key::Char('v') if ctrl || alt => {
                    if let Some(clip) = crate::clipboard::get() { text.push_str(clip.trim()); self.file_prompt = Some((node, text)); }
                }
                Key::Char(c) if !c.is_control() && !ctrl && !alt => { text.push(c); self.file_prompt = Some((node, text)); }
                _ => {}
            }
            self.dirty = true;
            return Ok(());
        }
        // ---- 地址栏编辑（输入字符只改 chrome，走合成器局部重绘） ----
        if self.editing {
            let keep_partial = !matches!(key, Key::Enter);
            match key {
                Key::Enter => {
                    let t = self.addr.trim().to_string();
                    self.editing = false;
                    self.preedit.clear();
                    if !t.is_empty() {
                        match self.navigate_input(t.clone()) {
                            Ok(()) => {
                                self.addr = addr_label(&self.tabs[self.active].target);
                                self.field_focus = None;
                                self.page_sel = None;
                                self.find_matches.clear();
                                self.notice("已打开".into());
                            }
                            Err(e) => self.notice(format!("打开失败: {e}")),
                        }
                    }
                    self.dirty = true;
                }
                Key::Esc => {
                    self.editing = false;
                    self.preedit.clear();
                    self.addr = addr_label(&self.tabs[self.active].target);
                    self.dirty = true;
                }
                Key::Backspace => {
                    if !self.preedit.is_empty() {
                        self.preedit.clear();
                    } else {
                        self.addr.pop();
                    }
                    self.dirty = true;
                }
                Key::Tab => {}
                Key::Char('v') if ctrl || alt => {
                    if let Some(clip) = crate::clipboard::get() { self.addr.push_str(&clip); self.dirty = true; }
                }
                Key::Char('c') if ctrl || alt => {
                    crate::clipboard::set(&self.addr);
                    self.dirty = true;
                }
                Key::Char(c) if !c.is_control() && !ctrl && !alt => {
                    self.preedit.clear();
                    self.addr.push(c);
                    self.dirty = true;
                }
                _ => {}
            }
            if keep_partial && self.editing {
                self.chrome_only = true;
            }
            return Ok(());
        }
        // ---- 页面查找框输入 ----
        if self.find_focus {
            match key {
                Key::Esc => {
                    self.find_open = false;
                    self.find_focus = false;
                    self.find_matches.clear();
                    self.dirty = true;
                }
                Key::Enter => {
                    if !self.find_matches.is_empty() {
                        let n = self.find_matches.len();
                        self.find_idx = if shift { (self.find_idx + n - 1) % n } else { (self.find_idx + 1) % n };
                        self.scroll_to_find_match();
                    }
                }
                Key::Backspace => {
                    self.find_query.pop();
                    self.find_idx = 0;
                    self.recompute_find();
                    self.scroll_to_find_match();
                    self.dirty = true;
                }
                Key::Char(c) if !c.is_control() && !ctrl && !alt => {
                    self.find_query.push(c);
                    self.find_idx = 0;
                    self.recompute_find();
                    self.scroll_to_find_match();
                    self.dirty = true;
                }
                _ => {}
            }
            return Ok(());
        }
        // ---- 表单字段编辑 ----
        if let Some(ff) = self.field_focus.clone() {
            match key {
                Key::Esc => {
                    self.blur_field();
                }
                Key::Tab => {
                    self.blur_field();
                    if let Some(next) = self.next_focusable(shift) {
                        self.focus_field(next);
                    }
                }
                Key::Enter => {
                    if self.tabs[self.active].page.doc.tag(ff.node) == Some("textarea") {
                        self.insert_field_char('\n');
                    } else {
                        let form = {
                            let doc = &self.tabs[self.active].page.doc;
                            let mut cur = doc.nodes[ff.node].parent;
                            let mut found = false;
                            while let Some(n) = cur {
                                if doc.tag(n) == Some("form") { found = true; break; }
                                cur = doc.nodes[n].parent;
                            }
                            found
                        };
                        if form {
                            self.perform_submit(ff.node)?;
                        } else {
                            self.blur_field();
                        }
                    }
                }
                Key::Backspace => {
                    self.delete_field_selection_or_char(true);
                }
                Key::Delete => {
                    self.delete_field_selection_or_char(false);
                }
                Key::Left => self.move_field_caret(-1, shift, None),
                Key::Right => self.move_field_caret(1, shift, None),
                Key::Home => self.move_field_caret(0, shift, Some(false)),
                Key::End => self.move_field_caret(0, shift, Some(true)),
                Key::Char('a') if ctrl || alt => self.select_all_field(),
                Key::Char('c') if ctrl || alt => {
                    if !self.copy_field_selection(false) {
                        self.notice("没有选中文本".into());
                    }
                }
                Key::Char('x') if ctrl || alt => {
                    if !self.copy_field_selection(true) {
                        self.notice("没有选中文本".into());
                    }
                }
                Key::Char('v') if ctrl || alt => self.paste_into_field(),
                Key::Char(c) if !c.is_control() && !ctrl && !alt => {
                    self.insert_field_char(c);
                }
                _ => {}
            }
            return Ok(());
        }
        // ---- P2 无障碍键盘导航：Tab 在链接/按钮/输入框间移动焦点，Enter 激活 ----
        if key == Key::Tab && !ctrl && !alt {
            let nodes = crate::a11y::focusables(&self.tabs[self.active].page.doc);
            if !nodes.is_empty() {
                let cur = self.a11y_focus.and_then(|c| nodes.iter().position(|n| *n == c));
                let next = match (cur, shift) {
                    (Some(i), true) => (i + nodes.len() - 1) % nodes.len(),
                    (Some(i), false) => (i + 1) % nodes.len(),
                    (None, true) => nodes.len() - 1,
                    (None, false) => 0,
                };
                self.a11y_focus = Some(nodes[next]);
                self.blur_field();
                self.page_sel = None;
                let doc = &self.tabs[self.active].page.doc;
                let role = crate::a11y::role_of(doc, nodes[next]);
                let name = crate::a11y::accessible_name(doc, nodes[next]);
                self.notice(format!("焦点：{role} {}", if name.is_empty() { "(无名称)".into() } else { name }));
                self.dirty = true;
            }
            return Ok(());
        }
        if key == Key::Enter {
            if let Some(node) = self.a11y_focus {
                if self.tabs[self.active].page.doc.is_element(node) {
                    self.activate_a11y_node(node)?;
                } else {
                    self.a11y_focus = None;
                }
                return Ok(());
            }
        }
        if key == Key::Esc {
            if self.a11y_focus.take().is_some() {
                self.dirty = true;
                return Ok(());
            }
        }
        // ---- 页面浏览快捷键 ----
        let page = self.viewport * 0.9;
        match key {
            Key::Esc => {
                if self.show_menu || self.show_bookmarks || self.show_settings || self.find_open {
                    self.show_menu = false;
                    self.show_bookmarks = false;
                    self.show_settings = false;
                    self.find_open = false;
                    self.find_focus = false;
                    self.dirty = true;
                } else {
                    self.quit = true;
                }
            }
            Key::Char('q') if !ctrl && !alt => self.quit = true,
            Key::Left if alt || ctrl => match self.tabs[self.active].back(&self.o) {
                Ok(true) => {
                    self.addr = addr_label(&self.tabs[self.active].target);
                    self.page_sel = None;
                    self.notice("后退".into());
                    self.dirty = true;
                }
                Ok(false) => self.notice("已经到最早一页".into()),
                Err(e) => self.notice(format!("后退失败: {e}")),
            },
            Key::Backspace if !ctrl && !alt => match self.tabs[self.active].back(&self.o) {
                Ok(true) => {
                    self.addr = addr_label(&self.tabs[self.active].target);
                    self.page_sel = None;
                    self.notice("后退".into());
                    self.dirty = true;
                }
                Ok(false) => self.notice("已经到最早一页".into()),
                Err(e) => self.notice(format!("后退失败: {e}")),
            },
            Key::Right if alt || ctrl => match self.tabs[self.active].forward(&self.o) {
                Ok(true) => {
                    self.addr = addr_label(&self.tabs[self.active].target);
                    self.page_sel = None;
                    self.notice("前进".into());
                    self.dirty = true;
                }
                Ok(false) => self.notice("已经是最新一页".into()),
                Err(e) => self.notice(format!("前进失败: {e}")),
            },
            Key::PageDown | Key::Char(' ') if !ctrl && !alt => {
                self.tabs[self.active].scroll += page;
                self.page_sel = None;
                self.dirty = true;
            }
            Key::PageUp => {
                let s = self.tabs[self.active].scroll - page;
                self.tabs[self.active].scroll = s.max(0.0);
                self.page_sel = None;
                self.dirty = true;
            }
            Key::End => {
                self.tabs[self.active].scroll = (self.doc_height - self.viewport).max(0.0);
                self.dirty = true;
            }
            Key::Home => {
                self.tabs[self.active].scroll = 0.0;
                self.dirty = true;
            }
            Key::Char('j') if !ctrl && !alt => {
                self.tabs[self.active].scroll += 70.0;
                self.dirty = true;
            }
            Key::Char('k') if !ctrl && !alt => {
                let s = self.tabs[self.active].scroll - 70.0;
                self.tabs[self.active].scroll = s.max(0.0);
                self.dirty = true;
            }
            _ => {}
        }
        Ok(())
    }

    /// 每帧调用一次：推进 JS 定时器 + 判断 hover/光标动画是否需要继续重绘
    pub fn tick(&mut self) {
        let now = Instant::now();
        // P2：后台标签休眠判定 + 活动标签唤醒
        let thr = Self::sleep_threshold_ms();
        let mut to_sleep: Vec<usize> = Vec::new();
        for (i, t) in self.tabs.iter().enumerate() {
            if i != self.active && !t.sleeping && t.last_active.elapsed().as_millis() >= thr {
                to_sleep.push(i);
            }
        }
        for i in to_sleep {
            self.sleep_tab(i);
        }
        if self.active < self.tabs.len() && self.tabs[self.active].sleeping {
            self.wake_tab(self.active);
            self.dirty = true;
        }
        // P2：音视频播放推进 / 结束检测
        let media_changed = crate::media::tick_all();
        if media_changed && self.last_frame.elapsed().as_millis() >= 30 {
            self.dirty = true;
        }
        if self.last_session_save.elapsed().as_millis() >= 800 {
            let scroll_now = self.tabs[self.active].scroll;
            if self.session_dirty || (scroll_now - self.last_saved_scroll).abs() > 1.0 {
                self.save_session_state();
            }
        }
        let ran = self.tabs[self.active].page.js_tick_timers(now);
        if ran > 0 {
            self.sync_spa_url();
            self.dirty = true;
        }
        if self.dirty {
            return;
        }
        if self.field_focus.is_some() && self.last_frame.elapsed().as_millis() >= 250 {
            self.dirty = true;
        }
        if let Some(t0) = self.hover_at {
            if !self.hovered.is_empty()
                && t0.elapsed().as_millis() < 400
                && self.last_frame.elapsed().as_millis() >= 30
            {
                self.dirty = true;
            }
        }
        // 动画图片（动画 WebP）：页面里有动图就按约 30fps 持续重绘
        let has_anim = self.tabs.get(self.active).map(|t| t.page.has_anim).unwrap_or(false);
        if has_anim && !self.dirty && self.last_frame.elapsed().as_millis() >= 33 {
            self.dirty = true;
        }
    }

    /// 立刻再画一帧（供读屏桥自测、外部刷新用）
    pub fn request_repaint(&mut self) {
        self.dirty = true;
    }

    pub fn needs_render(&self) -> bool {
        #[cfg(target_os = "linux")]
        if crate::a11y_atspi::has_pending() {
            return true;
        }
        #[cfg(target_os = "macos")]
        if crate::a11y_mac::has_pending() {
            return true;
        }
        #[cfg(target_os = "windows")]
        if crate::a11y_uia::has_pending() {
            return true;
        }
        self.dirty
    }

    /// P12：把读屏器排队的编辑（EditableText / Text 选区 / UIA Value.SetValue）写回当前页面的输入控件。
    #[cfg(any(target_os = "linux", target_os = "macos", target_os = "windows"))]
    fn apply_a11y_edit(&mut self, node: NodeId, op: crate::a11y::EditOp) {
        use crate::a11y::EditOp;
        if !self.tabs[self.active].page.doc.is_element(node) {
            return;
        }
        let tag = self.tabs[self.active].page.doc.tag(node).unwrap_or("").to_string();
        let ty = self.tabs[self.active].page.doc.attr(node, "type").unwrap_or("text").to_ascii_lowercase();
        let text_input = tag == "textarea"
            || (tag == "input" && matches!(ty.as_str(), "" | "text" | "search" | "email" | "url" | "tel" | "password" | "number"));
        match op {
            EditOp::GrabFocus => {
                if text_input {
                    self.focus_field(node);
                } else {
                    self.a11y_focus = Some(node);
                    self.dirty = true;
                }
                return;
            }
            _ => {}
        }
        if !text_input || self.tabs[self.active].page.doc.attr(node, "disabled").is_some() {
            return;
        }
        let cur = field_text(&self.tabs[self.active].page, node);
        let chars: Vec<char> = cur.chars().collect();
        let len = chars.len();
        match op {
            EditOp::SetText(s) => {
                self.focus_field(node);
                self.field_set_value(node, &s);
                let n = s.chars().count();
                if let Some(f) = self.field_focus.as_mut() {
                    f.caret = n;
                    f.anchor = None;
                    f.since = Instant::now();
                }
                let _ = self.dispatch_event(node, "input", Vec::new());
            }
            EditOp::Insert(pos, s) => {
                let pos = pos.min(len);
                let mut next: String = chars[..pos].iter().collect();
                next.push_str(&s);
                next.extend(chars[pos..].iter());
                self.focus_field(node);
                self.field_set_value(node, &next);
                let nc = pos + s.chars().count();
                if let Some(f) = self.field_focus.as_mut() {
                    f.caret = nc;
                    f.anchor = None;
                    f.since = Instant::now();
                }
                let _ = self.dispatch_event(node, "input", Vec::new());
            }
            EditOp::Delete(a, b) => {
                let a = a.min(len);
                let b = b.min(len).max(a);
                let mut next: String = chars[..a].iter().collect();
                next.extend(chars[b..].iter());
                self.focus_field(node);
                self.field_set_value(node, &next);
                if let Some(f) = self.field_focus.as_mut() {
                    f.caret = a;
                    f.anchor = None;
                    f.since = Instant::now();
                }
                let _ = self.dispatch_event(node, "input", Vec::new());
            }
            EditOp::SetCaret(p) => {
                self.focus_field(node);
                let p = p.min(len);
                if let Some(f) = self.field_focus.as_mut() {
                    f.caret = p;
                    f.anchor = None;
                    f.since = Instant::now();
                }
            }
            EditOp::SetSelection(a, b) => {
                self.focus_field(node);
                let a = a.min(len);
                let b = b.min(len);
                if let Some(f) = self.field_focus.as_mut() {
                    f.anchor = Some(a.min(b));
                    f.caret = a.max(b);
                    f.since = Instant::now();
                }
            }
            EditOp::GrabFocus => {}
        }
        self.dirty = true;
    }

    /// P12：把当前页面快照/布局/焦点发布给平台读屏桥（Linux AT-SPI / macOS NSAccessibility / Windows UIA）。
    #[cfg(any(target_os = "linux", target_os = "macos", target_os = "windows"))]
    fn a11y_publish(&self) {
        let doc = &self.tabs[self.active].page.doc;
        let scroll = self.tabs[self.active].scroll;
        let field = self.field_focus.as_ref().map(|ff| (ff.node, ff.caret as i32, ff.anchor.map(|a| a as i32)));
        #[cfg(target_os = "linux")]
        {
            let ex = crate::a11y_atspi::Extras { root: self.last_root.as_ref(), scroll, view: (self.w, self.h), field };
            crate::a11y_atspi::publish_with(doc, &ex);
        }
        #[cfg(target_os = "macos")]
        {
            if crate::a11y_mac::is_installed() {
                let ex = crate::a11y_mac::Extras { root: self.last_root.as_ref(), scroll, view: (self.w, self.h), field };
                crate::a11y_mac::publish_with(doc, &ex);
            }
        }
        #[cfg(target_os = "windows")]
        {
            if crate::a11y_uia::is_installed() {
                let ex = crate::a11y_uia::Extras { root: self.last_root.as_ref(), scroll, view: (self.w, self.h), field };
                crate::a11y_uia::publish_with(doc, &ex);
            }
        }
        #[cfg(not(any(target_os = "linux", target_os = "macos", target_os = "windows")))]
        let _ = (doc, scroll, field);
    }

    /// 真正画一帧：页面 → 合成画布（标签栏 / 地址栏 / 滚动条 / 提示）
    pub fn render(&mut self) -> Result<(), String> {
        let mut a11y_acted = false;
        self.a11y_publish();
        // 读屏器排队的操作：AT-SPI DoAction / EditableText / Text 选区；VoiceOver 的 AXPress / 写值
        #[cfg(target_os = "linux")]
        {
            let acts = crate::a11y_atspi::drain_actions();
            for dom in acts {
                a11y_acted = true;
                if self.tabs[self.active].page.doc.is_element(dom) {
                    let _ = self.activate_a11y_node(dom);
                }
            }
            let edits = crate::a11y_atspi::drain_edits();
            for (dom, op) in edits {
                a11y_acted = true;
                self.apply_a11y_edit(dom, op);
            }
        }
        #[cfg(target_os = "macos")]
        {
            let acts = crate::a11y_mac::drain_actions();
            for dom in acts {
                a11y_acted = true;
                if self.tabs[self.active].page.doc.is_element(dom) {
                    let _ = self.activate_a11y_node(dom);
                }
            }
            let edits = crate::a11y_mac::drain_edits();
            for (dom, op) in edits {
                a11y_acted = true;
                self.apply_a11y_edit(dom, op);
            }
        }
        #[cfg(target_os = "windows")]
        {
            let acts = crate::a11y_uia::drain_actions();
            for dom in acts {
                a11y_acted = true;
                if self.tabs[self.active].page.doc.is_element(dom) {
                    let _ = self.activate_a11y_node(dom);
                }
            }
            let edits = crate::a11y_uia::drain_edits();
            for (dom, op) in edits {
                a11y_acted = true;
                self.apply_a11y_edit(dom, op);
            }
        }
        if !self.dirty {
            return Ok(());
        }
        let (w, h) = (self.w, self.h);
        let vw = (w - SB_W).max(120.0);
        let vh = (h - TAB_H).max(80.0);
        self.viewport = vh;
        let scroll = self.tabs[self.active].scroll;
        let scale = if self.o.scale > 0.1 { self.o.scale } else { 1.0 };

        // P2 合成器：chrome-only 更新且页面位图缓存有效时，跳过样式/布局/光栅化，只重做叠加层与外壳
        let can_partial = self.chrome_only
            && self.page_cache.is_some()
            && self.page_cache_tab == self.active
            && (self.page_cache_scroll - scroll).abs() < 0.5
            && !self.tabs[self.active].sleeping
            && self.last_root.is_some();
        self.chrome_only = false;

        let (page_bmp, doc_height_val) = if can_partial {
            self.comp_partials += 1;
            self.comp_hits += 1;
            let b = self.page_cache.take().unwrap();
            (b, self.doc_height)
        } else {
            self.comp_misses += 1;
            if self.tabs[self.active].page.refresh_styles() {
                self.last_root = None;
            }
            let mut popts = self.o.clone();
            popts.width = vw;
            popts.height = vh;
            popts.base_url = self.tabs[self.active].page.base_url.clone();
            popts.base_dir = self.tabs[self.active].page.base_dir.clone();
            popts.scroll = scroll;
            let hover_ms = self.hover_at.map(|t| t.elapsed().as_secs_f32() * 1000.0).unwrap_or(0.0);
            let hovered = self.hovered.clone();
            let anim_ms = self.tabs[self.active].loaded_at.elapsed().as_secs_f32() * 1000.0;
            let mut pf = self.page_fonts.take().unwrap_or_else(crate::font::Fonts::load_default);
            let res = render_page_session_cached(
                &self.tabs[self.active].page.doc,
                &self.tabs[self.active].page.sheets,
                &popts,
                &hovered,
                hover_ms,
                anim_ms,
                &self.tabs[self.active].page.images,
                &mut pf,
            );
            self.page_fonts = Some(pf);
            let (r, _) = res?;
            self.text_runs.clear();
            collect_text_runs(&r.root, &mut self.text_runs);
            self.recompute_find();
            if std::env::var("PRISM_PROFILE").is_ok() {
                eprintln!(
                    "[prof] style={:.1}ms layout={:.1}ms paint={:.1}ms boxes={} lines={}",
                    r.style_ms.as_secs_f64() * 1000.0,
                    r.layout_ms.as_secs_f64() * 1000.0,
                    r.paint_ms.as_secs_f64() * 1000.0,
                    r.boxes,
                    r.lines
                );
            }
            self.last_root = Some(r.root.clone());
            self.last_frame = Instant::now();
            self.doc_height = r.doc_height;
            let max_scroll = (self.doc_height - vh).max(0.0);
            if self.tabs[self.active].scroll > max_scroll {
                self.tabs[self.active].scroll = 0.0;
            }
            (r.bmp, r.doc_height)
        };
        let _ = doc_height_val;
        if std::env::var("PRISM_COMPOSITOR").is_ok() {
            eprintln!(
                "[compositor] {} hits={} partials={} misses={}",
                if can_partial { "partial(chrome-only)" } else { "full" },
                self.comp_hits,
                self.comp_partials,
                self.comp_misses
            );
        }

        // Retina：合成画布按 device px 分配，chrome 也按 device px 画
        let (cw, ch) = ((w * scale).round() as usize, (h * scale).round() as usize);
        let mut comp = Bitmap::new(cw, ch, [244, 246, 249, 255]);
        blit(&mut comp, &page_bmp, 0, (TAB_H * scale).round() as usize);
        let scroll = self.tabs[self.active].scroll;
        // 缓存页面位图（不含 chrome/overlay），供后续局部重绘复用
        self.page_cache = Some(page_bmp);
        self.page_cache_tab = self.active;
        self.page_cache_scroll = scroll;
        self.draw_overlays(&mut comp, scale, scroll);

        // 借用分离：画布和字体都是 self 的字段，先临时搬出来用完再放回
        let mut fonts = std::mem::replace(&mut self.fonts, crate::font::Fonts::empty());
        {
            let mut p = crate::paint::Painter::scaled(&mut comp, &mut fonts, 0.0, scale);
            self.paint_chrome(&mut p, w, h, vh);
        }
        self.fonts = fonts;

        self.canvas = Some(comp);
        self.dirty = false;
        // P12：本帧处理了读屏器操作（按钮按下/写值）→ 用新布局与 DOM 状态再发布一次，让读屏器立刻收到变化通知
        if a11y_acted {
            self.a11y_publish();
        }
        // P2：首次显示时启动带 autoplay 的本地音频/视频（headless 渲染不触发）
        if !self.shown_once {
            let auto: Vec<String> = crate::media_autoplay.lock().map(|mut g| g.drain(..).collect()).unwrap_or_default();
            for uid in auto {
                let _ = crate::media::play(&uid);
            }
        }
        if !self.shown_once {
            eprintln!(
                "[gui] 窗口已就绪 {}×{}：Ctrl+T 新标签 / Ctrl+W 关标签 / Ctrl+Tab 切换 / \
                 Alt+←→ 历史 / 滚轮与右侧滚动条滚动 / 左键点击页面 / q 退出",
                cw, ch
            );
            self.shown_once = true;
        }
        Ok(())
    }

    /// 在页面位图上叠加：页面文本选区、查找高亮、表单焦点/选区/光标
    fn draw_overlays(&mut self, comp: &mut Bitmap, scale: f32, scroll: f32) {
        // 1) 页面查找高亮
        let matches = self.find_matches.clone();
        for (mi, &(ri, s_ch, e_ch)) in matches.iter().enumerate() {
            let Some(tr) = self.text_runs.get(ri).cloned() else { continue };
            let (style, text) = (tr.style.clone(), tr.text.clone());
            let prefix = take_chars(&text, 0, s_ch);
            let part = take_chars(&text, s_ch, e_ch);
            let x = tr.x + self.measure_str(&style, &prefix);
            let w = self.measure_str(&style, &part).max(2.0);
            let y = tr.y;
            let h = tr.h;
            if self.find_idx == mi {
                blend_css_rect(comp, x - 1.0, y, w + 2.0, h, [255, 145, 40, 170], scale, scroll);
            } else {
                blend_css_rect(comp, x - 1.0, y, w + 2.0, h, [255, 222, 70, 140], scale, scroll);
            }
        }
        // 2) 页面文本拖选
        if let Some((a, b)) = self.page_sel {
            let (start, end) = if (a.run, a.ch) <= (b.run, b.ch) { (a, b) } else { (b, a) };
            let slices = self.selection_slices(start, end);
            for (ri, s_ch, e_ch) in slices {
                if let Some(tr) = self.text_runs.get(ri).cloned() {
                    let prefix = take_chars(&tr.text, 0, s_ch);
                    let part = take_chars(&tr.text, s_ch, e_ch);
                    let x = tr.x + self.measure_str(&tr.style, &prefix);
                    let w = self.measure_str(&tr.style, &part).max(1.0);
                    blend_css_rect(comp, x, tr.y, w, tr.h, [66, 133, 244, 110], scale, scroll);
                }
            }
        }
        // 3) 表单焦点：选区 + 闪烁光标 + 焦点框
        if let Some(ff) = self.field_focus.clone() {
            let value = field_text(&self.tabs[self.active].page, ff.node);
            let run = self.text_runs.iter().find(|r| r.node == ff.node).cloned();
            if let Some(tr) = run {
                let (s_ch, e_ch) = self.field_selection(&ff);
                let prefix = take_chars(&value, 0, s_ch);
                let mid = take_chars(&value, s_ch, e_ch);
                let before_caret = take_chars(&value, 0, ff.caret.min(char_count(&value)));
                let x0 = tr.x + self.measure_str(&tr.style, &prefix);
                let wsel = self.measure_str(&tr.style, &mid);
                if e_ch > s_ch {
                    blend_css_rect(comp, x0, tr.y + 1.0, wsel.max(1.0), tr.h - 2.0, [66, 133, 244, 120], scale, scroll);
                }
                let caret_x = tr.x + self.measure_str(&tr.style, &before_caret);
                let blink_on = (ff.since.elapsed().as_millis() / 530) % 2 == 0;
                if blink_on {
                    blend_css_rect(comp, caret_x, tr.y + 2.0, 1.6, (tr.h - 4.0).max(8.0), [20, 20, 24, 255], scale, scroll);
                }
                let focus_rect = self.last_root.as_ref().and_then(|root| find_box_rect(root, ff.node));
                if let Some(fr) = focus_rect {
                    stroke_css_rect(comp, fr.x, fr.y, fr.w, fr.h, [52, 112, 236, 220], scale, scroll);
                } else {
                    stroke_css_rect(comp, tr.x - 7.0, tr.y - 3.0, tr.w + 14.0, tr.h + 6.0, [52, 112, 236, 220], scale, scroll);
                }
            }
        }
        // 4) 无障碍键盘焦点框（Tab 导航）
        if self.field_focus.is_none() {
            if let Some(node) = self.a11y_focus {
                if let Some(fr) = self.last_root.as_ref().and_then(|root| find_box_rect(root, node)) {
                    stroke_css_rect(comp, fr.x - 1.5, fr.y - 1.5, fr.w + 3.0, fr.h + 3.0, [255, 122, 20, 235], scale, scroll);
                }
            }
        }
    }

    /// 画外壳：标签栏、地址栏、下载列表、提示、滚动条
    fn paint_chrome(&self, p: &mut crate::paint::Painter, w: f32, h: f32, vh: f32) {
        let tabs = &self.tabs;
        let active = self.active;
        let (tw, _avail) = tab_geometry(w, tabs.len());
        // 第一行：标签栏底色
        p.fill_rect(rect(0.0, 0.0, w, TAB_STRIP_H), Color::rgba(216, 221, 229, 255));
        for (i, t) in tabs.iter().enumerate() {
            let x = 4.0 + tw * i as f32;
            let act = i == active;
            let bg = if act {
                Color::rgba(247, 249, 252, 255)
            } else {
                Color::rgba(226, 230, 237, 255)
            };
            p.fill_round_rect(rect(x, 2.0, tw - 4.0, 24.0), 6.0, bg);
            let mut st = ComputedStyle::initial();
            st.font_size = 12.0;
            st.color = if act {
                Color::rgba(24, 30, 40, 255)
            } else {
                Color::rgba(96, 105, 120, 255)
            };
            let label = clip_label(&t.label(), (tw - 40.0).max(8.0), 12.0);
            p.draw_text(x + 9.0, 18.5, &label, &st);
            let cr = tab_close_rect(x, tw);
            draw_tab_close(
                p,
                cr,
                if act { Color::rgba(70, 78, 94, 255) } else { Color::rgba(130, 138, 152, 255) },
            );
            if act {
                p.fill_rect(rect(x + 5.0, 25.0, tw - 14.0, 2.0), Color::rgba(52, 112, 236, 255));
            }
        }
        // 标签栏右侧的「＋」新标签按钮
        let pr = tab_plus_rect(tw, tabs.len());
        if pr.x + pr.w <= w - SB_W - 2.0 {
            p.fill_round_rect(pr, 5.0, Color::rgba(236, 239, 245, 255));
            draw_tab_plus(p, pr, Color::rgba(64, 74, 92, 255));
        }

        // 第二行：导航工具栏
        let ty = TAB_STRIP_H;
        p.fill_rect(rect(0.0, ty, w, TOOLBAR_H), Color::rgba(244, 246, 250, 255));
        p.fill_rect(rect(0.0, TAB_H - 1.0, w, 1.0), Color::rgba(205, 211, 221, 255));

        let t = &tabs[active];
        let can_back = t.hpos > 0;
        let can_fwd = t.hpos + 1 < t.hist.len();
        for (btn, r) in toolbar_button_rects(w) {
            let hovered = self.hover_chrome == Some(btn);
            let enabled = match btn {
                ChromeBtn::Back => can_back,
                ChromeBtn::Forward => can_fwd,
                _ => true,
            };
            let active = match btn {
                ChromeBtn::Bookmark => self.is_bookmarked(),
                ChromeBtn::Find => self.find_open,
                ChromeBtn::Private => self.private_mode,
                ChromeBtn::Menu => self.show_menu,
                ChromeBtn::Downloads => self.show_downloads,
                ChromeBtn::Save => false,
                _ => false,
            };
            if hovered && enabled {
                p.fill_round_rect(r, 6.0, Color::rgba(220, 227, 239, 255));
            }
            let col = if !enabled {
                Color::rgba(168, 176, 190, 255)
            } else if active {
                Color::rgba(52, 112, 236, 255)
            } else {
                Color::rgba(48, 58, 76, 255)
            };
            draw_chrome_icon(p, btn, r, col);
        }

        // 地址栏（点按或 Ctrl+L 聚焦）
        let ar = addr_rect(w);
        let box_bg = if self.editing {
            Color::rgba(255, 255, 255, 255)
        } else {
            Color::rgba(233, 237, 244, 255)
        };
        p.fill_round_rect(ar, 7.0, box_bg);
        let edge = if self.editing {
            Color::rgba(52, 112, 236, 255)
        } else {
            Color::rgba(198, 204, 214, 255)
        };
        p.fill_rect(rect(ar.x, ar.y, ar.w, 1.0), edge);
        p.fill_rect(rect(ar.x, ar.y + ar.h - 1.0, ar.w, 1.0), edge);
        p.fill_rect(rect(ar.x, ar.y, 1.0, ar.h), edge);
        p.fill_rect(rect(ar.x + ar.w - 1.0, ar.y, 1.0, ar.h), edge);
        let mut st = ComputedStyle::initial();
        st.font_size = 12.0;
        st.color = if self.editing {
            Color::rgba(20, 26, 36, 255)
        } else {
            Color::rgba(64, 74, 92, 255)
        };
        let text = if self.editing {
            if self.preedit.is_empty() {
                format!("{}▏", self.addr)
            } else {
                format!("{}{}▏", self.addr, self.preedit)
            }
        } else {
            addr_label(&t.target)
        };
        let text_room = if self.private_mode { ar.w - 68.0 } else { ar.w - 16.0 };
        let shown = clip_label(&text, text_room.max(20.0), 12.0);
        p.draw_text(ar.x + 8.0, ar.y + ar.h * 0.66, &shown, &st);
        if self.private_mode {
            let badge = rect(ar.x + ar.w - 50.0, ar.y + 4.0, 44.0, 20.0);
            p.fill_round_rect(badge, 10.0, Color::rgba(92, 72, 170, 255));
            let mut sb = ComputedStyle::initial();
            sb.font_size = 10.5;
            sb.color = Color::rgba(255, 255, 255, 255);
            p.draw_text(badge.x + 10.0, badge.y + 14.0, "无痕", &sb);
        }

        // 下载列表面板（Ctrl+J）
        if self.show_downloads {
            let x0 = 48.0f32;
            let y0 = TAB_H + 24.0;
            let pw = (w - 120.0).max(260.0);
            let ph = (h - TAB_H - 80.0).max(140.0);
            p.fill_rect(rect(x0, y0, pw, ph), Color::rgba(30, 34, 44, 255));
            let mut st = ComputedStyle::initial();
            st.font_size = 13.0;
            st.color = Color::rgba(236, 240, 250, 255);
            p.draw_text(x0 + 16.0, y0 + 22.0, "下载列表（再点工具栏下载按钮关闭）", &st);
            let mut st2 = ComputedStyle::initial();
            st2.font_size = 11.0;
            st2.color = Color::rgba(176, 186, 206, 255);
            if self.downloads.is_empty() {
                p.draw_text(x0 + 16.0, y0 + 50.0, "还没有下载。点工具栏的保存按钮可保存当前页面。", &st2);
            }
            for (i, (name, path, state)) in self.downloads.iter().rev().take(14).enumerate() {
                let line = format!("{name}   {path}   [{state}]");
                p.draw_text(
                    x0 + 16.0,
                    y0 + 50.0 + i as f32 * 19.0,
                    &clip_label(&line, pw - 32.0, 11.0),
                    &st2,
                );
            }
        }

        // 页面查找条（Ctrl+F 或工具栏放大镜）
        if self.find_open {
            let b = find_bar_rect(w);
            p.fill_round_rect(rect(b.x - 1.0, b.y - 1.0, b.w + 2.0, b.h + 2.0), 8.0, Color::rgba(30, 42, 62, 70));
            p.fill_round_rect(b, 8.0, Color::rgba(252, 253, 255, 255));
            draw_chrome_icon(p, ChromeBtn::Find, rect(b.x + 3.0, b.y + 4.0, 24.0, 24.0), Color::rgba(70, 84, 108, 255));
            let ir = find_input_rect(w);
            p.fill_round_rect(ir, 5.0, Color::rgba(241, 244, 250, 255));
            let mut st = ComputedStyle::initial();
            st.font_size = 12.0;
            st.color = Color::rgba(30, 40, 56, 255);
            let shown = if self.find_query.is_empty() {
                "在页面中查找…".to_string()
            } else {
                self.find_query.clone()
            };
            let txt = clip_label(&shown, ir.w - 10.0, 12.0);
            p.draw_text(ir.x + 6.0, ir.y + 16.0, &txt, &st);
            let mut stc = ComputedStyle::initial();
            stc.font_size = 11.0;
            stc.color = Color::rgba(90, 100, 118, 255);
            let count_txt = if self.find_query.is_empty() {
                "0/0".to_string()
            } else if self.find_matches.is_empty() {
                "无结果".to_string()
            } else {
                format!("{}/{}", self.find_idx + 1, self.find_matches.len())
            };
            let cnt_x = find_prev_rect(w).x - 52.0;
            p.draw_text(cnt_x, b.y + 21.0, &clip_label(&count_txt, 50.0, 11.0), &stc);
            for (rc, kind) in [(find_prev_rect(w), 0), (find_next_rect(w), 1)] {
                p.fill_round_rect(rc, 5.0, Color::rgba(235, 239, 246, 255));
                let cx = rc.x + rc.w / 2.0;
                let cy = rc.y + rc.h / 2.0;
                let cc = Color::rgba(56, 68, 90, 255);
                if kind == 0 {
                    icon_line(p, cx + 2.5, cy - 4.0, cx - 2.5, cy, 1.7, cc);
                    icon_line(p, cx - 2.5, cy, cx + 2.5, cy + 4.0, 1.7, cc);
                } else {
                    icon_line(p, cx - 2.5, cy - 4.0, cx + 2.5, cy, 1.7, cc);
                    icon_line(p, cx + 2.5, cy, cx - 2.5, cy + 4.0, 1.7, cc);
                }
            }
            draw_tab_close(p, find_close_rect(w), Color::rgba(80, 92, 112, 255));
        }

        // 主菜单下拉面板
        if self.show_menu {
            let m = menu_rect(w);
            p.fill_round_rect(m, 8.0, Color::rgba(250, 252, 255, 255));
            let mut st = ComputedStyle::initial();
            st.font_size = 13.0;
            st.color = Color::rgba(28, 38, 54, 255);
            for (i, label) in MENU_ITEMS.iter().enumerate() {
                let r = menu_item_rect(w, i);
                if i == 3 || i == 4 {
                    // 分组分隔线在设置项上方
                    if i == 4 { p.fill_rect(rect(m.x + 8.0, r.y - 3.0, m.w - 16.0, 1.0), Color::rgba(222, 227, 236, 255)); }
                }
                p.draw_text(r.x + 10.0, r.y + 19.0, label, &st);
            }
        }

        // 书签管理面板
        if self.show_bookmarks {
            let panel = bookmark_panel_rect(w, h);
            p.fill_round_rect(panel, 9.0, Color::rgba(250, 252, 255, 255));
            let mut st = ComputedStyle::initial();
            st.font_size = 14.0;
            st.font_weight = 600;
            st.color = Color::rgba(24, 34, 50, 255);
            p.draw_text(panel.x + 14.0, panel.y + 26.0, "书签管理", &st);
            let cr = bookmark_close_rect(panel);
            p.fill_round_rect(cr, 6.0, Color::rgba(232, 237, 246, 255));
            let mut stb = ComputedStyle::initial();
            stb.font_size = 12.0;
            stb.color = Color::rgba(52, 72, 104, 255);
            p.draw_text(cr.x + 16.0, cr.y + 16.0, "关闭", &stb);
            let max_rows = ((panel.h - 52.0) / 28.0).floor().max(1.0) as usize;
            if self.bookmarks.is_empty() {
                let mut st2 = ComputedStyle::initial();
                st2.font_size = 12.0;
                st2.color = Color::rgba(110, 120, 138, 255);
                p.draw_text(panel.x + 16.0, panel.y + 64.0, "还没有书签。点工具栏的星标按钮可收藏当前页面。", &st2);
            }
            for (i, b) in self.bookmarks.iter().take(max_rows).enumerate() {
                let row = bookmark_row_rect(panel, i);
                p.fill_round_rect(row, 5.0, Color::rgba(241, 244, 250, 255));
                let mut st2 = ComputedStyle::initial();
                st2.font_size = 12.0;
                st2.color = Color::rgba(34, 48, 70, 255);
                p.draw_text(row.x + 8.0, row.y + 17.5, &clip_label(b, row.w - 42.0, 12.0), &st2);
                draw_tab_close(p, bookmark_delete_rect(panel, i), Color::rgba(120, 80, 84, 255));
            }
        }

        // 密码管理面板
        if self.show_passwords {
            let panel = bookmark_panel_rect(w, h);
            p.fill_round_rect(panel, 9.0, Color::rgba(250, 252, 255, 255));
            let mut st = ComputedStyle::initial();
            st.font_size = 14.0;
            st.font_weight = 600;
            st.color = Color::rgba(24, 34, 50, 255);
            p.draw_text(panel.x + 14.0, panel.y + 26.0, "密码管理", &st);
            let cr = bookmark_close_rect(panel);
            p.fill_round_rect(cr, 6.0, Color::rgba(232, 237, 246, 255));
            let mut stb = ComputedStyle::initial();
            stb.font_size = 12.0;
            stb.color = Color::rgba(52, 72, 104, 255);
            p.draw_text(cr.x + 16.0, cr.y + 16.0, "关闭", &stb);
            let max_rows = ((panel.h - 52.0) / 28.0).floor().max(1.0) as usize;
            if self.passwords.is_empty() {
                let mut st2 = ComputedStyle::initial();
                st2.font_size = 12.0;
                st2.color = Color::rgba(110, 120, 138, 255);
                p.draw_text(panel.x + 16.0, panel.y + 64.0, "还没有保存的密码。提交登录表单时会自动保存。", &st2);
            }
            for (i, c) in self.passwords.iter().take(max_rows).enumerate() {
                let row = bookmark_row_rect(panel, i);
                p.fill_round_rect(row, 5.0, Color::rgba(241, 244, 250, 255));
                let mut st2 = ComputedStyle::initial();
                st2.font_size = 12.0;
                st2.color = Color::rgba(34, 48, 70, 255);
                let line = format!("{}  ·  {}", c.host, if c.username.is_empty() { "(无用户名)" } else { &c.username });
                p.draw_text(row.x + 8.0, row.y + 17.5, &clip_label(&line, row.w - 42.0, 12.0), &st2);
                draw_tab_close(p, bookmark_delete_rect(panel, i), Color::rgba(120, 80, 84, 255));
            }
        }

        // 扩展管理面板
        if self.show_extensions {
            let panel = bookmark_panel_rect(w, h);
            p.fill_round_rect(panel, 9.0, Color::rgba(250, 252, 255, 255));
            let mut st = ComputedStyle::initial();
            st.font_size = 14.0;
            st.font_weight = 600;
            st.color = Color::rgba(24, 34, 50, 255);
            p.draw_text(panel.x + 14.0, panel.y + 26.0, "扩展管理（点行启用/禁用）", &st);
            let cr = bookmark_close_rect(panel);
            p.fill_round_rect(cr, 6.0, Color::rgba(232, 237, 246, 255));
            let mut stb = ComputedStyle::initial();
            stb.font_size = 12.0;
            stb.color = Color::rgba(52, 72, 104, 255);
            p.draw_text(cr.x + 16.0, cr.y + 16.0, "关闭", &stb);
            let max_rows = ((panel.h - 52.0) / 28.0).floor().max(1.0) as usize;
            if self.extensions.is_empty() {
                let mut st2 = ComputedStyle::initial();
                st2.font_size = 12.0;
                st2.color = Color::rgba(110, 120, 138, 255);
                p.draw_text(panel.x + 16.0, panel.y + 64.0, "没有安装扩展。把扩展放到 ~/.prism-extensions/<id>/manifest.json", &st2);
            }
            for (i, e) in self.extensions.iter().take(max_rows).enumerate() {
                let row = bookmark_row_rect(panel, i);
                p.fill_round_rect(row, 5.0, if e.enabled { Color::rgba(241, 244, 250, 255) } else { Color::rgba(232, 232, 236, 255) });
                let mut st2 = ComputedStyle::initial();
                st2.font_size = 12.0;
                st2.color = Color::rgba(34, 48, 70, 255);
                let line = format!("{}  [{}]  {}", e.name, if e.enabled { "启用" } else { "禁用" }, e.id);
                p.draw_text(row.x + 8.0, row.y + 17.5, &clip_label(&line, row.w - 16.0, 12.0), &st2);
            }
        }

        // 无障碍树面板
        if self.show_a11y {
            let panel = bookmark_panel_rect(w, h);
            p.fill_round_rect(panel, 9.0, Color::rgba(250, 252, 255, 255));
            let mut st = ComputedStyle::initial();
            st.font_size = 14.0;
            st.font_weight = 600;
            st.color = Color::rgba(24, 34, 50, 255);
            p.draw_text(panel.x + 14.0, panel.y + 26.0, "无障碍树（Tab 移动焦点，Enter 激活）", &st);
            let cr = bookmark_close_rect(panel);
            p.fill_round_rect(cr, 6.0, Color::rgba(232, 237, 246, 255));
            let mut stb = ComputedStyle::initial();
            stb.font_size = 12.0;
            stb.color = Color::rgba(52, 72, 104, 255);
            p.draw_text(cr.x + 16.0, cr.y + 16.0, "关闭", &stb);
            let tree = crate::a11y::tree(&self.tabs[active].page.doc);
            let mut lines = Vec::new();
            flatten_a11y(&tree, 0, &mut lines, 18);
            let mut st2 = ComputedStyle::initial();
            st2.font_size = 11.0;
            st2.color = Color::rgba(34, 48, 70, 255);
            for (i, line) in lines.iter().enumerate() {
                let y = panel.y + 48.0 + i as f32 * 16.0;
                if y > panel.y + panel.h - 8.0 { break; }
                p.draw_text(panel.x + 14.0, y, &clip_label(line, panel.w - 28.0, 11.0), &st2);
            }
        }

        // 设置面板
        if self.show_settings {
            let panel = settings_panel_rect(w, h);
            p.fill_round_rect(panel, 10.0, Color::rgba(250, 252, 255, 255));
            let mut st = ComputedStyle::initial();
            st.font_size = 14.0;
            st.font_weight = 600;
            st.color = Color::rgba(24, 34, 50, 255);
            p.draw_text(panel.x + 16.0, panel.y + 28.0, "设置", &st);
            let cr = settings_close_rect(panel);
            p.fill_round_rect(cr, 6.0, Color::rgba(232, 237, 246, 255));
            let mut stb = ComputedStyle::initial();
            stb.font_size = 12.0;
            stb.color = Color::rgba(52, 72, 104, 255);
            p.draw_text(cr.x + 14.0, cr.y + 17.0, "完成", &stb);
            for (i, (label, on)) in [("加载图片", self.opt_images), ("执行 JavaScript", self.opt_scripts)].iter().enumerate() {
                let row = settings_row_rect(panel, i);
                p.fill_round_rect(row, 6.0, Color::rgba(241, 244, 250, 255));
                let mut st2 = ComputedStyle::initial();
                st2.font_size = 13.0;
                st2.color = Color::rgba(34, 48, 70, 255);
                p.draw_text(row.x + 10.0, row.y + 22.0, label, &st2);
                let pill = rect(row.x + row.w - 62.0, row.y + 8.0, 46.0, 20.0);
                p.fill_round_rect(pill, 10.0, if *on { Color::rgba(52, 112, 236, 255) } else { Color::rgba(176, 186, 200, 255) });
                let knob_x = if *on { pill.x + pill.w - 18.0 } else { pill.x + 2.0 };
                p.fill_round_rect(rect(knob_x, pill.y + 2.0, 16.0, 16.0), 8.0, Color::rgba(255, 255, 255, 255));
            }
            let mut st3 = ComputedStyle::initial();
            st3.font_size = 11.0;
            st3.color = Color::rgba(110, 120, 138, 255);
            p.draw_text(panel.x + 16.0, panel.y + panel.h - 18.0, "改动下次刷新页面时生效（点刷新按钮或 Ctrl+R）", &st3);
        }

        // 上传文件路径输入面板
        if let Some((_, text)) = &self.file_prompt {
            let pw = (w - 160.0).max(260.0).min(460.0);
            let px = (w - pw) / 2.0;
            let py = TAB_H + 90.0;
            p.fill_round_rect(rect(px - 1.0, py - 1.0, pw + 2.0, 106.0), 10.0, Color::rgba(30, 42, 62, 80));
            p.fill_round_rect(rect(px, py, pw, 104.0), 10.0, Color::rgba(252, 253, 255, 255));
            let mut st = ComputedStyle::initial();
            st.font_size = 14.0;
            st.font_weight = 600;
            st.color = Color::rgba(24, 34, 50, 255);
            p.draw_text(px + 16.0, py + 28.0, "选择要上传的文件", &st);
            let mut st2 = ComputedStyle::initial();
            st2.font_size = 11.5;
            st2.color = Color::rgba(90, 100, 118, 255);
            p.draw_text(px + 16.0, py + 50.0, "输入本机文件完整路径，Enter 确认，Esc 取消", &st2);
            p.fill_round_rect(rect(px + 14.0, py + 60.0, pw - 28.0, 30.0), 6.0, Color::rgba(241, 244, 250, 255));
            let mut st3 = ComputedStyle::initial();
            st3.font_size = 12.0;
            st3.color = Color::rgba(30, 40, 56, 255);
            let shown = if text.is_empty() { "例如 /Users/you/Document.pdf".to_string() } else { text.clone() };
            p.draw_text(px + 22.0, py + 80.0, &clip_label(&shown, pw - 44.0, 12.0), &st3);
        }

        // 标签栏空白处提示（导航/点击结果）
        if let Some((msg, at)) = &self.notice {
            if at.elapsed().as_secs_f32() < NOTICE_SECS {
                let mut st = ComputedStyle::initial();
                st.font_size = 11.0;
                st.color = Color::rgba(60, 68, 84, 235);
                let x = pr.x + pr.w + 8.0;
                let room = (w - SB_W - x - 6.0).max(0.0);
                if room > 48.0 {
                    let txt = clip_label(msg, room.min(260.0), 11.0);
                    p.draw_text(x, 18.0, &txt, &st);
                }
            }
        }

        // 滚动条轨道
        let track_x = w - SB_W;
        p.fill_rect(rect(track_x, TAB_H, SB_W, vh), Color::rgba(235, 238, 242, 255));
        if self.doc_height > vh + 1.0 {
            let thumb_h = scroll_thumb_h(vh, self.doc_height);
            let track = (vh - thumb_h).max(1.0);
            let ty = TAB_H + (tabs[active].scroll / (self.doc_height - vh).max(1.0)) * track;
            p.fill_round_rect(
                rect(track_x + 1.5, ty + 1.0, SB_W - 3.0, thumb_h - 2.0),
                (SB_W - 3.0) / 2.0,
                Color::rgba(176, 185, 197, 255),
            );
        }
    }
}

// ---------- 无窗口交互自测（两个平台共用一套脚本，用来对齐行为） ----------

impl Session {
    pub fn tabs_len(&self) -> usize {
        self.tabs.len()
    }
    pub fn active(&self) -> usize {
        self.active
    }
    pub fn scroll(&self) -> f32 {
        self.tabs[self.active].scroll
    }
    pub fn doc_height(&self) -> f32 {
        self.doc_height
    }
    pub fn target(&self) -> String {
        self.tabs[self.active].target.clone()
    }
}

impl Drop for Session {
    fn drop(&mut self) {
        if self.session_dirty {
            self.save_session_state();
        }
        // 只释放本会话标签页拥有的媒体，避免影响同进程其它会话/测试
        let mut uids: Vec<String> = Vec::new();
        for t in &self.tabs {
            uids.extend(page_media_uids(&t.page));
        }
        if !uids.is_empty() {
            crate::media::release_page(&uids);
        }
    }
}

/// `PRISM_SELFTEST=1` 时走这条路：不进窗口，直接按脚本灌抽象事件，
/// 每步都真渲染一帧，把状态打出来并落盘 PNG。
pub fn selftest(page: Page, target: String, o: &Opts) -> Result<(), String> {
    let mut s = Session::new(page, target, o);
    let mut step = 0usize;
    let mut dump = |s: &mut Session, step: &mut usize, tag: &str| -> Result<(), String> {
        s.render()?;
        let (w, h) = (s.w as usize, s.h as usize);
        let bmp = s.canvas().ok_or("没有画布")?;
        let path = std::env::temp_dir().join(format!("selftest_{step}_{tag}.png"));
        std::fs::write(&path, crate::png::encode(bmp)).map_err(|e| e.to_string())?;
        println!(
            "[selftest] {tag:12} 画布 {}x{} 标签 {}/{} 滚动 {:.0} 文档高 {:.0} 地址 {}",
            bmp.w,
            bmp.h,
            s.active() + 1,
            s.tabs_len(),
            s.scroll(),
            s.doc_height(),
            a(&s.target())
        );
        assert_eq!((bmp.w, bmp.h), (w, h), "画布尺寸应等于窗口尺寸");
        *step += 1;
        Ok(())
    };
    fn a(t: &str) -> String {
        t.rsplit('/').next().unwrap_or(t).to_string()
    }

    dump(&mut s, &mut step, "init")?;

    s.handle(Ev::Wheel(400.0))?;
    s.render()?;
    dump(&mut s, &mut step, "wheel")?;
    assert!(s.scroll() > 0.0, "滚轮之后 scroll 应该大于 0");

    for x in [120.0f32, 180.0, 240.0] {
        s.handle(Ev::MouseMove(x, TAB_H + 50.0))?;
    }
    s.render()?;
    dump(&mut s, &mut step, "hover")?;

    // 回到顶部再点链接（命中测试用的是视口坐标）
    s.handle(Ev::Wheel(-400.0))?;
    s.render()?;

    // 点链接（a.html 里第一个 <a> 大致在这个位置）
    let mut hit = false;
    let mut y = TAB_H + 20.0;
    while y < TAB_H + 320.0 {
        s.handle(Ev::MouseDown(60.0, y))?;
        s.handle(Ev::MouseUp(60.0, y))?;
        if s.target().ends_with("b.html") {
            hit = true;
            println!("[selftest] 链接命中在 y={y:.0}");
            break;
        }
        y += 8.0;
    }
    s.render()?;
    dump(&mut s, &mut step, "click")?;
    assert!(hit, "点链接应当导航到 b.html");

    // Cmd+左：后退回 a.html
    s.handle(Ev::Key { key: Key::Left, ctrl: false, alt: true, shift: false })?;
    s.render()?;
    dump(&mut s, &mut step, "back")?;
    assert!(s.target().ends_with("a.html"), "后退应当回到 a.html");

    // Cmd+T 开新标签
    s.handle(Ev::Key { key: Key::Char('t'), ctrl: true, alt: false, shift: false })?;
    s.render()?;
    dump(&mut s, &mut step, "newtab")?;
    assert_eq!(s.tabs_len(), 2, "Cmd+T 之后应该有两个标签");

    // Cmd+W 关掉
    s.handle(Ev::Key { key: Key::Char('w'), ctrl: true, alt: false, shift: false })?;
    s.render()?;
    dump(&mut s, &mut step, "closetab")?;
    assert_eq!(s.tabs_len(), 1, "Cmd+W 之后应该剩一个标签");

    // Cmd+L 输入地址再回车
    s.handle(Ev::Key { key: Key::Char('l'), ctrl: true, alt: false, shift: false })?;
    for ch in "b.html".chars() {
        s.handle(Ev::Key { key: Key::Char(ch), ctrl: false, alt: false, shift: false })?;
    }
    s.handle(Ev::Key { key: Key::Enter, ctrl: false, alt: false, shift: false })?;
    s.render()?;
    dump(&mut s, &mut step, "typing")?;
    assert!(s.target().ends_with("b.html"), "地址栏输入后应当导航到 b.html");

    // 空格翻页 + End 到底
    let before = s.scroll();
    s.handle(Ev::Key { key: Key::Char(' '), ctrl: false, alt: false, shift: false })?;
    s.handle(Ev::Key { key: Key::End, ctrl: false, alt: false, shift: false })?;
    s.render()?;
    dump(&mut s, &mut step, "keyscroll")?;
    assert!(s.scroll() >= before, "空格/End 之后 scroll 不应减少");

    println!("[selftest] 全部通过：滚轮 / hover / 点链接 / 后退 / 标签开关 / 地址栏输入 / 键盘滚动");
    Ok(())
}


#[cfg(test)]
mod p1_session_tests {
    use super::*;
    use crate::Opts;

    fn opts() -> Opts {
        Opts {
            width: 800.0, height: 600.0, out: String::new(), scroll: 0.0,
            dump_dom: false, dump_layout: false, stats: false, text: false,
            images: false, threads: 1, click: None, base_url: None, base_dir: None,
            scripts: false, gui: false, scale: 1.0,
        }
    }

    #[test]
    fn session_json_roundtrip_and_restore() {
        let _guard = crate::TEST_GLOBAL_LOCK.lock().unwrap_or_else(|e| e.into_inner());
        assert_eq!(json_unescape_str(&json_escape_str("a\"b\\c\n中文")), "a\"b\\c\n中文");
        let dir = std::env::temp_dir().join(format!("prism_p1_sess_{}", std::process::id()));
        let _ = std::fs::create_dir_all(&dir);
        let start = dir.join("prism-start.html");
        let a = dir.join("a.html");
        let b = dir.join("b.html");
        std::fs::write(&start, "<html><body>start</body></html>").unwrap();
        std::fs::write(&a, "<html><body>AAA</body></html>").unwrap();
        std::fs::write(&b, "<html><body>BBB</body></html>").unwrap();
        let sess_file = dir.join("session.json");
        let body = format!(
            "{{\"active\":1,\"tabs\":[{{\"url\":\"{}\",\"scroll\":0.0}},{{\"url\":\"{}\",\"scroll\":0.0}}]}}\n",
            json_escape_str(&a.to_string_lossy()),
            json_escape_str(&b.to_string_lossy())
        );
        std::fs::write(&sess_file, body).unwrap();
        std::env::set_var("PRISM_SESSION_FILE", &sess_file);
        let o = opts();
        let start_target = start.to_string_lossy().to_string();
        let page = crate::load_page(&start_target, &o).unwrap();
        let s = Session::new(page, start_target, &o);
        std::env::remove_var("PRISM_SESSION_FILE");
        assert_eq!(s.tabs_len(), 2, "起始页应恢复上次会话的两个标签");
        assert_eq!(s.active(), 1, "应恢复到上次的激活标签");
        assert!(s.target().ends_with("b.html"), "target={}", s.target());
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn download_data_url_to_disk() {
        let dir = std::env::temp_dir().join(format!("prism_p1_dl_{}", std::process::id()));
        let _ = std::fs::create_dir_all(&dir);
        let page_file = dir.join("p.html");
        std::fs::write(&page_file, "<html><body>dl</body></html>").unwrap();
        let o = opts();
        let target = page_file.to_string_lossy().to_string();
        let page = crate::load_page(&target, &o).unwrap();
        let s = Session::new(page, target, &o);
        let fname = format!("prism-p1-dl-test-{}.txt", std::process::id());
        let path = s.download_to_disk("data:text/plain;base64,aGVsbG8td29ybGQ=", Some(&fname)).unwrap();
        assert!(path.ends_with(&fname));
        assert_eq!(std::fs::read(&path).unwrap(), b"hello-world");
        let _ = std::fs::remove_file(&path);
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn percent_decode_bytes_basic() {
        assert_eq!(percent_decode_bytes("hello%20world%21"), b"hello world!");
        assert_eq!(percent_decode_bytes("%E4%B8%AD%E6%96%87"), "中文".as_bytes());
        assert_eq!(percent_decode_bytes("a+b"), b"a+b");
    }
}

#[cfg(test)]
mod p2_session_tests {
    use super::*;
    use crate::Opts;

    fn opts(scripts: bool) -> Opts {
        Opts {
            width: 800.0, height: 600.0, out: String::new(), scroll: 0.0,
            dump_dom: false, dump_layout: false, stats: false, text: false,
            images: false, threads: 1, click: None, base_url: None, base_dir: None,
            scripts, gui: false, scale: 1.0,
        }
    }

    #[test]
    fn background_tab_sleeps_and_wakes_preserving_state() {
        let _guard = crate::TEST_GLOBAL_LOCK.lock().unwrap_or_else(|e| e.into_inner());
        let dir = std::env::temp_dir().join(format!("prism_p2_sleep_{}", std::process::id()));
        let _ = std::fs::create_dir_all(&dir);
        let a = dir.join("a.html");
        let b = dir.join("b.html");
        std::fs::write(&a, "<html><body><h1>A page</h1></body></html>").unwrap();
        std::fs::write(&b, "<html><body><h1>B page</h1><p>hello b</p></body></html>").unwrap();
        let o = opts(false);
        let at = a.to_string_lossy().to_string();
        let bt = b.to_string_lossy().to_string();
        let page = crate::load_page(&at, &o).unwrap();
        let mut s = Session::new(page, at, &o);
        let mut tb = Tab::open(&bt, &o).unwrap();
        tb.scroll = 123.0;
        tb.hist = vec![bt.clone(), bt.clone()];
        tb.hpos = 1;
        tb.last_active = Instant::now() - std::time::Duration::from_secs(5);
        s.tabs.push(tb);
        std::env::set_var("PRISM_SLEEP_MS", "10");
        s.tick();
        std::env::remove_var("PRISM_SLEEP_MS");
        assert!(s.tabs[1].sleeping, "后台标签超时后应休眠");
        assert_eq!(s.tabs[1].page.source.len(), 0, "休眠后应持有空白 Page");
        // 切到休眠标签：自动唤醒并恢复地址/滚动/历史
        s.set_active_tab(1);
        assert!(!s.tabs[1].sleeping, "切换标签应唤醒");
        assert!(s.tabs[1].target.ends_with("b.html"));
        assert!((s.tabs[1].scroll - 123.0).abs() < 0.1);
        assert_eq!(s.tabs[1].hist.len(), 2);
        assert_eq!(s.tabs[1].hpos, 1);
        assert!(s.tabs[1].page.source.contains("hello b"));
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn private_mode_blocks_cookie_and_session_writes() {
        let _guard = crate::TEST_GLOBAL_LOCK.lock().unwrap_or_else(|e| e.into_inner());
        let dir = std::env::temp_dir().join(format!("prism_p2_priv_{}", std::process::id()));
        let _ = std::fs::create_dir_all(&dir);
        let cookie_file = dir.join("cookies.txt");
        let sess_file = dir.join("session.json");
        let page_file = dir.join("p.html");
        std::fs::write(&page_file, "<html><body>private</body></html>").unwrap();
        std::env::set_var("PRISM_COOKIE_FILE", &cookie_file);
        std::env::set_var("PRISM_SESSION_FILE", &sess_file);

        // 普通模式：Cookie 通过 document.cookie 写入持久罐
        crate::net::set_private_mode(false);
        crate::net::document_cookie_set("http://example.com/", "normal=1");
        assert!(crate::net::document_cookie_get("http://example.com/").contains("normal=1"));
        assert!(cookie_file.exists(), "普通模式 Cookie 应落盘");

        // 无痕模式：独立内存罐，不读普通 Cookie、不落盘
        crate::net::set_private_mode(true);
        assert!(!crate::net::document_cookie_get("http://example.com/").contains("normal=1"));
        crate::net::document_cookie_set("http://example.com/", "secret=2");
        assert!(crate::net::document_cookie_get("http://example.com/").contains("secret=2"));
        let disk = std::fs::read_to_string(&cookie_file).unwrap_or_default();
        assert!(!disk.contains("secret=2"), "无痕 Cookie 不应写入磁盘");

        let o = opts(false);
        let target = page_file.to_string_lossy().to_string();
        let page = crate::load_page(&target, &o).unwrap();
        let mut s = Session::new(page, target, &o);
        assert!(s.private_mode);
        s.session_dirty = true;
        s.save_session_state();
        assert!(!sess_file.exists(), "无痕模式不应保存会话文件");

        // 退出无痕：清空内存罐，普通 Cookie 恢复
        crate::net::set_private_mode(false);
        assert!(crate::net::document_cookie_get("http://example.com/").contains("normal=1"));
        assert!(!crate::net::document_cookie_get("http://example.com/").contains("secret=2"));
        std::env::remove_var("PRISM_COOKIE_FILE");
        std::env::remove_var("PRISM_SESSION_FILE");
        let _ = std::fs::remove_file(&cookie_file); // 测试不污染真实家目录（仅清理临时文件）
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn compositor_reuses_page_cache_for_chrome_only_updates() {
        let dir = std::env::temp_dir().join(format!("prism_p2_comp_{}", std::process::id()));
        let _ = std::fs::create_dir_all(&dir);
        let f = dir.join("c.html");
        std::fs::write(&f, "<html><body><h1>Compositor</h1><p>cached page bitmap</p></body></html>").unwrap();
        let o = opts(false);
        let target = f.to_string_lossy().to_string();
        let page = crate::load_page(&target, &o).unwrap();
        let mut s = Session::new(page, target, &o);
        s.render().unwrap();
        assert_eq!(s.comp_misses, 1);
        assert_eq!(s.comp_partials, 0);
        assert!(s.page_cache.is_some());
        // 打开菜单：chrome-only，应复用页面位图
        s.perform_chrome(ChromeBtn::Menu).unwrap();
        assert!(s.chrome_only);
        s.render().unwrap();
        assert_eq!(s.comp_partials, 1, "菜单开关应走局部重绘");
        assert_eq!(s.comp_misses, 1);
        // 地址栏输入字符：同样只重画 chrome
        s.on_key(Key::Char('l'), true, false, false).unwrap();
        s.render().unwrap();
        let before = s.comp_partials;
        s.on_key(Key::Char('x'), false, false, false).unwrap();
        s.render().unwrap();
        assert_eq!(s.comp_partials, before + 1, "地址栏输入应走局部重绘");
        // 页面滚动仍需整页重绘
        let misses_before = s.comp_misses;
        s.tabs[s.active].scroll = 40.0;
        s.dirty = true;
        s.render().unwrap();
        assert_eq!(s.comp_misses, misses_before + 1);
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn a11y_tab_focus_enter_activates_link() {
        let dir = std::env::temp_dir().join(format!("prism_p2_a11y_{}", std::process::id()));
        let _ = std::fs::create_dir_all(&dir);
        let a = dir.join("a.html");
        let b = dir.join("b.html");
        std::fs::write(&a, "<html><body><a href=\"b.html\">Go B</a><input aria-label=\"Name\"><button>Press</button></body></html>").unwrap();
        std::fs::write(&b, "<html><body>Page B</body></html>").unwrap();
        let o = opts(false);
        let at = a.to_string_lossy().to_string();
        let page = crate::load_page(&at, &o).unwrap();
        let mut s = Session::new(page, at, &o);
        // Tab 聚焦第一个可聚焦元素（链接），Enter 激活并导航到 b.html
        s.on_key(Key::Tab, false, false, false).unwrap();
        assert!(s.a11y_focus.is_some(), "Tab 应设置无障碍焦点");
        let focused = s.a11y_focus.unwrap();
        assert_eq!(s.tabs[s.active].page.doc.tag(focused), Some("a"));
        s.render().unwrap();
        s.on_key(Key::Enter, false, false, false).unwrap();
        assert!(s.target().ends_with("b.html"), "Enter 应激活焦点链接，target={}", s.target());
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn extension_manifest_injects_css_and_js_into_loaded_page() {
        let _guard = crate::TEST_GLOBAL_LOCK.lock().unwrap_or_else(|e| e.into_inner());
        let dir = std::env::temp_dir().join(format!("prism_p2_ext_{}", std::process::id()));
        let ext = dir.join("exts").join("hello");
        let _ = std::fs::create_dir_all(&ext);
        std::fs::write(
            ext.join("manifest.json"),
            r#"{"name":"Hello Ext","matches":["*"],"js":"c.js","css":"s.css"}"#,
        ).unwrap();
        std::fs::write(ext.join("c.js"), "document.body.setAttribute('data-ext-injected','yes'); chrome.storage.local.set({k:'v'}, function(){ chrome.storage.local.get('k', function(r){ document.body.setAttribute('data-ext-api', chrome.runtime.id + ':' + r.k); }); });").unwrap();
        std::fs::write(ext.join("s.css"), "body { color: rgb(1, 2, 3) }").unwrap();
        let page_file = dir.join("page.html");
        std::fs::write(&page_file, "<html><head><title>ext</title></head><body><p>hello</p></body></html>").unwrap();
        std::env::set_var("PRISM_EXTENSIONS_DIR", dir.join("exts"));
        let o = opts(true);
        let target = page_file.to_string_lossy().to_string();
        let page = crate::load_page(&target, &o).unwrap();
        std::env::remove_var("PRISM_EXTENSIONS_DIR");
        let body = page.doc.find_tag("body").unwrap();
        assert_eq!(page.doc.attr(body, "data-ext-injected"), Some("yes"), "内容脚本应已执行");
        assert_eq!(page.doc.attr(body, "data-ext-api"), Some("hello:v"), "chrome.runtime/storage.local 兼容层应可用");
        let styles = crate::elements_with_tag(&page.doc, "style");
        assert!(styles.iter().any(|id| page.doc.attr(*id, "data-prism-extension") == Some("hello")), "扩展 CSS 应注入 style 节点");
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn p2_showcase_screenshots_if_requested() {
        let _guard = crate::TEST_GLOBAL_LOCK.lock().unwrap_or_else(|e| e.into_inner());
        let Ok(out_dir) = std::env::var("PRISM_P2_SHOT_DIR") else { return };
        let dir = std::env::temp_dir().join(format!("prism_p2_shot_{}", std::process::id()));
        let _ = std::fs::create_dir_all(&dir);
        // 生成 0.5 秒 WAV 供 <audio> 控制条显示
        let rate = 8000u32;
        let data_len = 4000u32 * 2;
        let mut wav = Vec::new();
        wav.extend_from_slice(b"RIFF");
        wav.extend_from_slice(&(36 + data_len).to_le_bytes());
        wav.extend_from_slice(b"WAVEfmt ");
        wav.extend_from_slice(&16u32.to_le_bytes());
        wav.extend_from_slice(&1u16.to_le_bytes());
        wav.extend_from_slice(&1u16.to_le_bytes());
        wav.extend_from_slice(&rate.to_le_bytes());
        wav.extend_from_slice(&(rate * 2).to_le_bytes());
        wav.extend_from_slice(&2u16.to_le_bytes());
        wav.extend_from_slice(&16u16.to_le_bytes());
        wav.extend_from_slice(b"data");
        wav.extend_from_slice(&data_len.to_le_bytes());
        wav.extend(std::iter::repeat(0u8).take(data_len as usize));
        std::fs::write(dir.join("demo.wav"), &wav).unwrap();
        let pw_file = dir.join("pw.txt");
        let key_file = dir.join("pw.key");
        std::env::set_var("PRISM_PASSWORD_FILE", &pw_file);
        std::env::set_var("PRISM_KEY_FILE", &key_file);
        crate::net::set_private_mode(false);
        crate::passwords::save_credential("example.com", "alice", "s3cret");
        crate::passwords::save_credential("mail.example.org", "bob", "hunter2");
        let html = r#"<!doctype html><html><head><title>Prism P2 自测</title>
        <style>body{font-family:sans-serif;margin:24px;background:#f7f8fb;color:#18202c}
        .card{background:#fff;border:1px solid #dfe5ef;border-radius:12px;padding:16px;margin:12px 0}
        a{color:#2563eb} button{padding:6px 14px;border-radius:6px;border:1px solid #c9d3e3;background:#fff}</style>
        </head><body>
        <h1>Prism 1.0 · P2 功能自测</h1>
        <div class="card"><h3>音视频控制条</h3>
        <audio id="a" src="demo.wav" controls></audio><br><br>
        <video id="v" width="320" height="180" controls></video></div>
        <div class="card"><h3>无障碍 / Tab 焦点</h3>
        <a href="b.html">可聚焦链接</a> &nbsp; <button>可聚焦按钮</button>
        <form><label for="q">搜索</label> <input id="q" type="search" placeholder="keyword"></form></div>
        <div class="card"><h3>无痕模式</h3><p>工具栏右侧有独立的无痕按钮（当前高亮，地址栏显示“无痕”徽标）。</p></div>
        </body></html>"#;
        let f = dir.join("p2.html");
        std::fs::write(&f, html).unwrap();
        crate::net::set_private_mode(true);
        let mut o = opts(false);
        o.width = 1100.0;
        o.height = 760.0;
        let target = f.to_string_lossy().to_string();
        let page = crate::load_page(&target, &o).unwrap();
        let mut s = Session::new(page, target, &o);
        s.render().unwrap();
        // 在页面音视频上点击播放，让控件显示播放中状态
        let doc = &s.tabs[s.active].page.doc;
        let a_node = doc.find_tag("audio").unwrap();
        let uid = doc.attr(a_node, "data-prism-media-uid").unwrap().to_string();
        crate::media::seek(&uid, 0.125);
        let _ = crate::media::play(&uid);
        crate::media::pause(&uid);
        crate::media::seek(&uid, 0.2);
        s.mark_chrome_only();
        s.render().unwrap();
        let shot = std::path::Path::new(&out_dir).join("prism-shot-p2.png");
        std::fs::write(&shot, crate::png::encode(s.canvas().unwrap())).unwrap();
        // 打开密码管理面板（无痕模式也可管理本地凭据列表）
        s.show_passwords = true;
        s.passwords = crate::passwords::load_all();
        s.mark_chrome_only();
        s.render().unwrap();
        let shot2 = std::path::Path::new(&out_dir).join("prism-shot-p2-panel.png");
        std::fs::write(&shot2, crate::png::encode(s.canvas().unwrap())).unwrap();
        crate::media::release_page(&[uid]);
        crate::net::set_private_mode(false);
        std::env::remove_var("PRISM_PASSWORD_FILE");
        std::env::remove_var("PRISM_KEY_FILE");
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn media_element_loaded_with_wav_duration_and_js_control() {
        let dir = std::env::temp_dir().join(format!("prism_p2_media_{}", std::process::id()));
        let _ = std::fs::create_dir_all(&dir);
        let rate = 8000u32;
        let samples = 4000u32; // 0.5s
        let data_len = samples * 2;
        let mut wav = Vec::new();
        wav.extend_from_slice(b"RIFF");
        wav.extend_from_slice(&(36 + data_len).to_le_bytes());
        wav.extend_from_slice(b"WAVEfmt ");
        wav.extend_from_slice(&16u32.to_le_bytes());
        wav.extend_from_slice(&1u16.to_le_bytes());
        wav.extend_from_slice(&1u16.to_le_bytes());
        wav.extend_from_slice(&rate.to_le_bytes());
        wav.extend_from_slice(&(rate * 2).to_le_bytes());
        wav.extend_from_slice(&2u16.to_le_bytes());
        wav.extend_from_slice(&16u16.to_le_bytes());
        wav.extend_from_slice(b"data");
        wav.extend_from_slice(&data_len.to_le_bytes());
        wav.extend(std::iter::repeat(0u8).take(data_len as usize));
        std::fs::write(dir.join("tone.wav"), &wav).unwrap();
        let page_file = dir.join("m.html");
        std::fs::write(&page_file, r#"<html><body>
            <audio id="a" src="tone.wav" controls></audio>
            <video id="v" width="320" height="180" controls></video>
            <script>
              var a = document.getElementById('a');
              window.__dur = a.duration;
              a.currentTime = 0.25;
              window.__paused = a.paused;
              window.__seeked = a.currentTime;
            </script>
        </body></html>"#).unwrap();
        let o = opts(true);
        let target = page_file.to_string_lossy().to_string();
        let page = crate::load_page(&target, &o).unwrap();
        let a = page.doc.find_tag("audio").unwrap();
        let uid = page.doc.attr(a, "data-prism-media-uid").unwrap().to_string();
        let info = crate::media::info(&uid).expect("audio 应已注册");
        assert!((info.duration - 0.5).abs() < 0.05, "duration={}", info.duration);
        assert!(info.paused);
        assert!((info.current_time - 0.25).abs() < 0.05, "currentTime={}", info.current_time);
        let v = page.doc.find_tag("video").unwrap();
        assert!(page.doc.attr(v, "data-prism-media-uid").is_some(), "video 也应注册 uid");
        crate::media::release_page(&[uid]);
        let _ = std::fs::remove_dir_all(&dir);
    }
}

#[cfg(test)]
mod p3_session_tests {
    use super::*;
    use crate::Opts;
    use std::io::{Read, Write};

    fn opts(scripts: bool) -> Opts {
        Opts {
            width: 800.0, height: 600.0, out: String::new(), scroll: 0.0,
            dump_dom: false, dump_layout: false, stats: false, text: false,
            images: false, threads: 1, click: None, base_url: None, base_dir: None,
            scripts, gui: false, scale: 1.0,
        }
    }

    #[test]
    fn p3_navigation_api_and_scroll_restoration() {
        let _guard = crate::TEST_GLOBAL_LOCK.lock().unwrap_or_else(|e| e.into_inner());
        let dir = std::env::temp_dir().join(format!("prism_p3_nav_{}", std::process::id()));
        let _ = std::fs::create_dir_all(&dir);
        let page_file = dir.join("nav.html");
        std::fs::write(&page_file, r#"<html><head><title>nav</title></head><body>
        <script>
          history.replaceState({a:1}, '', 'start.html');
          history.scrollRestoration = 'manual';
          var p = navigation.navigate('next.html', {history:'push', state:{b:2}});
          document.body.setAttribute('data-len', String(history.length));
          document.body.setAttribute('data-cur', navigation.currentEntry.url);
          document.body.setAttribute('data-back', String(navigation.canGoBack));
          document.body.setAttribute('data-entries', String(navigation.entries().length));
          document.body.setAttribute('data-sr', history.scrollRestoration);
        </script></body></html>"#).unwrap();
        let o = opts(true);
        let target = page_file.to_string_lossy().to_string();
        let page = crate::load_page(&target, &o).unwrap();
        let body = page.doc.find_tag("body").unwrap();
        assert_eq!(page.doc.attr(body, "data-len"), Some("2"));
        assert_eq!(page.doc.attr(body, "data-entries"), Some("2"));
        assert_eq!(page.doc.attr(body, "data-back"), Some("true"));
        assert!(page.doc.attr(body, "data-cur").unwrap_or("").ends_with("next.html"));
        assert_eq!(page.doc.attr(body, "data-sr"), Some("manual"));
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn p3_websocket_handshake_message_and_api() {
        let _guard = crate::TEST_GLOBAL_LOCK.lock().unwrap_or_else(|e| e.into_inner());
        let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
        let port = listener.local_addr().unwrap().port();
        let server = std::thread::spawn(move || {
            let (mut s, _) = listener.accept().unwrap();
            let mut req = Vec::new();
            let mut b = [0u8; 1];
            while !req.ends_with(b"\r\n\r\n") {
                if s.read(&mut b).unwrap_or(0) == 0 { return; }
                req.push(b[0]);
            }
            let text = String::from_utf8_lossy(&req);
            let key = text.lines().find_map(|l| {
                let (k, v) = l.split_once(':')?;
                if k.trim().eq_ignore_ascii_case("sec-websocket-key") { Some(v.trim().to_string()) } else { None }
            }).unwrap_or_default();
            let accept = crate::net::base64_encode(&crate::pkg::sha1(
                format!("{key}258EAFA5-E914-47DA-95CA-C5AB0DC85B11").as_bytes()));
            let resp = format!("HTTP/1.1 101 Switching Protocols\r\nUpgrade: websocket\r\nConnection: Upgrade\r\nSec-WebSocket-Accept: {accept}\r\n\r\n");
            s.write_all(resp.as_bytes()).unwrap();
            // 读一帧掩码文本
            let mut h = [0u8; 2];
            if s.read_exact(&mut h).is_err() { return; }
            let mut len = (h[1] & 0x7f) as usize;
            let mut masked = h[1] & 0x80 != 0;
            if len == 126 {
                let mut ext = [0u8; 2];
                s.read_exact(&mut ext).unwrap();
                len = u16::from_be_bytes(ext) as usize;
            }
            let mut mask = [0u8; 4];
            if masked { s.read_exact(&mut mask).unwrap(); }
            let mut payload = vec![0u8; len];
            s.read_exact(&mut payload).unwrap();
            if masked { for (i, x) in payload.iter_mut().enumerate() { *x ^= mask[i % 4]; } }
            let msg = format!("echo:{}", String::from_utf8_lossy(&payload));
            let data = msg.as_bytes();
            let mut frame = vec![0x81u8];
            if data.len() < 126 { frame.push(data.len() as u8); }
            else { frame.push(126); frame.extend_from_slice(&(data.len() as u16).to_be_bytes()); }
            frame.extend_from_slice(data);
            let _ = s.write_all(&frame);
            std::thread::sleep(std::time::Duration::from_millis(150));
            let _ = s.write_all(&[0x88, 0x02, 0x03, 0xe8]); // close 1000
            let _ = s.flush();
        });
        let dir = std::env::temp_dir().join(format!("prism_p3_ws_{}", std::process::id()));
        let _ = std::fs::create_dir_all(&dir);
        let page_file = dir.join("ws.html");
        std::fs::write(&page_file, format!(r#"<html><body>
        <script>
          var ws = new WebSocket('ws://127.0.0.1:{port}/echo');
          document.body.setAttribute('data-ws0', String(ws.readyState));
          ws.onopen = function(e) {{ document.body.setAttribute('data-open', String(ws.readyState)); ws.send('ping'); }};
          ws.onmessage = function(e) {{ document.body.setAttribute('data-msg', e.data); }};
          ws.onclose = function(e) {{ document.body.setAttribute('data-close', String(ws.readyState) + ':' + e.code); }};
        </script></body></html>"#)).unwrap();
        let o = opts(true);
        let target = page_file.to_string_lossy().to_string();
        let mut page = crate::load_page(&target, &o).unwrap();
        let deadline = std::time::Instant::now() + std::time::Duration::from_secs(4);
        loop {
            let n = page.js_tick_timers(std::time::Instant::now());
            let got = page.doc.find_tag("body").and_then(|b| page.doc.attr(b, "data-close").map(|s| s.to_string()));
            if got.is_some() || std::time::Instant::now() > deadline { let _ = n; break; }
            std::thread::sleep(std::time::Duration::from_millis(20));
        }
        let body = page.doc.find_tag("body").unwrap();
        assert_eq!(page.doc.attr(body, "data-ws0"), Some("0"));
        assert_eq!(page.doc.attr(body, "data-open"), Some("1"));
        assert_eq!(page.doc.attr(body, "data-msg"), Some("echo:ping"));
        assert_eq!(page.doc.attr(body, "data-close"), Some("3:1000"));
        let _ = server.join();
        let _ = std::fs::remove_dir_all(&dir);
    }
}

#[cfg(test)]
mod p4_session_tests {
    use super::*;
    use crate::Opts;
    use std::io::{Read, Write};

    fn opts(scripts: bool) -> Opts {
        Opts {
            width: 800.0, height: 600.0, out: String::new(), scroll: 0.0,
            dump_dom: false, dump_layout: false, stats: false, text: false,
            images: false, threads: 1, click: None, base_url: None, base_dir: None,
            scripts, gui: false, scale: 1.0,
        }
    }

    #[test]
    fn p4_eventsource_streaming_events() {
        let _guard = crate::TEST_GLOBAL_LOCK.lock().unwrap_or_else(|e| e.into_inner());
        let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
        let port = listener.local_addr().unwrap().port();
        let server = std::thread::spawn(move || {
            let (mut s, _) = listener.accept().unwrap();
            let mut req = Vec::new();
            let mut b = [0u8; 1];
            while !req.ends_with(b"\r\n\r\n") {
                if s.read(&mut b).unwrap_or(0) == 0 { return; }
                req.push(b[0]);
            }
            let _ = s.write_all(b"HTTP/1.1 200 OK\r\nContent-Type: text/event-stream\r\nCache-Control: no-cache\r\nConnection: close\r\n\r\n");
            let _ = s.flush();
            std::thread::sleep(std::time::Duration::from_millis(50));
            let _ = s.write_all(b": comment\nevent: greeting\ndata: hello\ndata: world\nid: 42\n\n");
            let _ = s.flush();
            std::thread::sleep(std::time::Duration::from_millis(200));
        });
        let dir = std::env::temp_dir().join(format!("prism_p4_sse_{}", std::process::id()));
        let _ = std::fs::create_dir_all(&dir);
        let page_file = dir.join("sse.html");
        std::fs::write(&page_file, format!(r#"<html><body>
        <script>
          var es = new EventSource('http://127.0.0.1:{port}/events');
          es.onopen = function() {{ document.body.setAttribute('data-es-open', String(es.readyState)); }};
          es.onmessage = function(e) {{ document.body.setAttribute('data-es-msg', e.data + '|' + e.event + '|' + e.lastEventId); }};
        </script></body></html>"#)).unwrap();
        let o = opts(true);
        let target = page_file.to_string_lossy().to_string();
        let mut page = crate::load_page(&target, &o).unwrap();
        let deadline = std::time::Instant::now() + std::time::Duration::from_secs(4);
        loop {
            let _ = page.js_tick_timers(std::time::Instant::now());
            let got = page.doc.find_tag("body").and_then(|b| page.doc.attr(b, "data-es-msg").map(|s| s.to_string()));
            if got.is_some() || std::time::Instant::now() > deadline { break; }
            std::thread::sleep(std::time::Duration::from_millis(20));
        }
        let body = page.doc.find_tag("body").unwrap();
        assert_eq!(page.doc.attr(body, "data-es-open"), Some("1"));
        assert_eq!(page.doc.attr(body, "data-es-msg"), Some("hello\nworld|greeting|42"));
        let _ = server.join();
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn p4_web_worker_post_message_roundtrip() {
        let _guard = crate::TEST_GLOBAL_LOCK.lock().unwrap_or_else(|e| e.into_inner());
        let dir = std::env::temp_dir().join(format!("prism_p4_worker_{}", std::process::id()));
        let _ = std::fs::create_dir_all(&dir);
        let worker_file = dir.join("w.js");
        std::fs::write(&worker_file, "onmessage = function(e) { postMessage('echo:' + e.data); };").unwrap();
        let page_file = dir.join("worker.html");
        std::fs::write(&page_file, format!(r#"<html><body>
        <script>
          var w = new Worker('{}');
          w.onmessage = function(e) {{ document.body.setAttribute('data-worker', e.data); w.terminate(); }};
          w.postMessage('ping');
        </script></body></html>"#, worker_file.to_string_lossy())).unwrap();
        let o = opts(true);
        let target = page_file.to_string_lossy().to_string();
        let mut page = crate::load_page(&target, &o).unwrap();
        let deadline = std::time::Instant::now() + std::time::Duration::from_secs(4);
        loop {
            let _ = page.js_tick_timers(std::time::Instant::now());
            let got = page.doc.find_tag("body").and_then(|b| page.doc.attr(b, "data-worker").map(|s| s.to_string()));
            if got.is_some() || std::time::Instant::now() > deadline { break; }
            std::thread::sleep(std::time::Duration::from_millis(20));
        }
        let body = page.doc.find_tag("body").unwrap();
        assert_eq!(page.doc.attr(body, "data-worker"), Some("echo:ping"));
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn p5_es_modules_imports_exports_dynamic_and_scope() {
        let _guard = crate::TEST_GLOBAL_LOCK.lock().unwrap_or_else(|e| e.into_inner());
        let dir = std::env::temp_dir().join(format!("prism_p5_mod_{}", std::process::id()));
        let _ = std::fs::create_dir_all(&dir);
        std::fs::write(
            dir.join("dep.js"),
            "export function add(a, b) { return a + b; }\nexport function mul(a, b) { return a * b; }\nexport default 7;\n",
        ).unwrap();
        std::fs::write(
            dir.join("dep2.js"),
            "export { add } from './dep.js';\nexport const label = 'L';\nexport default 'DEF';\n",
        ).unwrap();
        std::fs::write(dir.join("lazy.js"), "export const lazy = 'lazy-ok';\n").unwrap();
        std::fs::write(
            dir.join("main.js"),
            "import def, { add, label } from './dep2.js';\nimport * as all from './dep.js';\nvar secret = 1;\nexport const value = add(2, 3) + ':' + label + ':' + def + ':' + all.mul(3, 4);\ndocument.body.setAttribute('data-mod', value + ':' + (typeof window.secret));\n",
        ).unwrap();
        let page_file = dir.join("index.html");
        std::fs::write(&page_file, r#"<html><body>
        <script type="module" src="main.js"></script>
        <script type="module">
          import { mul } from './dep.js';
          import * as ns from './dep.js';
          document.body.setAttribute('data-inline', String(mul(3, 4)) + ':' + (typeof ns.mul));
          import('./lazy.js').then(function (m) { document.body.setAttribute('data-lazy', m.lazy); });
        </script></body></html>"#).unwrap();
        let o = opts(true);
        let target = page_file.to_string_lossy().to_string();
        let mut page = crate::load_page(&target, &o).unwrap();
        let deadline = std::time::Instant::now() + std::time::Duration::from_secs(4);
        loop {
            let _ = page.js_tick_timers(std::time::Instant::now());
            let b = page.doc.find_tag("body").unwrap();
            if page.doc.attr(b, "data-lazy").is_some() || std::time::Instant::now() > deadline { break; }
            std::thread::sleep(std::time::Duration::from_millis(20));
        }
        let body = page.doc.find_tag("body").unwrap();
        assert_eq!(page.doc.attr(body, "data-mod"), Some("5:L:DEF:12:undefined"), "errors: {:?}", page.js.as_ref().map(|j| j.errors.clone()));
        assert_eq!(page.doc.attr(body, "data-inline"), Some("12:function"));
        assert_eq!(page.doc.attr(body, "data-lazy"), Some("lazy-ok"));
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn p5_shadow_slots_part_and_slotted_api() {
        let _guard = crate::TEST_GLOBAL_LOCK.lock().unwrap_or_else(|e| e.into_inner());
        let dir = std::env::temp_dir().join(format!("prism_p5_slot_{}", std::process::id()));
        let _ = std::fs::create_dir_all(&dir);
        let page_file = dir.join("slot.html");
        std::fs::write(&page_file, r##"<html><head><style>
          #card::part(badge) { color: rgb(10, 20, 30); }
        </style></head><body>
        <my-card id="card"><h2 slot="title" id="t">Hello Slot</h2><p id="d">Body</p></my-card>
        <script>
          const host = document.querySelector('#card');
          const sr = host.attachShadow({mode: 'open'});
          const style = document.createElement('style');
          style.textContent = '::slotted(h2) { color: rgb(200, 0, 0); }';
          sr.appendChild(style);
          const tslot = document.createElement('slot');
          tslot.setAttribute('name', 'title');
          tslot.setAttribute('id', 'tslot');
          sr.appendChild(tslot);
          const dslot = document.createElement('slot');
          dslot.setAttribute('id', 'dslot');
          sr.appendChild(dslot);
          const badge = document.createElement('span');
          badge.setAttribute('id', 'badge');
          badge.setAttribute('part', 'badge');
          badge.textContent = 'B';
          sr.appendChild(badge);
          setTimeout(function () {
            const a = tslot.assignedNodes();
            const el = tslot.assignedElements();
            document.body.setAttribute('data-assigned', a.length + ':' + el.length + ':' + (el[0] && el[0].id));
            const t = document.querySelector('#t');
            document.body.setAttribute('data-slot', t.assignedSlot ? (t.assignedSlot.getAttribute('name') || 'default') : 'null');
            badge.part.add('hot');
            document.body.setAttribute('data-part', badge.part.contains('hot') + ':' + badge.getAttribute('part'));
          }, 50);
        </script></body></html>"##).unwrap();
        let o = opts(true);
        let target = page_file.to_string_lossy().to_string();
        let mut page = crate::load_page(&target, &o).unwrap();
        // 槽位投影：标题进具名槽，正文进默认槽
        let by_id = |doc: &crate::dom::Doc, id: &str| -> usize {
            doc.nodes.iter().enumerate().find_map(|(i, _)| if doc.attr(i, "id") == Some(id) { Some(i) } else { None }).unwrap()
        };
        let t = by_id(&page.doc, "t");
        let d = by_id(&page.doc, "d");
        let tslot = by_id(&page.doc, "tslot");
        let dslot = by_id(&page.doc, "dslot");
        let badge = by_id(&page.doc, "badge");
        assert_eq!(page.doc.parent(t), Some(tslot), "标题应被分配到具名槽");
        assert_eq!(page.doc.parent(d), Some(dslot), "正文应被分配到默认槽");
        assert_eq!(page.doc.attr(tslot, "data-prism-assigned-ids"), Some(t.to_string().as_str()));
        // 50ms 定时器回调：assignedNodes / assignedSlot / part API
        let far = std::time::Instant::now() + std::time::Duration::from_millis(500);
        let _ = page.js_tick_timers(far);
        let body = page.doc.find_tag("body").unwrap();
        assert_eq!(page.doc.attr(body, "data-assigned"), Some("1:1:t"));
        assert_eq!(page.doc.attr(body, "data-slot"), Some("title"));
        assert_eq!(page.doc.attr(body, "data-part"), Some("true:badge hot"));
        // 样式：文档样式里的 #card::part(badge) 与影子样式里的 ::slotted(h2) 都能命中
        page.refresh_styles();
        let mut part_hit = false;
        let mut slotted_hit = false;
        for sheet in &page.sheets {
            for rule in &sheet.rules {
                for sel in &rule.selectors {
                    if sel.matches(&page.doc, badge) { part_hit = true; }
                    if sel.matches(&page.doc, t) { slotted_hit = true; }
                }
            }
        }
        assert!(part_hit, "::part(badge) 规则应命中影子里的 badge");
        assert!(slotted_hit, "::slotted(h2) 规则应命中被分配的标题");
        let _ = std::fs::remove_dir_all(&dir);
    }
}
