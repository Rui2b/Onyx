//! 绘制/光栅层：把布局树画到 RGBA 画布上（矩形、圆角、边框、抗锯齿文字、图片）。

use crate::css::Color;
use crate::font::{Fonts, Glyph};
use crate::layout::{Flow, Kind, LayoutBox, LineBox, Rect, RunKind};
use crate::png::Bitmap;
use crate::style::{gradient_color_at, resolve_gradient_stops, ComputedStyle, FilterOp, FontStyle, Position};
use std::sync::atomic::{AtomicU32, Ordering};

/// 页面图片动画的时钟（毫秒）：由渲染入口设置，多线程分带绘制时各线程共享读
static ANIM_NOW_MS: AtomicU32 = AtomicU32::new(0);

pub fn set_anim_time(ms: f32) {
    ANIM_NOW_MS.store(ms.max(0.0).to_bits(), Ordering::Relaxed);
}

pub fn anim_time() -> f32 {
    f32::from_bits(ANIM_NOW_MS.load(Ordering::Relaxed))
}

pub struct Painter<'a> {
    pub bmp: &'a mut Bitmap,
    pub fonts: &'a mut Fonts,
    pub scroll_y: f32,
    pub clip: Rect,
    /// 画布在整页中的纵向起点（多线程分带绘制时，bmp 只是整页的一条横带）
    pub origin_y: usize,
    /// 画布在整页中的横向起点（离屏图层合成时，bmp 只是某个盒子的局部画布）
    pub origin_x: usize,
    /// 设备像素比：位图按 device px 画，布局仍是 CSS px（1.0 = 普通屏，2.0 = Retina）
    pub scale: f32,
    /// 祖先链上的 `perspective` 透视距离（3D transform 合成时用）
    pub persp: Option<f32>,
    /// 正在「普通子盒」遍历中：抑制重复跨层收集 z-index（只在层叠上下文根做一次提升）
    pub hoist_off: bool,
}

impl<'a> Painter<'a> {
    pub fn new(bmp: &'a mut Bitmap, fonts: &'a mut Fonts, scroll_y: f32) -> Self {
        Self::scaled(bmp, fonts, scroll_y, 1.0)
    }

    /// 按设备像素比创建（Retina 屏传 2.0）
    pub fn scaled(bmp: &'a mut Bitmap, fonts: &'a mut Fonts, scroll_y: f32, scale: f32) -> Self {
        let clip = Rect { x: 0.0, y: 0.0, w: bmp.w as f32, h: bmp.h as f32 };
        let scale = if scale > 0.1 { scale } else { 1.0 };
        Painter { bmp, fonts, scroll_y, clip, origin_y: 0, origin_x: 0, scale, persp: None, hoist_off: false }
    }

    fn blend(&mut self, sx: i32, sy: i32, c: Color, cov: f32) {
        // sx 是页面坐标，减掉 origin_x 才能落到局部画布上
        let lx = sx - self.origin_x as i32;
        if lx < 0 || lx >= self.bmp.w as i32 {
            return;
        }
        if sy < self.origin_y as i32 || sy >= (self.origin_y + self.bmp.h) as i32 {
            return;
        }
        let fx = sx as f32;
        let fy = sy as f32;
        if fx < self.clip.x || fy < self.clip.y || fx >= self.clip.right() || fy >= self.clip.bottom()
        {
            return;
        }
        let a = (cov.clamp(0.0, 1.0)) * (c.a as f32 / 255.0);
        if a <= 0.0 {
            return;
        }
        let ly = sy - self.origin_y as i32;
        if ly < 0 || ly >= self.bmp.h as i32 {
            return;
        }
        let i = (ly as usize * self.bmp.w + lx as usize) * 4;
        for k in 0..3 {
            let bg = self.bmp.data[i + k] as f32;
            let fg = [c.r, c.g, c.b][k] as f32;
            self.bmp.data[i + k] = (bg * (1.0 - a) + fg * a).round().clamp(0.0, 255.0) as u8;
        }
        let ba = self.bmp.data[i + 3] as f32;
        self.bmp.data[i + 3] = (ba * (1.0 - a) + 255.0 * a).round().clamp(0.0, 255.0) as u8;
    }

    pub fn fill_rect(&mut self, r: Rect, c: Color) {
        let s = self.scale;
        let d = Rect { x: r.x * s, y: r.y * s, w: r.w * s, h: r.h * s };
        self.fill_rect_inner(d, c);
    }

    /// 已经是 device px 坐标的实心矩形（内部用，避免二次缩放）
    fn fill_rect_inner(&mut self, r: Rect, c: Color) {
        if c.a == 0 || r.w <= 0.0 || r.h <= 0.0 {
            return;
        }
        let y0 = (r.y - self.scroll_y * self.scale).max(self.clip.y);
        let y1 = (r.bottom() - self.scroll_y * self.scale).min(self.clip.bottom());
        let x0 = r.x.max(self.clip.x).floor() as i32;
        let x1 = r.right().min(self.clip.right()).ceil() as i32;
        if y1 <= y0 || x1 <= x0 {
            return;
        }
        for sy in y0.floor() as i32..y1.ceil() as i32 {
            for sx in x0..x1 {
                self.blend(sx, sy, c, 1.0);
            }
        }
    }

    pub fn fill_round_rect(&mut self, r: Rect, radius: f32, c: Color) {
        let s = self.scale;
        let r = Rect { x: r.x * s, y: r.y * s, w: r.w * s, h: r.h * s };
        let radius = radius * s;
        let scroll = self.scroll_y * s;
        let rad = radius.min(r.w / 2.0).min(r.h / 2.0).max(0.0);
        if rad < 0.75 {
            return self.fill_rect_inner(r, c);
        }
        if c.a == 0 || r.w <= 0.0 || r.h <= 0.0 {
            return;
        }
        let y0 = (r.y - scroll).floor() as i32;
        let y1 = (r.bottom() - scroll).ceil() as i32;
        let x0 = r.x.floor() as i32;
        let x1 = r.right().ceil() as i32;
        let corners = [
            (r.x + rad, r.y + rad, 0, 0),
            (r.right() - rad, r.y + rad, 1, 0),
            (r.x + rad, r.bottom() - rad, 0, 1),
            (r.right() - rad, r.bottom() - rad, 1, 1),
        ];
        for sy in y0..y1 {
            for sx in x0..x1 {
                let px = sx as f32 + 0.5;
                let py = sy as f32 + scroll + 0.5;
                if px < r.x || px >= r.right() || py < r.y || py >= r.bottom() {
                    continue;
                }
                let mut inside = true;
                for &(cx, cy, hx, hy) in &corners {
                    let in_corner_x = if hx == 0 { px < cx } else { px > cx };
                    let in_corner_y = if hy == 0 { py < cy } else { py > cy };
                    if in_corner_x && in_corner_y {
                        let d = ((px - cx).powi(2) + (py - cy).powi(2)).sqrt();
                        if d > rad {
                            inside = false;
                        }
                    }
                }
                if inside {
                    self.blend(sx, sy, c, 1.0);
                }
            }
        }
    }

    fn stroke_round_rect(&mut self, r: Rect, radius: f32, width: f32, c: Color) {
        if c.a == 0 || width <= 0.0 || r.w <= 0.0 || r.h <= 0.0 {
            return;
        }
        let s = self.scale;
        let r = Rect { x: r.x * s, y: r.y * s, w: r.w * s, h: r.h * s };
        let rad = (radius * s).min(r.w / 2.0).min(r.h / 2.0).max(0.0);
        let width = width * s;
        let scroll = self.scroll_y * s;
        let ir = Rect { x: r.x + width, y: r.y + width, w: r.w - width * 2.0, h: r.h - width * 2.0 };
        let irad = (rad - width).max(0.0);
        if rad < 0.75 {
            return;
        }
        let inside = |px: f32, py: f32, rr: Rect, rd: f32| -> bool {
            if px < rr.x || px >= rr.right() || py < rr.y || py >= rr.bottom() {
                return false;
            }
            let corners = [
                (rr.x + rd, rr.y + rd, 0i32, 0i32),
                (rr.right() - rd, rr.y + rd, 1, 0),
                (rr.x + rd, rr.bottom() - rd, 0, 1),
                (rr.right() - rd, rr.bottom() - rd, 1, 1),
            ];
            for &(cx, cy, hx, hy) in &corners {
                let in_x = if hx == 0 { px < cx } else { px > cx };
                let in_y = if hy == 0 { py < cy } else { py > cy };
                if in_x && in_y && ((px - cx).powi(2) + (py - cy).powi(2)).sqrt() > rd {
                    return false;
                }
            }
            true
        };
        let y0 = (r.y - scroll).floor() as i32;
        let y1 = (r.bottom() - scroll).ceil() as i32;
        let x0 = r.x.floor() as i32;
        let x1 = r.right().ceil() as i32;
        for sy in y0..y1 {
            for sx in x0..x1 {
                let px = sx as f32 + 0.5;
                let py = sy as f32 + scroll + 0.5;
                if inside(px, py, r, rad) && !inside(px, py, ir, irad) {
                    self.blend(sx, sy, c, 1.0);
                }
            }
        }
    }

    fn draw_borders(&mut self, b: &LayoutBox) {
        let bx = b.border_box();
        let c = b.style.border_colors;
        let edges = b.border;
        let uniform = (edges.top - edges.left).abs() < 0.01
            && (edges.top - edges.right).abs() < 0.01
            && (edges.top - edges.bottom).abs() < 0.01
            && edges.top > 0.0
            && c[0] == c[1] && c[0] == c[2] && c[0] == c[3]
            && b.draw_edges.iter().all(|&x| x);
        let radius = b.style.border_radius;
        if radius > 0.75 && uniform && radius.min(bx.w / 2.0).min(bx.h / 2.0) >= 0.75 {
            self.stroke_round_rect(bx, radius, edges.top, c[0]);
            return;
        }
        if b.border.top > 0.0 && c[0].a > 0 && b.draw_edges[0] {
            self.fill_rect(Rect { x: bx.x, y: bx.y, w: bx.w, h: b.border.top }, c[0]);
        }
        if b.border.bottom > 0.0 && b.draw_edges[2] {
            self.fill_rect(
                Rect {
                    x: bx.x,
                    y: bx.bottom() - b.border.bottom,
                    w: bx.w,
                    h: b.border.bottom,
                },
                c[2],
            );
        }
        if b.border.left > 0.0 && b.draw_edges[3] {
            self.fill_rect(
                Rect {
                    x: bx.x,
                    y: bx.y + b.border.top,
                    w: b.border.left,
                    h: (bx.h - b.border.top - b.border.bottom).max(0.0),
                },
                c[3],
            );
        }
        if b.border.right > 0.0 && b.draw_edges[1] {
            self.fill_rect(
                Rect {
                    x: bx.right() - b.border.right,
                    y: bx.y + b.border.top,
                    w: b.border.right,
                    h: (bx.h - b.border.top - b.border.bottom).max(0.0),
                },
                c[1],
            );
        }
    }

    fn blit_glyph(&mut self, g: &Glyph, gx: i32, gy: i32, c: Color) {
        for row in 0..g.h {
            for col in 0..g.w {
                let cov = g.cov[row * g.w + col] as f32 / 255.0;
                if cov <= 0.0 {
                    continue;
                }
                self.blend(gx + col as i32, gy + row as i32, c, cov);
            }
        }
    }


    fn blit_glyph_stroke(&mut self, g: &Glyph, gx: i32, gy: i32, r: f32, c: Color) {
        let ir = r.ceil() as i32;
        if ir <= 0 || g.w == 0 || g.h == 0 {
            return;
        }
        let mut offs: Vec<(i32, i32)> = Vec::new();
        let rr = (r + 0.75) * (r + 0.75);
        for dy in -ir..=ir {
            for dx in -ir..=ir {
                if dx == 0 && dy == 0 {
                    continue;
                }
                if (dx * dx + dy * dy) as f32 <= rr {
                    offs.push((dx, dy));
                }
            }
        }
        if offs.is_empty() {
            offs.extend([(-1, 0), (1, 0), (0, -1), (0, 1)]);
        }
        let gw = g.w as i32;
        let gh = g.h as i32;
        let pad = ir;
        for y in -pad..gh + pad {
            for x in -pad..gw + pad {
                let inside = if x >= 0 && x < gw && y >= 0 && y < gh {
                    g.cov[(y * gw + x) as usize] as f32 / 255.0
                } else {
                    0.0
                };
                if inside > 0.35 {
                    continue; // 字形内部保持镂空，只画外沿描边环
                }
                let mut m = 0u8;
                for &(dx, dy) in &offs {
                    let sx = x + dx;
                    let sy = y + dy;
                    if sx >= 0 && sx < gw && sy >= 0 && sy < gh {
                        let cv = g.cov[(sy * gw + sx) as usize];
                        if cv > m {
                            m = cv;
                        }
                    }
                }
                if m > 0 {
                    self.blend(gx + x, gy + y, c, m as f32 / 255.0);
                }
            }
        }
    }

    pub fn draw_text(&mut self, x: f32, baseline: f32, text: &str, style: &ComputedStyle) {
        let weight = style.font_weight;
        let italic = style.font_style == FontStyle::Italic;
        let s = self.scale;
        // Retina 下按 device px 字号真正重新光栅化，而不是把小图放大
        let font_size = style.font_size * s;
        let mut pen = x * s;
        let base_y = (baseline - self.scroll_y) * s;
        let stroke_w = style.text_stroke_width * s;
        let stroke_col = style.text_stroke_color;
        for ch in text.chars() {
            if let Some(g) = self.fonts.glyph_w(style.family, font_size, ch, weight, italic) {
                let gx = (pen + g.left).round() as i32;
                let gy = (base_y - g.top).round() as i32;
                if stroke_w > 0.3 && stroke_col.a > 0 {
                    self.blit_glyph_stroke(&g, gx, gy, stroke_w / 2.0, stroke_col);
                }
                if style.color.a > 0 {
                    self.blit_glyph(&g, gx, gy, style.color);
                    if g.synth_bold {
                        self.blit_glyph(&g, gx + (1.0 * s).round() as i32, gy, style.color);
                    }
                }
                pen += g.advance;
            }
        }
        if style.underline && !text.trim().is_empty() {
            let t = (style.font_size / 12.0).max(1.0);
            let w = self.fonts.text_width_w(style.family, style.font_size * s, text, weight, italic) / s;
            self.fill_rect(
                Rect { x, y: baseline + style.font_size * 0.12, w, h: t },
                style.color,
            );
        }
    }

    pub fn draw_image(&mut self, r: Rect, img: &Bitmap) {
        // 动画 WebP：按页面时钟从动画表里取当前帧（非动画图直接画原图）
        let anim = crate::webp::lookup_anim(img);
        let img: &Bitmap = match &anim {
            Some(a) => a.frame_at(anim_time()),
            None => img,
        };
        if r.w <= 0.0 || r.h <= 0.0 || img.w == 0 || img.h == 0 {
            return;
        }
        let s = self.scale;
        let r = Rect { x: r.x * s, y: r.y * s, w: r.w * s, h: r.h * s };
        let scroll = self.scroll_y * s;
        let y0 = ((r.y - scroll).floor()).max(0.0) as i32;
        let y1 = ((r.bottom() - scroll).ceil()).min(self.clip.bottom()) as i32;
        let x0 = r.x.floor().max(0.0) as i32;
        let x1 = r.right().ceil().min(self.clip.right()) as i32;
        // 缩小显示时按源像素足迹做面积平均（最多 4×4 子采样），
        // 否则直接最近邻采样会把缩略图里的文字打成一片噪点。
        let span_x = (img.w as f32 / r.w).max(1.0);
        let span_y = (img.h as f32 / r.h).max(1.0);
        let nx = (span_x.ceil() as usize).clamp(1, 4);
        let ny = (span_y.ceil() as usize).clamp(1, 4);
        for sy in y0..y1 {
            let v = ((sy as f32 - (r.y - scroll) + 0.5) / r.h).clamp(0.0, 0.999);
            for sx in x0..x1 {
                let u = ((sx as f32 - r.x + 0.5) / r.w).clamp(0.0, 0.999);
                let (mut ar, mut ag, mut ab, mut aa) = (0.0f32, 0.0f32, 0.0f32, 0.0f32);
                let (mut n) = 0.0f32;
                for j in 0..ny {
                    let vv = if ny == 1 { v } else {
                        (v + (j as f32 + 0.5) / ny as f32 * (span_y / img.h as f32) - span_y / (2.0 * img.h as f32)).clamp(0.0, 0.999)
                    };
                    for i in 0..nx {
                        let uu = if nx == 1 { u } else {
                            (u + (i as f32 + 0.5) / nx as f32 * (span_x / img.w as f32) - span_x / (2.0 * img.w as f32)).clamp(0.0, 0.999)
                        };
                        let px = img.sample(uu, vv);
                        let a = px[3] as f32;
                        ar += px[0] as f32 * a;
                        ag += px[1] as f32 * a;
                        ab += px[2] as f32 * a;
                        aa += a;
                        n += 1.0;
                    }
                }
                let _ = n;
                if aa <= 0.5 {
                    continue;
                }
                let c = Color::rgba(
                    (ar / aa).round().clamp(0.0, 255.0) as u8,
                    (ag / aa).round().clamp(0.0, 255.0) as u8,
                    (ab / aa).round().clamp(0.0, 255.0) as u8,
                    (aa / (nx * ny) as f32).round().clamp(0.0, 255.0) as u8,
                );
                self.blend(sx, sy, c, 1.0);
            }
        }
    }

    fn draw_line(&mut self, line: &LineBox, content_x: f32) {
        for run in &line.runs {
            let x = content_x + run.x;
            match &run.kind {
                RunKind::Text(t) => {
                    if run.style.background.a > 0 {
                        let pad = run.style.padding;
                        let bg = Rect {
                            x: x - pad.left,
                            y: line.y - pad.top,
                            w: run.width + pad.left + pad.right,
                            h: line.height + pad.top + pad.bottom,
                        };
                        if run.style.border_radius > 0.0 {
                            self.fill_round_rect(bg, run.style.border_radius, run.style.background);
                        } else {
                            self.fill_rect(bg, run.style.background);
                        }
                    }
                    self.draw_text(x, line.baseline, t, &run.style);
                }
                RunKind::Image(img, h) => {
                    let y = line.baseline - h;
                    self.draw_image(Rect { x, y, w: run.width, h: *h }, img);
                }
                RunKind::Atomic(b) => {
                    // 并行绘制时多个线程会同时走到同一条行盒：RefCell::borrow 会改
                    // 非原子的借用计数（数据竞争）。绘制阶段布局早已完成、没有可变借用，
                    // 所以这里直接按只读引用解引用，不碰 RefCell 的计数器。
                    // SAFETY: 绘制期间没有线程写这个 LayoutBox，也没有存活的 RefMut。
                    let bx: &LayoutBox = unsafe { &*b.as_ptr() };
                    self.paint_box(bx);
                }
            }
        }
    }

    /// 带效果的盒子：opacity / transform / filter 需要先画到离屏图层，再整层合成
    pub fn paint_box(&mut self, b: &LayoutBox) {
        let st = &b.style;
        let bb = b.border_box();
        // visuallyhidden 一类 1×1 裁剪元素：直接不画它的溢出内容
        if bb.w <= 1.0 && bb.h <= 1.0 && matches!(b.kind, Kind::Block | Kind::Inline) {
            return;
        }
        let mut clip_saved: Option<Rect> = None;
        if st.overflow_clip && !matches!(b.kind, Kind::Inline | Kind::Text) {
            let pb = b.padding_box();
            let sc = self.scale;
            let want = Rect { x: pb.x * sc, y: (pb.y - self.scroll_y) * sc, w: pb.w * sc, h: pb.h * sc };
            let x0 = want.x.max(self.clip.x);
            let y0 = want.y.max(self.clip.y);
            let x1 = want.right().min(self.clip.right());
            let y1 = want.bottom().min(self.clip.bottom());
            if x1 <= x0 || y1 <= y0 {
                return;
            }
            clip_saved = Some(self.clip);
            self.clip = Rect { x: x0, y: y0, w: x1 - x0, h: y1 - y0 };
        }
        self.paint_box_core(b);
        if let Some(c) = clip_saved {
            self.clip = c;
        }
    }

    fn paint_box_core(&mut self, b: &LayoutBox) {
        let st = &b.style;
        let bb = b.border_box();
        // P5：backdrop-filter —— 先把元素背后已画好的区域做（模糊/调色）再画元素本身
        if !st.backdrop_filters.is_empty() {
            self.apply_backdrop_filter(b);
        }
        // translate(-50%) 之类百分比平移：这里拿到盒尺寸后换算成像素
        let mut tf = st.transform.clone();
        if tf.tx_pct != 0.0 || tf.ty_pct != 0.0 {
            tf.tx += bb.w * tf.tx_pct / 100.0;
            tf.ty += bb.h * tf.ty_pct / 100.0;
            tf.tx_pct = 0.0;
            tf.ty_pct = 0.0;
        }
        let layered = st.opacity < 0.999
            || !tf.is_identity()
            || !st.filters.is_empty()
            || st.mask_image.is_some();
        if !layered {
            return self.paint_box_plain(b);
        }
        if bb.w <= 0.0 || bb.h <= 0.0 {
            return;
        }
        // 完全透明 / 缩放为 0 的图层不可见，直接跳过（之前给 opacity:0 的整屏遮罩开 1200x780 离屏画布）
        if st.opacity <= 0.0 || tf.sx.abs() < 1e-3 || tf.sy.abs() < 1e-3 {
            return;
        }
        let dbg = std::env::var("PRISM_LAYER_DEBUG").is_ok();
        if dbg {
            eprintln!("[layer] enter bb=({:.0},{:.0} {:.0}x{:.0}) op={:.2} tf=({:.1},{:.1} {:.2}x{:.2} rot={:.1})", bb.x, bb.y, bb.w, bb.h, st.opacity, tf.tx, tf.ty, tf.sx, tf.sy, tf.rot_deg);
        }
        let s = self.scale;
        let clip_css = Rect {
            x: self.clip.x / s,
            y: self.clip.y / s,
            w: self.clip.w / s,
            h: self.clip.h / s,
        };
        let ccx = bb.x + bb.w / 2.0;
        let ccy = bb.y + bb.h / 2.0 - self.scroll_y;
        let is_3d = tf.m3.is_some();
        // 先算变换后的目标包围盒（只考虑可见视口内的部分）
        let mut dmin_x = f32::INFINITY;
        let mut dmin_y = f32::INFINITY;
        let mut dmax_x = f32::NEG_INFINITY;
        let mut dmax_y = f32::NEG_INFINITY;
        for (cx, cy) in [
            (ccx + tf.apply(-bb.w / 2.0, -bb.h / 2.0).0, ccy + tf.apply(-bb.w / 2.0, -bb.h / 2.0).1),
            (ccx + tf.apply(bb.w / 2.0, -bb.h / 2.0).0, ccy + tf.apply(bb.w / 2.0, -bb.h / 2.0).1),
            (ccx + tf.apply(-bb.w / 2.0, bb.h / 2.0).0, ccy + tf.apply(-bb.w / 2.0, bb.h / 2.0).1),
            (ccx + tf.apply(bb.w / 2.0, bb.h / 2.0).0, ccy + tf.apply(bb.w / 2.0, bb.h / 2.0).1),
        ] {
            dmin_x = dmin_x.min(cx);
            dmax_x = dmax_x.max(cx);
            dmin_y = dmin_y.min(cy);
            dmax_y = dmax_y.max(cy);
        }
        if is_3d {
            dmin_x = clip_css.x;
            dmax_x = clip_css.right();
            dmin_y = clip_css.y;
            dmax_y = clip_css.bottom();
        }
        let dx0 = dmin_x.floor().max(clip_css.x);
        let dx1 = dmax_x.ceil().min(clip_css.right());
        let dy0 = dmin_y.floor().max(clip_css.y);
        let dy1 = dmax_y.ceil().min(clip_css.bottom());
        if dx1 <= dx0 || dy1 <= dy0 {
            return;
        }
        // 反推「可见目标区域」需要的源区域：之前直接用 bb±平移量当离屏画布、又按视口裁剪，
        // translate(-50%) 的大图源像素全被裁掉，可见区域只剩空白/错位。
        let mut smin_x = f32::INFINITY;
        let mut smin_y = f32::INFINITY;
        let mut smax_x = f32::NEG_INFINITY;
        let mut smax_y = f32::NEG_INFINITY;
        if is_3d {
            smin_x = (bb.x - 4096.0).max(-8192.0);
            smax_x = bb.right() + 4096.0;
            smin_y = (bb.y - 4096.0).max(-8192.0);
            smax_y = bb.bottom() + 4096.0;
        } else {
            for (cx, cy) in [(dx0, dy0), (dx1, dy0), (dx0, dy1), (dx1, dy1)] {
                let (rx, ry) = tf.invert(cx - ccx, cy - ccy);
                let sx = rx + ccx;
                let sy = ry + ccy;
                smin_x = smin_x.min(sx);
                smax_x = smax_x.max(sx);
                smin_y = smin_y.min(sy);
                smax_y = smax_y.max(sy);
            }
        }
        let blur_pad: f32 = st
            .filters
            .iter()
            .map(|f| match *f {
                FilterOp::Blur(px) => px,
                FilterOp::DropShadow { dx, dy, blur, .. } => dx.abs().max(dy.abs()) + blur,
                _ => 0.0,
            })
            .sum::<f32>()
            + 1.0;
        let src_x0 = (smin_x - blur_pad).floor();
        let src_y0 = (smin_y - blur_pad).floor();
        let src_x1 = (smax_x + blur_pad).ceil();
        let src_y1 = (smax_y + blur_pad).ceil();
        let w = ((src_x1 - src_x0) * s).ceil().max(1.0) as usize;
        let h = ((src_y1 - src_y0) * s).ceil().max(1.0) as usize;
        if dbg {
            eprintln!("[layer]   src=({src_x0},{src_y0})..({src_x1},{src_y1}) sub={w}x{h} dst=({dx0},{dy0})..({dx1},{dy1})");
        }
        if w > 16000 || h > 16000 {
            return;
        }
        let mut sub = Bitmap::new(w, h, [0, 0, 0, 0]);
        {
            let mut sp = Painter {
                bmp: &mut sub,
                fonts: &mut *self.fonts,
                scroll_y: self.scroll_y,
                clip: Rect { x: src_x0 * s, y: src_y0 * s, w: w as f32, h: h as f32 },
                origin_y: (src_y0 * s) as usize,
                origin_x: (src_x0 * s) as usize,
                scale: s,
                persp: self.persp,
                hoist_off: false,
            };
            sp.paint_box_plain(b);
        }
        if !st.filters.is_empty() {
            apply_filter_ops(&mut sub, &st.filters, s);
        }
        let op = st.opacity.clamp(0.0, 1.0);
        // P5：mask-image —— 预先量好渐变 stop（沿渐变线像素长度）
        let mask_info: Option<(Vec<(f32, crate::css::Color)>, f32, f32, f32, f32, &crate::style::Gradient)> =
            st.mask_image.as_ref().map(|g| {
                let (w_css, h_css) = (bb.w, bb.h);
                let len = match &g.kind {
                    crate::style::GradientKind::Linear { angle } => {
                        let a = angle.to_radians();
                        (w_css * a.sin().abs() + h_css * a.cos().abs()).max(1e-3)
                    }
                    crate::style::GradientKind::Radial => ((w_css / 2.0).powi(2) + (h_css / 2.0).powi(2)).sqrt().max(1e-3),
                };
                (resolve_gradient_stops(g, len), bb.x, bb.y - self.scroll_y, w_css, h_css, g)
            });
        let hom_inv: Option<[f32; 9]> = match tf.homography(self.persp) {
            Some(h) => invert_homography(h),
            None => None,
        };
        let out_x0 = (dx0 * s).floor() as i32;
        let out_x1 = (dx1 * s).ceil() as i32;
        let out_y0 = (dy0 * s).floor().max(self.clip.y as f32 / 1.0) as i32;
        let out_y1 = (dy1 * s).ceil().min(self.clip.bottom()) as i32;
        for py in out_y0..out_y1 {
            let dy = (py as f32 + 0.5) / s;
            for px in out_x0..out_x1 {
                if px < 0 || px >= (self.bmp.w as i32) {
                    continue;
                }
                let dx = (px as f32 + 0.5) / s;
                let (sx_css, sy_css) = if let Some(inv) = hom_inv {
                    let (rx, ry) = (dx - ccx, dy - ccy);
                    let u = inv[0] * rx + inv[1] * ry + inv[2];
                    let v = inv[3] * rx + inv[4] * ry + inv[5];
                    let ww = inv[6] * rx + inv[7] * ry + inv[8];
                    if ww.abs() < 1e-6 {
                        continue;
                    }
                    (u / ww + ccx, v / ww + ccy)
                } else {
                    let (rx, ry) = tf.invert(dx - ccx, dy - ccy);
                    (rx + ccx, ry + ccy)
                };
                let u = ((sx_css - src_x0) * s - 0.5).clamp(-0.5, w as f32);
                let v = ((sy_css - src_y0) * s - 0.5).clamp(-0.5, h as f32);
                let (r, g, bl, mut a) = sample_bilinear(&sub, u, v);
                if let Some((stops, rx, ry, mw, mh, grad)) = &mask_info {
                    let mc = gradient_color_at(grad, stops, dx, dy, *rx, *ry, *mw, *mh);
                    a *= mc.a as f32 / 255.0;
                }
                if a <= 0.0 {
                    continue;
                }
                let c = Color { r, g, b: bl, a: (a * 255.0).round().clamp(0.0, 255.0) as u8 };
                self.blend(px, py, c, op);
            }
        }
    }

    /// P5：backdrop-filter —— 取元素 border-box 背后已绘制像素到临时位图，
    /// 应用滤镜（blur/brightness/contrast/...）后写回原画布（不裁剪圆角，与浏览器实现相比是近似）。
    fn apply_backdrop_filter(&mut self, b: &LayoutBox) {
        let st = &b.style;
        if st.backdrop_filters.is_empty() {
            return;
        }
        let bb = b.border_box();
        let s = self.scale;
        let bmp_w = self.bmp.w as i32;
        let bmp_h = self.bmp.h as i32;
        let clip_x0 = self.clip.x.max(0.0).floor() as i32;
        let clip_y0 = self.clip.y.max(0.0).floor() as i32;
        let clip_x1 = self.clip.right().min(bmp_w as f32).ceil() as i32;
        let clip_y1 = self.clip.bottom().min(bmp_h as f32).ceil() as i32;
        let x0 = ((bb.x * s).floor() as i32).max(clip_x0);
        let y0 = (((bb.y - self.scroll_y) * s).floor() as i32).max(clip_y0);
        let x1 = ((bb.right() * s).ceil() as i32).min(clip_x1);
        let y1 = (((bb.bottom() - self.scroll_y) * s).ceil() as i32).min(clip_y1);
        if x1 <= x0 || y1 <= y0 {
            return;
        }
        let (w, h) = ((x1 - x0) as usize, (y1 - y0) as usize);
        if w > 8192 || h > 8192 {
            return;
        }
        let mut region = Bitmap::new(w, h, [0, 0, 0, 0]);
        for yy in 0..h {
            for xx in 0..w {
                let sx = (x0 + xx as i32) as usize;
                let sy = (y0 + yy as i32) as usize;
                let p = self.bmp.get(sx, sy);
                let i = (yy * w + xx) * 4;
                region.data[i..i + 4].copy_from_slice(&p);
            }
        }
        apply_filter_ops(&mut region, &st.backdrop_filters, s);
        // P13：border-radius 圆角裁剪 —— 回写时只覆盖圆角矩形内部的像素，圆角外保持原样
        let rad = (st.border_radius * s).max(0.0);
        let (fx0, fy0, fx1, fy1) = (bb.x * s, (bb.y - self.scroll_y) * s, bb.right() * s, (bb.bottom() - self.scroll_y) * s);
        let rr = rad.min((fx1 - fx0) * 0.5).min((fy1 - fy0) * 0.5);
        for yy in 0..h {
            for xx in 0..w {
                let dx = (x0 + xx as i32) as usize;
                let dy = (y0 + yy as i32) as usize;
                if dx < self.bmp.w && dy < self.bmp.h {
                    if rr > 0.0 {
                        let cx = (x0 + xx as i32) as f32 + 0.5;
                        let cy = (y0 + yy as i32) as f32 + 0.5;
                        let qx = cx.clamp(fx0 + rr, fx1 - rr);
                        let qy = cy.clamp(fy0 + rr, fy1 - rr);
                        let (ex, ey) = (cx - qx, cy - qy);
                        if ex * ex + ey * ey > rr * rr {
                            continue;
                        }
                    }
                    let i = (yy * w + xx) * 4;
                    let j = (dy * self.bmp.w + dx) * 4;
                    self.bmp.data[j..j + 4].copy_from_slice(&region.data[i..i + 4]);
                }
            }
        }
    }

    fn stacking_ctx(c: &LayoutBox) -> bool {
        (matches!(c.style.position, Position::Absolute | Position::Relative | Position::Fixed | Position::Sticky)
            && c.style.z_index != 0)
            || c.style.opacity < 0.999
            || !c.style.transform.is_identity()
            || !c.style.filters.is_empty()
            || !c.style.backdrop_filters.is_empty()
    }

    fn collect_deferred<'b>(
        b: &'b LayoutBox,
        out: &mut Vec<(&'b LayoutBox, i32)>,
        skip: &mut std::collections::HashSet<*const LayoutBox>,
    ) {
        for f in &b.children {
            if let Flow::Box(c) = f {
                if Self::stacking_ctx(c) {
                    if c.style.z_index != 0 && matches!(c.style.position, Position::Absolute | Position::Relative | Position::Fixed | Position::Sticky) {
                        out.push((c, c.style.z_index));
                        skip.insert(c as *const LayoutBox);
                    }
                } else {
                    Self::collect_deferred(c, out, skip);
                }
            }
        }
    }

    fn paint_box_plain(&mut self, b: &LayoutBox) {
        // 背景
        if b.style.background.a > 0 {
            let r = if b.border.top + b.border.left + b.border.right + b.border.bottom > 0.0 {
                b.border_box()
            } else {
                b.padding_box()
            };
            if b.style.border_radius > 0.0 {
                self.fill_round_rect(r, b.style.border_radius, b.style.background);
            } else {
                self.fill_rect(r, b.style.background);
            }
        }
        self.draw_borders(b);

        // 图片：作为块/浮动盒时不在行盒里，需要自己贴一次
        if let (Kind::Image, Some(img)) = (b.kind, b.image.as_ref()) {
            let r = b.rect;
            self.draw_image(r, img);
        }

        // 列表标记
        if let Some(m) = &b.marker {
            let weight = b.style.font_weight;
            let w = self.fonts.text_width_w(b.style.family, b.style.font_size, m, weight, false);
            let size = b.style.font_size;
            let baseline = b.rect.y + size * 0.95;
            let x = b.rect.x - w - size * 0.45;
            let mut color_style = (*b.style).clone();
            color_style.underline = false;
            self.draw_text(x, baseline, m, &color_style);
        }

        // 子盒按 z-index 稳定排序（未定位的盒子都是 0，保持文档顺序）
        let mut order: Vec<usize> = (0..b.children.len()).collect();
        if b.children.iter().any(|f| matches!(f, Flow::Box(c) if c.style.z_index != 0)) {
            order.sort_by_key(|&i| match &b.children[i] {
                Flow::Box(c) => c.style.z_index,
                Flow::Line(_) => 0,
            });
        }
        let do_hoist = !self.hoist_off;
        let mut deferred: Vec<(&LayoutBox, i32)> = Vec::new();
        let mut skip: std::collections::HashSet<*const LayoutBox> = std::collections::HashSet::new();
        if do_hoist {
            Self::collect_deferred(b, &mut deferred, &mut skip);
        }
        // sticky 元素会吸附到视口顶部，视觉上是压在文档流内容之上的，
        // 因此排在普通流之后绘制（否则后面的兄弟盒子会把它盖掉）。
        let (mut normal, mut sticky): (Vec<usize>, Vec<usize>) = order
            .into_iter()
            .partition(|&i| !matches!(&b.children[i], Flow::Box(c) if c.style.position == crate::style::Position::Sticky));
        normal.append(&mut sticky);
        let saved_persp = self.persp;
        if let Some(p) = b.style.perspective {
            self.persp = Some(p);
        }
        for i in normal {
            match &b.children[i] {
                Flow::Box(c) => {
                    if skip.contains(&(c as *const LayoutBox)) {
                        continue;
                    }
                    // 在已经做过提升的层叠上下文里，普通子盒递归时关闭提升，避免同一子树被
                    // 每一级祖先重复收集/重复绘制；只有进入嵌套层叠上下文才重新开启
                    let prev_off = self.hoist_off;
                    if do_hoist {
                        self.hoist_off = !(Self::stacking_ctx(c) && c.style.z_index == 0);
                    }
                    self.paint_box(c);
                    self.hoist_off = prev_off;
                }
                Flow::Line(l) => self.draw_line(l, b.rect.x),
            }
        }
        self.persp = saved_persp;
        // 正 z-index 的定位元素（即使藏在非层叠上下文的父盒里，例如 tile-copy-wrapper z2）
        // 要压在之后绘制的同级定位盒（tile-image-wrapper）之上
        deferred.sort_by_key(|(_, z)| *z);
        let prev_off = self.hoist_off;
        self.hoist_off = false;
        for (c, _) in deferred {
            self.paint_box(c);
        }
        self.hoist_off = prev_off;
    }
}

/// 3×3 齐次矩阵求逆（行主序）；奇异时返回 None（退化为不显示该图层）
fn invert_homography(h: [f32; 9]) -> Option<[f32; 9]> {
    let [a, b, c, d, e, f, g, hh, i] = h;
    let det = a * (e * i - f * hh) - b * (d * i - f * g) + c * (d * hh - e * g);
    if det.abs() < 1e-9 {
        return None;
    }
    let inv = [
        e * i - f * hh,
        -(b * i - c * hh),
        b * f - c * e,
        -(d * i - f * g),
        a * i - c * g,
        -(a * f - c * d),
        d * hh - e * g,
        -(a * hh - b * g),
        a * e - b * d,
    ];
    Some(inv.map(|v| v / det))
}

/// 双线性采样局部画布上的一个点（返回 0..255 的 RGBA）
/// CSS `filter`：在离屏图层 RGBA 上依次应用滤镜函数（色彩矩阵 / 透明度 / 盒式模糊）
pub fn apply_filter_ops(bmp: &mut Bitmap, ops: &[FilterOp], scale: f32) {
    for op in ops {
        match *op {
            FilterOp::Blur(px) => {
                let r = ((px * scale * 0.5).round() as usize).clamp(1, 64);
                if px > 0.0 {
                    box_blur(bmp, r);
                }
            }
            FilterOp::Opacity(v) => {
                for p in bmp.data.chunks_exact_mut(4) {
                    p[3] = (p[3] as f32 * v).round().clamp(0.0, 255.0) as u8;
                }
            }
            FilterOp::DropShadow { dx, dy, blur, color } => {
                // 影子 = 把当前图层 alpha 平移 (dx,dy)、染色、模糊；再垫在内容下面
                let (w, h) = (bmp.w, bmp.h);
                let ox = (dx * scale).round() as i32;
                let oy = (dy * scale).round() as i32;
                let mut shadow = Bitmap::new(w, h, [0, 0, 0, 0]);
                for y in 0..h {
                    for x in 0..w {
                        let sx = x as i32 - ox;
                        let sy = y as i32 - oy;
                        if sx < 0 || sy < 0 || sx >= w as i32 || sy >= h as i32 {
                            continue;
                        }
                        let a = bmp.data[(sy as usize * w + sx as usize) * 4 + 3];
                        if a == 0 {
                            continue;
                        }
                        let i = (y * w + x) * 4;
                        shadow.data[i] = color.r;
                        shadow.data[i + 1] = color.g;
                        shadow.data[i + 2] = color.b;
                        shadow.data[i + 3] = ((a as u32 * color.a as u32 + 127) / 255) as u8;
                    }
                }
                if blur > 0.0 {
                    let r = ((blur * scale * 0.5).round() as usize).clamp(1, 64);
                    box_blur(&mut shadow, r);
                }
                for i in (0..bmp.data.len()).step_by(4) {
                    let sa = shadow.data[i + 3] as f32 / 255.0;
                    if sa <= 0.0 {
                        continue;
                    }
                    let da = bmp.data[i + 3] as f32 / 255.0;
                    let oa = da + sa * (1.0 - da);
                    if oa <= 0.0 {
                        continue;
                    }
                    for k in 0..3 {
                        let sc = shadow.data[i + k] as f32;
                        let dc = bmp.data[i + k] as f32;
                        bmp.data[i + k] =
                            ((dc * da + sc * sa * (1.0 - da)) / oa).round().clamp(0.0, 255.0) as u8;
                    }
                    bmp.data[i + 3] = (oa * 255.0).round().clamp(0.0, 255.0) as u8;
                }
            }
            _ => {
                for p in bmp.data.chunks_exact_mut(4) {
                    if p[3] == 0 {
                        continue;
                    }
                    let mut c = [p[0] as f32 / 255.0, p[1] as f32 / 255.0, p[2] as f32 / 255.0];
                    match *op {
                        FilterOp::Brightness(b) => {
                            for k in 0..3 {
                                c[k] *= b;
                            }
                        }
                        FilterOp::Contrast(v) => {
                            for k in 0..3 {
                                c[k] = (c[k] - 0.5) * v + 0.5;
                            }
                        }
                        FilterOp::Saturate(v) => {
                            let l = 0.2126 * c[0] + 0.7152 * c[1] + 0.0722 * c[2];
                            for k in 0..3 {
                                c[k] = l + (c[k] - l) * v;
                            }
                        }
                        FilterOp::Grayscale(v) => {
                            let l = 0.2126 * c[0] + 0.7152 * c[1] + 0.0722 * c[2];
                            for k in 0..3 {
                                c[k] = c[k] * (1.0 - v) + l * v;
                            }
                        }
                        FilterOp::Sepia(v) => {
                            let (r, g, b) = (c[0], c[1], c[2]);
                            let s = [
                                0.393 * r + 0.769 * g + 0.189 * b,
                                0.349 * r + 0.686 * g + 0.168 * b,
                                0.272 * r + 0.534 * g + 0.131 * b,
                            ];
                            for k in 0..3 {
                                c[k] = c[k] * (1.0 - v) + s[k] * v;
                            }
                        }
                        FilterOp::Invert(v) => {
                            for k in 0..3 {
                                c[k] = c[k] * (1.0 - v) + (1.0 - c[k]) * v;
                            }
                        }
                        FilterOp::HueRotate(deg) => {
                            let (sin, cos) = deg.to_radians().sin_cos();
                            let (r, g, b) = (c[0], c[1], c[2]);
                            c = [
                                (0.213 + cos * 0.787 - sin * 0.213) * r
                                    + (0.715 - cos * 0.715 - sin * 0.715) * g
                                    + (0.072 - cos * 0.072 + sin * 0.928) * b,
                                (0.213 - cos * 0.213 + sin * 0.143) * r
                                    + (0.715 + cos * 0.285 + sin * 0.140) * g
                                    + (0.072 - cos * 0.072 - sin * 0.283) * b,
                                (0.213 - cos * 0.213 - sin * 0.787) * r
                                    + (0.715 - cos * 0.715 + sin * 0.715) * g
                                    + (0.072 + cos * 0.928 + sin * 0.072) * b,
                            ];
                        }
                        _ => {}
                    }
                    for k in 0..3 {
                        p[k] = (c[k].clamp(0.0, 1.0) * 255.0).round() as u8;
                    }
                }
            }
        }
    }
}

/// 可分离盒式模糊（滑动窗口 O(w·h)，RGBA 四通道分别做横向 + 纵向）
fn box_blur(bmp: &mut Bitmap, r: usize) {
    let (w, h) = (bmp.w, bmp.h);
    if w == 0 || h == 0 || r == 0 {
        return;
    }
    let mut tmp = vec![0u8; bmp.data.len()];
    for y in 0..h {
        for c in 0..4 {
            let mut sum = 0u32;
            let mut cnt = 0usize;
            for x in 0..w {
                if x == 0 {
                    let hi = r.min(w - 1);
                    for xx in 0..=hi {
                        sum += bmp.data[(y * w + xx) * 4 + c] as u32;
                        cnt += 1;
                    }
                } else {
                    if x > r {
                        sum -= bmp.data[(y * w + (x - r - 1)) * 4 + c] as u32;
                        cnt -= 1;
                    }
                    if x + r < w {
                        sum += bmp.data[(y * w + x + r) * 4 + c] as u32;
                        cnt += 1;
                    }
                }
                tmp[(y * w + x) * 4 + c] = (sum / cnt.max(1) as u32) as u8;
            }
        }
    }
    for x in 0..w {
        for c in 0..4 {
            let mut sum = 0u32;
            let mut cnt = 0usize;
            for y in 0..h {
                if y == 0 {
                    let hi = r.min(h - 1);
                    for yy in 0..=hi {
                        sum += tmp[(yy * w + x) * 4 + c] as u32;
                        cnt += 1;
                    }
                } else {
                    if y > r {
                        sum -= tmp[((y - r - 1) * w + x) * 4 + c] as u32;
                        cnt -= 1;
                    }
                    if y + r < h {
                        sum += tmp[((y + r) * w + x) * 4 + c] as u32;
                        cnt += 1;
                    }
                }
                bmp.data[(y * w + x) * 4 + c] = (sum / cnt.max(1) as u32) as u8;
            }
        }
    }
}

fn sample_bilinear(bmp: &Bitmap, x: f32, y: f32) -> (u8, u8, u8, f32) {
    let x0 = x.floor();
    let y0 = y.floor();
    let fx = x - x0;
    let fy = y - y0;
    let get = |ix: i32, iy: i32| -> [f32; 4] {
        if ix < 0 || iy < 0 || ix >= bmp.w as i32 || iy >= bmp.h as i32 {
            return [0.0; 4];
        }
        let i = (iy as usize * bmp.w + ix as usize) * 4;
        [
            bmp.data[i] as f32,
            bmp.data[i + 1] as f32,
            bmp.data[i + 2] as f32,
            bmp.data[i + 3] as f32,
        ]
    };
    let (x0, y0) = (x0 as i32, y0 as i32);
    let p00 = get(x0, y0);
    let p10 = get(x0 + 1, y0);
    let p01 = get(x0, y0 + 1);
    let p11 = get(x0 + 1, y0 + 1);
    let mut out = [0.0f32; 4];
    for k in 0..4 {
        let a = p00[k] * (1.0 - fx) + p10[k] * fx;
        let b = p01[k] * (1.0 - fx) + p11[k] * fx;
        out[k] = a * (1.0 - fy) + b * fy;
    }
    let al = out[3] / 255.0;
    // 预乘还原，避免半透明像素颜色发黑
    (
        out[0].clamp(0.0, 255.0) as u8,
        out[1].clamp(0.0, 255.0) as u8,
        out[2].clamp(0.0, 255.0) as u8,
        al.max(0.0),
    )
}

/// 从根盒开始绘制，并返回绘制统计（盒数/行数）。
pub fn paint(root: &LayoutBox, bmp: &mut Bitmap, fonts: &mut Fonts, scroll_y: f32) {
    let mut p = Painter::new(bmp, fonts, scroll_y);
    p.paint_box(root);
}

/// 带设备像素比的整页绘制
pub fn paint_scaled(
    root: &LayoutBox,
    bmp: &mut Bitmap,
    fonts: &mut Fonts,
    scroll_y: f32,
    scale: f32,
) {
    let mut p = Painter::scaled(bmp, fonts, scroll_y, scale);
    p.paint_box(root);
}

/// 多线程：把画布按行切成若干横带，每带一个线程独立光栅化，最后拼回整页。
/// 绘制是"每个像素只写一次"的纯函数式过程，横带之间没有依赖，因此可以安全并行。
pub fn paint_parallel(
    root: &LayoutBox,
    bmp: &mut Bitmap,
    fonts: &mut Fonts,
    scroll_y: f32,
    threads: usize,
) {
    paint_parallel_scaled(root, bmp, fonts, scroll_y, threads, 1.0);
}

/// 多线程绘制 + 设备像素比
#[allow(clippy::too_many_arguments)]
pub fn paint_parallel_scaled(
    root: &LayoutBox,
    bmp: &mut Bitmap,
    fonts: &mut Fonts,
    scroll_y: f32,
    threads: usize,
    scale: f32,
) {
    let n = threads.max(1).min(bmp.h.max(1));
    if n <= 1 {
        paint_scaled(root, bmp, fonts, scroll_y, scale);
        return;
    }
    let shared = fonts.share();
    // 每条横带的底色必须和整张画布一致（main 会先把画布刷成页面底色），
    // 否则两种线程数在"文档高度以下"的那几行会出现逐像素不一致。
    let init = if bmp.data.len() >= 4 {
        [bmp.data[0], bmp.data[1], bmp.data[2], bmp.data[3]]
    } else {
        [255, 255, 255, 255]
    };
    let stride = bmp.w * 4;
    let band_h = bmp.h.div_ceil(n);
    let bands: Vec<(usize, usize)> = (0..n)
        .map(|i| {
            let top = i * band_h;
            (top, (top + band_h).min(bmp.h))
        })
        .filter(|(top, bottom)| bottom > top)
        .collect();
    // 布局树内部用 Rc 共享样式与图片资源；绘制阶段是只读的，
    // 因此把这些 &-引用包一层显式声明为可跨线程共享（只读，不加锁）。
    struct RO<'a>(&'a LayoutBox);
    // SAFETY: 绘制期间没有任何线程会写 LayoutBox 或其 Rc 指向的对象。
    unsafe impl Send for RO<'_> {}
    unsafe impl Sync for RO<'_> {}
    let ro = RO(root);
    let ro = &ro;
    let parts: Vec<(usize, Bitmap)> = std::thread::scope(|s| {
        let mut handles = Vec::new();
        let width_full = bmp.w;
    for &(top, bottom) in bands.iter() {
            let shared = shared.clone();
            handles.push(s.spawn(move || {
                let mut local = Bitmap::new(width_full, bottom - top, init);
                let mut f = Fonts::from_faces(shared);
                let width = local.w;
                let mut p = Painter {
                    bmp: &mut local,
                    fonts: &mut f,
                    scroll_y,
                    clip: Rect { x: 0.0, y: top as f32, w: width as f32, h: (bottom - top) as f32 },
                    origin_y: top,
                    origin_x: 0,
                    scale,
                    persp: None,
                    hoist_off: false,
                };
                p.paint_box(ro.0);
                if std::env::var("PRISM_PAINT_DEBUG").or_else(|_| std::env::var("RUMA_PAINT_DEBUG")).is_ok() {
                    let dark = local.data.chunks_exact(4).filter(|c| c[0] < 250).count();
                    eprintln!("[paint] band {top}..{bottom} 非白像素 {dark}");
                }
                (top, local)
            }));
        }
        handles.into_iter().map(|h| h.join().unwrap()).collect()
    });
    for (top, local) in parts {
        let dst = &mut bmp.data[top * stride..(top + local.h) * stride];
        dst.copy_from_slice(&local.data[..local.h * stride]);
    }
}

pub fn kind_name(k: Kind) -> &'static str {
    match k {
        Kind::Block => "block",
        Kind::Inline => "inline",
        Kind::Text => "text",
        Kind::Image => "image",
        Kind::Break => "br",
        Kind::Table => "table",
        Kind::TableRow => "tr",
        Kind::TableCell => "td",
        Kind::Flex => "flex",
        Kind::Grid => "grid",
    }
}

#[cfg(test)]
mod scale_tests {
    use super::*;
    use crate::png::Bitmap;

    fn dark_rows(bmp: &Bitmap, x0: usize, x1: usize) -> usize {
        let mut n = 0;
        for y in 0..bmp.h {
            let mut hit = false;
            for x in x0..x1.min(bmp.w) {
                if bmp.data[(y * bmp.w + x) * 4] < 160 {
                    hit = true;
                }
            }
            if hit {
                n += 1;
            }
        }
        n
    }

    #[test]
    fn scale_two_fills_device_pixels() {
        let mut bmp = Bitmap::new(20, 20, [255, 255, 255, 255]);
        let mut fonts = crate::font::Fonts::load_default();
        {
            let mut p = Painter::scaled(&mut bmp, &mut fonts, 0.0, 2.0);
            p.fill_rect(Rect { x: 1.0, y: 1.0, w: 4.0, h: 4.0 }, Color::rgba(0, 0, 0, 255));
        }
        let px = |x: usize, y: usize| bmp.data[(y * 20 + x) * 4];
        assert_eq!(px(2, 2), 0);
        assert_eq!(px(9, 9), 0, "4 CSS px 在 2x 下应该吃满 8 个设备像素");
        assert_eq!(px(10, 10), 255, "第 10 个设备像素已经出界");
    }

    #[test]
    fn scale_two_doubles_text_height() {
        let mut fonts = crate::font::Fonts::load_default();
        if fonts.is_empty() {
            return;
        }
        let mut st = ComputedStyle::initial();
        st.font_size = 16.0;
        let mut a = Bitmap::new(200, 60, [255, 255, 255, 255]);
        {
            let mut p = Painter::scaled(&mut a, &mut fonts, 0.0, 1.0);
            p.draw_text(4.0, 30.0, "Hg中", &st);
        }
        let mut b = Bitmap::new(400, 120, [255, 255, 255, 255]);
        {
            let mut p = Painter::scaled(&mut b, &mut fonts, 0.0, 2.0);
            p.draw_text(4.0, 30.0, "Hg中", &st);
        }
        let h1 = dark_rows(&a, 0, 200);
        let h2 = dark_rows(&b, 0, 400);
        assert!(h2 >= h1 * 7 / 5, "2x 光栅的字高应明显高于 1x：{h1} vs {h2}");
    }
}
