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
        })
    }

    /// 只换页面，不动历史（后退/前进用）
    fn swap(&mut self, target: String, o: &Opts) -> Result<(), String> {
        let page = load_page(&target, o)?;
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

/// 书签文件：`~/.prism-bookmarks`，一行一个地址
fn bookmarks_path() -> std::path::PathBuf {
    let home = std::env::var("HOME").unwrap_or_else(|_| ".".into());
    std::path::Path::new(&home).join(".prism-bookmarks")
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

/// 把当前页面的原始 HTML 存到 `~/Downloads`，返回落盘路径。
fn save_page(tab: &Tab, title: &str) -> Result<String, String> {
    let home = std::env::var("HOME").unwrap_or_else(|_| ".".into());
    let dir = std::path::Path::new(&home).join("Downloads");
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
        let resp = crate::net::post_form(&base_url, body.as_bytes())?;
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
    Save,
    Downloads,
}

fn toolbar_button_rects(w: f32) -> [(ChromeBtn, Rect); 6] {
    let y = TAB_STRIP_H + 4.0;
    let bw = 30.0;
    let bh = 28.0;
    [
        (ChromeBtn::Back, rect(4.0, y, bw, bh)),
        (ChromeBtn::Forward, rect(38.0, y, bw, bh)),
        (ChromeBtn::Reload, rect(72.0, y, bw, bh)),
        (ChromeBtn::Home, rect(106.0, y, bw, bh)),
        (ChromeBtn::Save, rect(w - SB_W - 68.0, y, bw, bh)),
        (ChromeBtn::Downloads, rect(w - SB_W - 34.0, y, bw, bh)),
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
    let right = w - SB_W - 72.0;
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

/// 滑块高度：文档越长滑块越短，最少 26px
fn scroll_thumb_h(viewport: f32, doc_height: f32) -> f32 {
    if doc_height <= viewport {
        return viewport;
    }
    (viewport * viewport / doc_height).clamp(26.0, viewport)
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
}

impl Session {
    pub fn new(page: Page, target: String, o: &Opts) -> Session {
        let w = o.width.max(320.0);
        let h = o.height.max(240.0);
        let mut tabs = Vec::new();
        tabs.push(Tab { target, page, scroll: o.scroll, hist: Vec::new(), hpos: 0, loaded_at: Instant::now() });
        let t0 = tabs[0].target.clone();
        tabs[0].hist.push(t0.clone());
        Session {
            o: o.clone(),
            w,
            h,
            tabs,
            active: 0,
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
        }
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
            Ev::MouseUp(_, _) => self.drag_off = None,
            Ev::MouseMove(mx, my) => self.on_motion(mx, my),
            Ev::MouseDown(mx, my) => self.on_down(mx, my)?,
            Ev::Key { key, ctrl, alt, shift } => self.on_key(key, ctrl, alt, shift)?,
        }
        Ok(())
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

    fn on_down(&mut self, mx: f32, my: f32) -> Result<(), String> {
        // ---- 第一行：标签栏 ----
        if my < TAB_STRIP_H {
            let (tw, _) = tab_geometry(self.w, self.tabs.len());
            // 每个标签右侧的 × 关闭按钮优先于标签切换
            for i in 0..self.tabs.len() {
                let x = 4.0 + tw * i as f32;
                if hit_rect(tab_close_rect(x, tw), mx, my) {
                    self.close_tab(i);
                    return Ok(());
                }
            }
            if hit_rect(tab_plus_rect(tw, self.tabs.len()), mx, my) {
                self.new_tab()?;
                return Ok(());
            }
            if mx >= 4.0 && (mx - 4.0) / tw < self.tabs.len() as f32 {
                let idx = ((mx - 4.0) / tw) as usize;
                if idx != self.active && idx < self.tabs.len() {
                    self.active = idx;
                    self.dirty = true;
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
                self.editing = true;
                self.addr.clear();
                self.dirty = true;
            }
            return Ok(());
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
        // 页面点击：先看是不是链接，不是就交给 JS
        let px = mx;
        let py = my - TAB_H + self.tabs[self.active].scroll;
        let (vw, vh) = ((self.w - SB_W).max(120.0), (self.h - TAB_H).max(80.0));
        let mut popts = self.o.clone();
        popts.width = vw;
        popts.height = vh;
        popts.scroll = self.tabs[self.active].scroll;
        popts.base_url = self.tabs[self.active].page.base_url.clone();
        popts.base_dir = self.tabs[self.active].page.base_dir.clone();
        let tab = &mut self.tabs[self.active];
        let (r, _) = render_page(&tab.page.doc, &tab.page.sheets, &popts)?;
        let path = hit_path(&r.root, &tab.page.doc, px, py);
        drop(r);
        if path.is_empty() {
            eprintln!("[gui] 点击 ({px:.0},{py:.0}) 没命中元素");
            return Ok(());
        }
        let submit_like = crate::is_submit_control(&tab.page.doc, path[0])
            || crate::form_submit(&tab.page.doc, path[0]).is_some()
                && tab
                    .page
                    .doc
                    .tag(path[0])
                    .map(|t| t == "button" || t == "input")
                    .unwrap_or(false);
        if submit_like {
            match submit_form(tab, path[0], &self.o) {
                Ok(Some(desc)) => {
                    let addr = tab.target.clone();
                    self.notice(desc);
                    self.addr = addr;
                    self.dirty = true;
                }
                Ok(None) => {}
                Err(e) => self.notice(format!("提交失败: {e}")),
            }
            return Ok(());
        }
        if let Some(link) = find_link(tab, &path) {
            match tab.navigate(link.clone(), &self.o) {
                Ok(()) => {
                    self.notice(format!("导航 → {link}"));
                    self.dirty = true;
                }
                Err(e) => self.notice(format!("打开失败: {e}")),
            }
            return Ok(());
        }
        let tag = tab.page.doc.tag(path[0]).unwrap_or("?").to_string();
        let mut ls = tab.page.listeners.clone();
        let mut host = DocHost { doc: &mut tab.page.doc, logs: Vec::new(), errors: Vec::new() };
        {
            let mut it = js::Interp::new(&mut host);
            it.listeners = std::mem::take(&mut ls);
            it.dispatch(path[0], "click", &path);
            for e in &it.errors {
                eprintln!("[js] 错误: {e}");
            }
        }
        let logs = host.logs.clone();
        for l in logs.iter() {
            eprintln!("[js] 日志: {l}");
        }
        self.notice(format!("点击 <{tag}>，冒泡 {} 层", path.len()));
        self.dirty = true;
        Ok(())
    }

    fn new_tab(&mut self) -> Result<(), String> {
        let cur = self.tabs[self.active].target.clone();
        match Tab::open(&cur, &self.o) {
            Ok(t) => {
                self.tabs.push(t);
                self.active = self.tabs.len() - 1;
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
        self.tabs.remove(idx);
        if self.tabs.is_empty() {
            self.quit = true;
            return;
        }
        if idx < self.active {
            self.active -= 1;
        } else if idx == self.active {
            self.active = self.active.min(self.tabs.len() - 1);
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
                    self.notice("后退".into());
                    self.dirty = true;
                }
                Ok(false) => self.notice("已经到最早一页".into()),
                Err(e) => self.notice(format!("后退失败: {e}")),
            },
            ChromeBtn::Forward => match self.tabs[self.active].forward(&self.o) {
                Ok(true) => {
                    self.editing = false;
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
                        let name = path.rsplit('/').next().unwrap_or(&path).to_string();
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
        }
        Ok(())
    }

    /// 地址栏输入导航：先按原样试，失败再看当前页所在目录能不能解析（本地页面的相对路径）
    fn navigate_input(&mut self, t: String) -> Result<(), String> {
        let o = self.o.clone();
        let tab = &mut self.tabs[self.active];
        match tab.navigate(t.clone(), &o) {
            Ok(()) => return Ok(()),
            Err(first) => {
                if let Some(dir) = tab.page.base_dir.clone() {
                    let p = dir.join(&t);
                    if p.exists() {
                        if tab.navigate(p.to_string_lossy().to_string(), &o).is_ok() {
                            return Ok(());
                        }
                    }
                }
                Err(first)
            }
        }
    }

    fn on_key(&mut self, key: Key, ctrl: bool, alt: bool, shift: bool) -> Result<(), String> {
        if self.editing {
            match key {
                Key::Enter => {
                    let t = self.addr.trim().to_string();
                    self.editing = false;
                    self.preedit.clear();
                    if !t.is_empty() {
                        match self.navigate_input(t.clone()) {
                            Ok(()) => {
                                self.addr = t;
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
                    self.dirty = true;
                }
                Key::Backspace => {
                    if !self.preedit.is_empty() {
                        // 组字中退格：交给输入法处理，这里只清显示
                        self.preedit.clear();
                    } else {
                        self.addr.pop();
                    }
                    self.dirty = true;
                }
                Key::Tab => {}
                Key::Char(c) if !c.is_control() => {
                    self.preedit.clear();
                    self.addr.push(c);
                    self.dirty = true;
                }
                _ => {}
            }
            return Ok(());
        }
        let page = self.viewport * 0.9;
        let idx_tab = |c: char| c >= '1' && c <= '9';
        match key {
            Key::Esc => self.quit = true,
            Key::Char('q') if !ctrl && !alt => self.quit = true,
            Key::Char('l') if ctrl => {
                self.editing = true;
                self.addr.clear();
                self.dirty = true;
            }
            Key::Char('d') if ctrl => {
                let t = self.tabs[self.active].target.clone();
                match bookmarks_add(&t) {
                    Ok(n) => self.notice(format!("已加书签（共 {n} 条）")),
                    Err(e) => self.notice(format!("加书签失败: {e}")),
                }
            }
            Key::Char('b') if ctrl => {
                let cur = self.tabs[self.active].target.clone();
                match bookmark_next(&cur) {
                    Some(next) => match self.tabs[self.active].navigate(next.clone(), &self.o) {
                        Ok(()) => {
                            self.addr = next;
                            self.notice("下一个书签".into());
                            self.dirty = true;
                        }
                        Err(e) => self.notice(format!("打开失败: {e}")),
                    },
                    None => self.notice("还没有书签（Ctrl+D 添加）".into()),
                }
            }
            Key::Char('s') if ctrl => {
                let title = self.tabs[self.active].title_of();
                match save_page(&self.tabs[self.active], &title) {
                    Ok(path) => {
                        let name =
                            path.rsplit('/').next().unwrap_or(&path).to_string();
                        self.downloads.push((name, path.clone(), "已完成".into()));
                        self.notice(format!("已保存 {path}"));
                        self.dirty = true;
                    }
                    Err(e) => {
                        let t = self.tabs[self.active].title_of();
                        self.downloads.push((t, String::new(), format!("失败：{e}")));
                        self.notice(format!("保存失败: {e}"));
                    }
                }
            }
            Key::Char('j') if ctrl => {
                self.show_downloads = !self.show_downloads;
                self.dirty = true;
            }
            Key::Char('t') if ctrl => {
                let cur = self.tabs[self.active].target.clone();
                match Tab::open(&cur, &self.o) {
                    Ok(t) => {
                        self.tabs.push(t);
                        self.active = self.tabs.len() - 1;
                        self.dirty = true;
                    }
                    Err(e) => self.notice(format!("新标签失败: {e}")),
                }
            }
            Key::Char('w') if ctrl => {
                self.tabs.remove(self.active);
                if self.tabs.is_empty() {
                    self.quit = true;
                    return Ok(());
                }
                self.active = self.active.min(self.tabs.len() - 1);
                self.dirty = true;
            }
            Key::Tab if ctrl => {
                let n = self.tabs.len();
                self.active = if shift { (self.active + n - 1) % n } else { (self.active + 1) % n };
                self.dirty = true;
            }
            Key::Char(c) if ctrl && idx_tab(c) => {
                let idx = (c as u8 - b'1') as usize;
                let idx = if idx == 8 { self.tabs.len() - 1 } else { idx };
                if idx < self.tabs.len() {
                    self.active = idx;
                    self.dirty = true;
                }
            }
            Key::Left if alt || ctrl => match self.tabs[self.active].back(&self.o) {
                Ok(true) => {
                    self.notice("后退".into());
                    self.dirty = true;
                }
                Ok(false) => self.notice("已经到最早一页".into()),
                Err(e) => self.notice(format!("后退失败: {e}")),
            },
            Key::Backspace if !ctrl && !alt => match self.tabs[self.active].back(&self.o) {
                Ok(true) => {
                    self.notice("后退".into());
                    self.dirty = true;
                }
                Ok(false) => self.notice("已经到最早一页".into()),
                Err(e) => self.notice(format!("后退失败: {e}")),
            },
            Key::Right if alt || ctrl => match self.tabs[self.active].forward(&self.o) {
                Ok(true) => {
                    self.notice("前进".into());
                    self.dirty = true;
                }
                Ok(false) => self.notice("已经是最新一页".into()),
                Err(e) => self.notice(format!("前进失败: {e}")),
            },
            Key::PageDown | Key::Char(' ') if !ctrl && !alt => {
                self.tabs[self.active].scroll += page;
                self.dirty = true;
            }
            Key::PageUp => {
                let s = self.tabs[self.active].scroll - page;
                self.tabs[self.active].scroll = s.max(0.0);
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

    /// 每帧调用一次：判断 hover 动画是否需要继续重绘
    pub fn tick(&mut self) {
        if self.dirty {
            return;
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

    pub fn needs_render(&self) -> bool {
        self.dirty
    }

    /// 真正画一帧：页面 → 合成画布（标签栏 / 地址栏 / 滚动条 / 提示）
    pub fn render(&mut self) -> Result<(), String> {
        if !self.dirty {
            return Ok(());
        }
        let (w, h) = (self.w, self.h);
        let vw = (w - SB_W).max(120.0);
        let vh = (h - TAB_H).max(80.0);
        self.viewport = vh;
        let mut popts = self.o.clone();
        popts.width = vw;
        popts.height = vh;
        popts.base_url = self.tabs[self.active].page.base_url.clone();
        popts.base_dir = self.tabs[self.active].page.base_dir.clone();
        popts.scroll = self.tabs[self.active].scroll;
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

        // Retina：合成画布按 device px 分配，chrome 也按 device px 画
        let scale = if self.o.scale > 0.1 { self.o.scale } else { 1.0 };
        let (cw, ch) = ((w * scale).round() as usize, (h * scale).round() as usize);
        let mut comp = Bitmap::new(cw, ch, [244, 246, 249, 255]);
        blit(&mut comp, &r.bmp, 0, (TAB_H * scale).round() as usize);

        // 借用分离：画布和字体都是 self 的字段，先临时搬出来用完再放回
        let mut fonts = std::mem::replace(&mut self.fonts, crate::font::Fonts::empty());
        {
            let mut p = crate::paint::Painter::scaled(&mut comp, &mut fonts, 0.0, scale);
            self.paint_chrome(&mut p, w, h, vh);
        }
        self.fonts = fonts;

        self.canvas = Some(comp);
        self.dirty = false;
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
            if hovered && enabled {
                p.fill_round_rect(r, 6.0, Color::rgba(220, 227, 239, 255));
            }
            let col = if enabled {
                Color::rgba(48, 58, 76, 255)
            } else {
                Color::rgba(168, 176, 190, 255)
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
        let shown = clip_label(&text, ar.w - 16.0, 12.0);
        p.draw_text(ar.x + 8.0, ar.y + ar.h * 0.66, &shown, &st);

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

/// `PRISM_SELFTEST=1` 时走这条路：不进窗口，直接按脚本灌抽象事件，
/// 每步都真渲染一帧，把状态打出来并落盘 PNG。
pub fn selftest(page: Page, target: String, o: &Opts) -> Result<(), String> {
    let mut s = Session::new(page, target, o);
    let mut step = 0usize;
    let mut dump = |s: &mut Session, step: &mut usize, tag: &str| -> Result<(), String> {
        s.render()?;
        let (w, h) = (s.w as usize, s.h as usize);
        let bmp = s.canvas().ok_or("没有画布")?;
        let path = format!("/tmp/selftest_{step}_{tag}.png");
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
