//! Canvas 2D：矩阵变换、裁剪、线性/径向渐变、drawImage、globalAlpha，
//! 外加原有的矩形、路径（moveTo/lineTo/rect/arc/closePath）、fill / stroke、fillText。
//!
//! 位图是独立的 RGBA 缓冲（透明底，和规范一致），绘制完由 `layout.rs` 当成
//! `Kind::Image` 贴进页面，所以不需要在绘制流水线里特判 canvas。
//!
//! 坐标系：所有 API 收用户坐标，经过当前变换矩阵（CTM）变成设备像素后落在位图上。
//! 渐变按**用户坐标**采样（对设备点做逆变换），所以 `translate` 之后渐变位置也跟着走。

use crate::css::Color;

impl PartialEq for Canvas {
    fn eq(&self, other: &Self) -> bool {
        self as *const Self == other as *const Self
    }
}

impl std::fmt::Debug for Canvas {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "Canvas({}x{})", self.w, self.h)
    }
}

/// 渐变几何：线性是两点，径向是两个圆
#[derive(Clone, Copy, Debug, PartialEq)]
pub enum GradKind {
    Linear { x0: f32, y0: f32, x1: f32, y1: f32 },
    Radial { x0: f32, y0: f32, r0: f32, x1: f32, y1: f32, r1: f32 },
}

/// `createLinearGradient` / `createRadialGradient` 造出来的渐变对象
#[derive(Clone, Debug, PartialEq)]
pub struct Gradient {
    pub kind: GradKind,
    /// (offset, color)，offset 0..1 升序
    pub stops: Vec<(f32, Color)>,
}

impl Gradient {
    pub fn linear(x0: f32, y0: f32, x1: f32, y1: f32) -> Gradient {
        Gradient { kind: GradKind::Linear { x0, y0, x1, y1 }, stops: Vec::new() }
    }

    pub fn radial(x0: f32, y0: f32, r0: f32, x1: f32, y1: f32, r1: f32) -> Gradient {
        Gradient {
            kind: GradKind::Radial { x0, y0, r0, x1, y1, r1 },
            stops: Vec::new(),
        }
    }

    pub fn add_stop(&mut self, offset: f32, c: Color) {
        let off = offset.clamp(0.0, 1.0);
        self.stops.push((off, c));
        self.stops.sort_by(|a, b| a.0.partial_cmp(&b.0).unwrap_or(std::cmp::Ordering::Equal));
    }

    /// 在用户坐标 (x, y) 处取颜色
    pub fn color_at(&self, x: f32, y: f32) -> Color {
        let t = self.t_at(x, y);
        self.sample(t)
    }

    fn t_at(&self, x: f32, y: f32) -> f32 {
        match self.kind {
            GradKind::Linear { x0, y0, x1, y1 } => {
                let dx = x1 - x0;
                let dy = y1 - y0;
                let len2 = dx * dx + dy * dy;
                if len2 < 1e-6 {
                    return 0.0;
                }
                (((x - x0) * dx + (y - y0) * dy) / len2).clamp(0.0, 1.0)
            }
            GradKind::Radial { x0, y0, r0, x1, y1, r1 } => {
                // 解 |P - (C0 + t*DC)| = r0 + t*dr，取最大根
                let dcx = x1 - x0;
                let dcy = y1 - y0;
                let dr = r1 - r0;
                let px = x - x0;
                let py = y - y0;
                let a = dcx * dcx + dcy * dcy - dr * dr;
                let b = -2.0 * (px * dcx + py * dcy + r0 * dr);
                let c = px * px + py * py - r0 * r0;
                let t = if a.abs() < 1e-6 {
                    if b.abs() < 1e-6 {
                        0.0
                    } else {
                        -c / b
                    }
                } else {
                    let disc = b * b - 4.0 * a * c;
                    if disc < 0.0 {
                        0.0
                    } else {
                        let s = disc.sqrt();
                        let t1 = (-b + s) / (2.0 * a);
                        let t2 = (-b - s) / (2.0 * a);
                        t1.max(t2)
                    }
                };
                t.clamp(0.0, 1.0)
            }
        }
    }

    fn sample(&self, t: f32) -> Color {
        if self.stops.is_empty() {
            return Color { r: 0, g: 0, b: 0, a: 0 };
        }
        if t <= self.stops[0].0 {
            return self.stops[0].1;
        }
        let last = self.stops[self.stops.len() - 1];
        if t >= last.0 {
            return last.1;
        }
        for w in self.stops.windows(2) {
            let (o0, c0) = w[0];
            let (o1, c1) = w[1];
            if t >= o0 && t <= o1 {
                let k = if (o1 - o0).abs() < 1e-6 { 0.0 } else { (t - o0) / (o1 - o0) };
                let mix = |a: u8, b: u8| (a as f32 + (b as f32 - a as f32) * k).round().clamp(0.0, 255.0) as u8;
                return Color {
                    r: mix(c0.r, c1.r),
                    g: mix(c0.g, c1.g),
                    b: mix(c0.b, c1.b),
                    a: mix(c0.a, c1.a),
                };
            }
        }
        last.1
    }
}

/// 一笔"墨"：纯色或渐变
#[derive(Clone, Copy)]
pub enum Ink<'a> {
    Solid(Color),
    Grad(&'a Gradient),
}

pub struct Canvas {
    pub w: usize,
    pub h: usize,
    /// RGBA，未预乘
    pub data: Vec<u8>,
    /// `beginPath` 之后累积的封闭子路径
    path: Vec<Vec<(f32, f32)>>,
    /// 当前正在画的那条子路径
    cur: Vec<(f32, f32)>,
    /// 当前变换矩阵 [a b c d e f]：x' = a*x + c*y + e, y' = b*x + d*y + f
    m: [f32; 6],
    /// 设备坐标下的裁剪矩形
    clip: Option<(f32, f32, f32, f32)>,
    /// save/restore 栈
    stack: Vec<([f32; 6], Option<(f32, f32, f32, f32)>, f32)>,
    pub global_alpha: f32,
}

impl Canvas {
    pub fn new(w: usize, h: usize) -> Self {
        Self {
            w: w.max(1),
            h: h.max(1),
            data: vec![0u8; w.max(1) * h.max(1) * 4],
            path: Vec::new(),
            cur: Vec::new(),
            m: [1.0, 0.0, 0.0, 1.0, 0.0, 0.0],
            clip: None,
            stack: Vec::new(),
            global_alpha: 1.0,
        }
    }

    // ---------- 变换 ----------

    fn tp(&self, x: f32, y: f32) -> (f32, f32) {
        let m = &self.m;
        (m[0] * x + m[2] * y + m[4], m[1] * x + m[3] * y + m[5])
    }

    fn inv_tp(&self, x: f32, y: f32) -> (f32, f32) {
        let m = &self.m;
        let det = m[0] * m[3] - m[1] * m[2];
        if det.abs() < 1e-9 {
            return (x, y);
        }
        let ix = x - m[4];
        let iy = y - m[5];
        ((m[3] * ix - m[2] * iy) / det, (-m[1] * ix + m[0] * iy) / det)
    }

    pub fn set_transform(&mut self, a: f32, b: f32, c: f32, d: f32, e: f32, f32_: f32) {
        self.m = [a, b, c, d, e, f32_];
    }

    pub fn reset_transform(&mut self) {
        self.m = [1.0, 0.0, 0.0, 1.0, 0.0, 0.0];
    }

    pub fn transform(&mut self, a: f32, b: f32, c: f32, d: f32, e: f32, f: f32) {
        let m = self.m;
        self.m = [
            m[0] * a + m[2] * b,
            m[1] * a + m[3] * b,
            m[0] * c + m[2] * d,
            m[1] * c + m[3] * d,
            m[0] * e + m[2] * f + m[4],
            m[1] * e + m[3] * f + m[5],
        ];
    }

    pub fn translate(&mut self, x: f32, y: f32) {
        self.transform(1.0, 0.0, 0.0, 1.0, x, y);
    }

    pub fn scale(&mut self, sx: f32, sy: f32) {
        self.transform(sx, 0.0, 0.0, sy, 0.0, 0.0);
    }

    pub fn rotate(&mut self, rad: f32) {
        let (s, c) = (rad.sin(), rad.cos());
        self.transform(c, s, -s, c, 0.0, 0.0);
    }

    /// 当前变换矩阵（调试/测试用）
    pub fn matrix(&self) -> [f32; 6] {
        self.m
    }

    // ---------- 状态栈 ----------

    pub fn save(&mut self) {
        self.stack.push((self.m, self.clip, self.global_alpha));
    }

    pub fn restore(&mut self) {
        if let Some((m, clip, ga)) = self.stack.pop() {
            self.m = m;
            self.clip = clip;
            self.global_alpha = ga;
        }
    }

    // ---------- 裁剪 ----------

    /// 设备坐标裁剪（取当前路径的包围盒，够画图表和裁图片）
    pub fn clip(&mut self) {
        let mut polys = self.path.clone();
        if self.cur.len() > 1 {
            polys.push(self.cur.clone());
        }
        let mut minx = f32::INFINITY;
        let mut miny = f32::INFINITY;
        let mut maxx = f32::NEG_INFINITY;
        let mut maxy = f32::NEG_INFINITY;
        for p in polys.iter().flatten() {
            minx = minx.min(p.0);
            miny = miny.min(p.1);
            maxx = maxx.max(p.0);
            maxy = maxy.max(p.1);
        }
        if minx == f32::INFINITY {
            return;
        }
        self.clip_rect_device(minx, miny, maxx - minx, maxy - miny);
    }

    /// 用户坐标裁剪矩形
    pub fn clip_rect(&mut self, x: f32, y: f32, w: f32, h: f32) {
        let (x0, y0) = self.tp(x, y);
        let (x1, y1) = self.tp(x + w, y + h);
        self.clip_rect_device(
            x0.min(x1),
            y0.min(y1),
            (x1 - x0).abs(),
            (y1 - y0).abs(),
        );
    }

    fn clip_rect_device(&mut self, x: f32, y: f32, w: f32, h: f32) {
        self.clip = Some(match self.clip {
            None => (x, y, w, h),
            Some((cx, cy, cw, ch)) => {
                let nx = x.max(cx);
                let ny = y.max(cy);
                let nr = (x + w).min(cx + cw);
                let nb = (y + h).min(cy + ch);
                (nx, ny, (nr - nx).max(0.0), (nb - ny).max(0.0))
            }
        });
    }

    // ---------- 像素写入 ----------

    /// 带覆盖率（0..1）的 src-over，用于字形抗锯齿
    fn blend_cov(&mut self, x: i32, y: i32, c: Color, cov: f32) {
        if cov <= 0.0 {
            return;
        }
        let a = (c.a as f32) * cov;
        let tinted = Color { a: a.clamp(0.0, 255.0) as u8, ..c };
        self.blend(x, y, tinted);
    }

    fn blend(&mut self, x: i32, y: i32, c: Color) {
        if x < 0 || y < 0 || x >= self.w as i32 || y >= self.h as i32 {
            return;
        }
        if let Some((cx, cy, cw, ch)) = self.clip {
            let fx = x as f32 + 0.5;
            let fy = y as f32 + 0.5;
            if fx < cx || fy < cy || fx >= cx + cw || fy >= cy + ch {
                return;
            }
        }
        let o = (y as usize * self.w + x as usize) * 4;
        let sa = (c.a as f32) / 255.0 * self.global_alpha;
        if sa <= 0.0 {
            return;
        }
        let da = (self.data[o + 3] as f32) / 255.0;
        let out_a = sa + da * (1.0 - sa);
        if out_a <= 0.0 {
            return;
        }
        for k in 0..3 {
            let sc = [c.r, c.g, c.b][k] as f32;
            let dc = self.data[o + k] as f32;
            let v = (sc * sa + dc * da * (1.0 - sa)) / out_a;
            self.data[o + k] = v.clamp(0.0, 255.0) as u8;
        }
        self.data[o + 3] = (out_a * 255.0).clamp(0.0, 255.0) as u8;
    }

    /// 设备坐标处一笔墨的颜色（渐变按用户坐标采样）
    fn ink_at(&self, ink: Ink, x: i32, y: i32) -> Color {
        match ink {
            Ink::Solid(c) => c,
            Ink::Grad(g) => {
                let (ux, uy) = self.inv_tp(x as f32 + 0.5, y as f32 + 0.5);
                g.color_at(ux, uy)
            }
        }
    }

    // ---------- 矩形 ----------

    pub fn fill_rect(&mut self, x: f32, y: f32, w: f32, h: f32, c: Color) {
        self.fill_rect_ink(x, y, w, h, Ink::Solid(c));
    }

    pub fn fill_rect_ink(&mut self, x: f32, y: f32, w: f32, h: f32, ink: Ink) {
        // 有旋转时用四边形扫描线，否则直接按包围盒填充（快）
        let identity_rot = self.m[1].abs() < 1e-6 && self.m[2].abs() < 1e-6;
        if identity_rot {
            let (x0, y0) = self.tp(x, y);
            let (x1, y1) = self.tp(x + w, y + h);
            self.fill_box_device(x0.min(x1), y0.min(y1), (x1 - x0).abs(), (y1 - y0).abs(), ink);
        } else {
            let quad = vec![
                self.tp(x, y),
                self.tp(x + w, y),
                self.tp(x + w, y + h),
                self.tp(x, y + h),
            ];
            self.fill_poly_ink(&quad, ink);
        }
    }

    fn fill_box_device(&mut self, x: f32, y: f32, w: f32, h: f32, ink: Ink) {
        let x0 = x.floor() as i32;
        let y0 = y.floor() as i32;
        let x1 = (x + w).ceil() as i32;
        let y1 = (y + h).ceil() as i32;
        for yy in y0..y1 {
            for xx in x0..x1 {
                let c = self.ink_at(ink, xx, yy);
                self.blend(xx, yy, c);
            }
        }
    }

    pub fn clear_rect(&mut self, x: f32, y: f32, w: f32, h: f32) {
        let (ax, ay) = self.tp(x, y);
        let (bx, by) = self.tp(x + w, y + h);
        let fx0 = ax.min(bx).floor().max(0.0);
        let fy0 = ay.min(by).floor().max(0.0);
        let fx1 = (ax.max(bx).ceil()).max(0.0);
        let fy1 = (ay.max(by).ceil()).max(0.0);
        let x0 = fx0 as usize;
        let y0 = fy0 as usize;
        let x1 = (fx1 as usize).min(self.w);
        let y1 = (fy1 as usize).min(self.h);
        for yy in y0..y1 {
            for xx in x0..x1 {
                if let Some((cx, cy, cw, ch)) = self.clip {
                    let px = xx as f32 + 0.5;
                    let py = yy as f32 + 0.5;
                    if px < cx || py < cy || px >= cx + cw || py >= cy + ch {
                        continue;
                    }
                }
                let o = (yy * self.w + xx) * 4;
                self.data[o..o + 4].fill(0);
            }
        }
    }

    // ---------- 路径 ----------

    pub fn begin_path(&mut self) {
        self.path.clear();
        self.cur.clear();
    }

    pub fn move_to(&mut self, x: f32, y: f32) {
        if self.cur.len() > 1 {
            let done = std::mem::take(&mut self.cur);
            self.path.push(done);
        }
        self.cur = vec![self.tp(x, y)];
    }

    pub fn line_to(&mut self, x: f32, y: f32) {
        let p = self.tp(x, y);
        self.cur.push(p);
    }

    pub fn rect(&mut self, x: f32, y: f32, w: f32, h: f32) {
        let quad = vec![
            self.tp(x, y),
            self.tp(x + w, y),
            self.tp(x + w, y + h),
            self.tp(x, y + h),
        ];
        self.path.push(quad);
    }

    pub fn close_path(&mut self) {
        if self.cur.len() > 1 {
            let done = std::mem::take(&mut self.cur);
            self.path.push(done);
        }
    }

    pub fn arc(&mut self, cx: f32, cy: f32, r: f32, a0: f32, a1: f32) {
        let steps = ((a1 - a0).abs() * r / 3.0).ceil().clamp(8.0, 64.0) as usize;
        for i in 0..=steps {
            let t = a0 + (a1 - a0) * (i as f32 / steps as f32);
            let p = self.tp(cx + r * t.cos(), cy + r * t.sin());
            self.cur.push(p);
        }
    }

    /// 扫描线填充（even-odd），按 y+0.5 采样
    pub fn fill(&mut self, c: Color) {
        self.fill_ink(Ink::Solid(c));
    }

    pub fn fill_ink(&mut self, ink: Ink) {
        let mut polys = std::mem::take(&mut self.path);
        if self.cur.len() > 1 {
            polys.push(std::mem::take(&mut self.cur));
        }
        self.cur.clear();
        for poly in polys {
            self.fill_poly_ink(&poly, ink);
        }
    }

    fn fill_poly_ink(&mut self, pts: &[(f32, f32)], ink: Ink) {
        if pts.len() < 3 {
            return;
        }
        let y0 = pts.iter().map(|p| p.1).fold(f32::INFINITY, f32::min).max(0.0);
        let y1 = pts.iter().map(|p| p.1).fold(f32::NEG_INFINITY, f32::max);
        let y0 = y0.floor() as i32;
        let y1 = y1.ceil().min(self.h as f32) as i32;
        for y in y0..y1 {
            let sy = y as f32 + 0.5;
            let mut xs: Vec<f32> = Vec::new();
            for i in 0..pts.len() {
                let (ax, ay) = pts[i];
                let (bx, by) = pts[(i + 1) % pts.len()];
                if (ay <= sy && by > sy) || (by <= sy && ay > sy) {
                    let t = (sy - ay) / (by - ay);
                    xs.push(ax + (bx - ax) * t);
                }
            }
            xs.sort_by(|a, b| a.partial_cmp(b).unwrap_or(std::cmp::Ordering::Equal));
            let mut i = 0;
            while i + 1 < xs.len() {
                let xa = xs[i].max(0.0);
                let xb = xs[i + 1].min(self.w as f32);
                let mut x = xa.floor() as i32;
                while (x as f32) < xb {
                    let c = self.ink_at(ink, x, y);
                    self.blend(x, y, c);
                    x += 1;
                }
                i += 2;
            }
        }
    }

    /// 描边：每段扩成一个宽 `lw` 的四边形再填充（butt cap，够画图表）
    pub fn stroke(&mut self, c: Color, lw: f32) {
        self.stroke_ink(Ink::Solid(c), lw);
    }

    pub fn stroke_ink(&mut self, ink: Ink, lw: f32) {
        let mut polys = std::mem::take(&mut self.path);
        if self.cur.len() > 1 {
            polys.push(std::mem::take(&mut self.cur));
        }
        self.cur.clear();
        let hw = (lw.max(1.0)) / 2.0;
        for poly in polys {
            for i in 0..poly.len().saturating_sub(1) {
                let (ax, ay) = poly[i];
                let (bx, by) = poly[i + 1];
                let dx = bx - ax;
                let dy = by - ay;
                let len = (dx * dx + dy * dy).sqrt();
                if len < 0.01 {
                    continue;
                }
                let (nx, ny) = (-dy / len * hw, dx / len * hw);
                let quad = vec![
                    (ax + nx, ay + ny),
                    (bx + nx, by + ny),
                    (bx - nx, by - ny),
                    (ax - nx, ay - ny),
                ];
                self.fill_poly_ink(&quad, ink);
            }
            // 圆点接头，免得折线看起来断
            for p in &poly {
                let cx = p.0;
                let cy = p.1;
                let steps = 8;
                let pts: Vec<(f32, f32)> = (0..steps)
                    .map(|k| {
                        let t = k as f32 / steps as f32 * std::f32::consts::TAU;
                        (cx + hw * t.cos(), cy + hw * t.sin())
                    })
                    .collect();
                self.fill_poly_ink(&pts, ink);
            }
        }
    }

    /// `fillText(text, x, y)`：把文字光栅进画布。`y` 是基线，受变换影响。
    pub fn fill_text(
        &mut self,
        fonts: &mut crate::font::Fonts,
        text: &str,
        x: f32,
        y: f32,
        size: f32,
        c: Color,
    ) {
        let (dx, dy) = self.tp(x, y);
        let mut pen = dx;
        for ch in text.chars() {
            let Some(g) = fonts.glyph(crate::style::Family::Sans, size, ch, false, false) else {
                continue;
            };
            let gx = pen + g.left;
            let gy = dy - g.top;
            let ox = gx.round() as i32;
            let oy = gy.round() as i32;
            for row in 0..g.h {
                for col in 0..g.w {
                    let cov = g.cov[row * g.w + col] as f32 / 255.0;
                    if cov > 0.0 {
                        self.blend_cov(ox + col as i32, oy + row as i32, c, cov);
                    }
                }
            }
            pen += g.advance;
        }
    }

    /// `measureText(text).width`
    pub fn measure_text(&mut self, fonts: &mut crate::font::Fonts, text: &str, size: f32) -> f32 {
        fonts.text_width(crate::style::Family::Sans, size, text, false, false)
    }

    /// `drawImage(src, dx, dy[, dw, dh])`：把另一块画布搬进来（最近邻采样）
    pub fn draw_image(&mut self, src: &Canvas, dx: f32, dy: f32, dw: Option<f32>, dh: Option<f32>) {
        let w = dw.unwrap_or(src.w as f32);
        let h = dh.unwrap_or(src.h as f32);
        if w.abs() < 0.5 || h.abs() < 0.5 {
            return;
        }
        let (ax, ay) = self.tp(dx, dy);
        let (bx, by) = self.tp(dx + w, dy + h);
        let x0 = ax.min(bx);
        let y0 = ay.min(by);
        let pw = (bx - ax).abs();
        let ph = (by - ay).abs();
        let x_start = x0.floor() as i32;
        let y_start = y0.floor() as i32;
        let x_end = (x0 + pw).ceil() as i32;
        let y_end = (y0 + ph).ceil() as i32;
        for yy in y_start..y_end {
            if yy < 0 || yy >= self.h as i32 {
                continue;
            }
            let v = ((yy as f32 + 0.5 - y0) / ph).clamp(0.0, 0.999_9);
            let sy = (v * src.h as f32) as usize;
            for xx in x_start..x_end {
                if xx < 0 || xx >= self.w as i32 {
                    continue;
                }
                let u = ((xx as f32 + 0.5 - x0) / pw).clamp(0.0, 0.999_9);
                let sx = (u * src.w as f32) as usize;
                let so = (sy.min(src.h - 1) * src.w + sx.min(src.w - 1)) * 4;
                let c = Color {
                    r: src.data[so],
                    g: src.data[so + 1],
                    b: src.data[so + 2],
                    a: src.data[so + 3],
                };
                self.blend(xx, yy, c);
            }
        }
    }
}

/// JS 的 `fillStyle = "#2f6fd0"` → `Color`
pub fn color_of(s: &str) -> Color {
    crate::css::parse_color(s.trim()).unwrap_or(Color { r: 0, g: 0, b: 0, a: 255 })
}

#[cfg(test)]
mod canvas_tests {
    use super::*;
    use crate::css::Color;

    fn px(c: &Canvas, x: usize, y: usize) -> [u8; 4] {
        let o = (y * c.w + x) * 4;
        [c.data[o], c.data[o + 1], c.data[o + 2], c.data[o + 3]]
    }

    fn red() -> Color {
        Color { r: 255, g: 0, b: 0, a: 255 }
    }

    #[test]
    fn fills_rect_and_clear() {
        let mut c = Canvas::new(20, 20);
        c.fill_rect(2.0, 3.0, 5.0, 4.0, red());
        assert_eq!(px(&c, 3, 4), [255, 0, 0, 255]);
        assert_eq!(px(&c, 1, 4), [0, 0, 0, 0]);
        c.clear_rect(0.0, 0.0, 20.0, 20.0);
        assert_eq!(px(&c, 3, 4), [0, 0, 0, 0]);
    }

    #[test]
    fn transform_translate_scale() {
        let mut c = Canvas::new(40, 40);
        c.translate(10.0, 5.0);
        c.fill_rect(0.0, 0.0, 4.0, 4.0, red());
        assert_eq!(px(&c, 11, 6), [255, 0, 0, 255]);
        assert_eq!(px(&c, 1, 1), [0, 0, 0, 0]);

        c.save();
        c.scale(2.0, 2.0);
        let blue = Color { r: 0, g: 0, b: 255, a: 255 };
        c.fill_rect(10.0, 10.0, 4.0, 4.0, blue);
        assert_eq!(px(&c, 32, 27), [0, 0, 255, 255]);
        c.restore();
        assert_eq!(c.matrix(), [1.0, 0.0, 0.0, 1.0, 10.0, 5.0]);
    }

    #[test]
    fn rotate_moves_the_corner() {
        let mut c = Canvas::new(60, 60);
        c.translate(30.0, 30.0);
        c.rotate(std::f32::consts::FRAC_PI_2);
        // 旋转 90° 之后，本地 +x 方向变成设备 +y
        c.fill_rect(10.0, -2.0, 10.0, 4.0, red());
        assert_eq!(px(&c, 30, 42)[0], 255);
        assert_eq!(px(&c, 42, 30)[3], 0);
    }

    #[test]
    fn clip_blocks_outside() {
        let mut c = Canvas::new(30, 30);
        c.clip_rect(5.0, 5.0, 10.0, 10.0);
        c.fill_rect(0.0, 0.0, 30.0, 30.0, red());
        assert_eq!(px(&c, 6, 6), [255, 0, 0, 255]);
        assert_eq!(px(&c, 2, 2), [0, 0, 0, 0]);
        assert_eq!(px(&c, 20, 20), [0, 0, 0, 0]);
    }

    #[test]
    fn linear_gradient_runs_left_to_right() {
        let mut c = Canvas::new(20, 4);
        let mut g = Gradient::linear(0.0, 0.0, 20.0, 0.0);
        g.add_stop(0.0, Color { r: 0, g: 0, b: 0, a: 255 });
        g.add_stop(1.0, Color { r: 255, g: 255, b: 255, a: 255 });
        c.fill_rect_ink(0.0, 0.0, 20.0, 4.0, Ink::Grad(&g));
        let left = px(&c, 1, 2);
        let right = px(&c, 18, 2);
        assert!(left[0] < 40, "左端应该接近黑，实际 {left:?}");
        assert!(right[0] > 200, "右端应该接近白，实际 {right:?}");
    }

    #[test]
    fn radial_gradient_is_brighter_at_center() {
        let mut c = Canvas::new(40, 40);
        let mut g = Gradient::radial(20.0, 20.0, 0.0, 20.0, 20.0, 20.0);
        g.add_stop(0.0, Color { r: 255, g: 255, b: 255, a: 255 });
        g.add_stop(1.0, Color { r: 0, g: 0, b: 0, a: 255 });
        c.fill_rect_ink(0.0, 0.0, 40.0, 40.0, Ink::Grad(&g));
        assert!(px(&c, 20, 20)[0] > 220);
        assert!(px(&c, 1, 20)[0] < 80);
    }

    #[test]
    fn global_alpha_softens() {
        let mut c = Canvas::new(10, 10);
        c.global_alpha = 0.5;
        c.fill_rect(0.0, 0.0, 10.0, 10.0, red());
        let p = px(&c, 5, 5);
        assert!((p[3] as i32 - 128).abs() <= 2, "alpha 应约 128，实际 {p:?}");
    }

    #[test]
    fn draw_image_copies_pixels() {
        let mut src = Canvas::new(4, 4);
        src.fill_rect(0.0, 0.0, 4.0, 4.0, Color { r: 0, g: 200, b: 40, a: 255 });
        let mut dst = Canvas::new(10, 10);
        dst.draw_image(&src, 2.0, 2.0, None, None);
        assert_eq!(px(&dst, 3, 3), [0, 200, 40, 255]);
        assert_eq!(px(&dst, 7, 7), [0, 0, 0, 0]);
    }

    #[test]
    fn fills_triangle_by_scanline() {
        let mut c = Canvas::new(20, 20);
        let g = Color { r: 0, g: 255, b: 0, a: 255 };
        c.begin_path();
        c.move_to(1.0, 1.0);
        c.line_to(18.0, 1.0);
        c.line_to(1.0, 18.0);
        c.close_path();
        c.fill(g);
        assert_eq!(px(&c, 2, 2), [0, 255, 0, 255]);
        assert_eq!(px(&c, 15, 15), [0, 0, 0, 0]);
    }

    #[test]
    fn strokes_a_line() {
        let mut c = Canvas::new(20, 20);
        let g = Color { r: 0, g: 0, b: 255, a: 255 };
        c.begin_path();
        c.move_to(2.0, 10.0);
        c.line_to(18.0, 10.0);
        c.stroke(g, 2.0);
        assert_eq!(px(&c, 10, 10)[2], 255);
        assert_eq!(px(&c, 10, 2)[3], 0);
    }

    #[test]
    fn arc_makes_a_ring_outline() {
        let mut c = Canvas::new(40, 40);
        let g = Color { r: 0, g: 0, b: 0, a: 255 };
        c.begin_path();
        c.arc(20.0, 20.0, 12.0, 0.0, std::f32::consts::TAU);
        c.stroke(g, 2.0);
        assert_eq!(px(&c, 32, 20)[3], 255);
        assert_eq!(px(&c, 20, 20)[3], 0);
    }

    #[test]
    fn color_parsing() {
        assert_eq!(color_of("#ff0000"), Color { r: 255, g: 0, b: 0, a: 255 });
        assert_eq!(color_of("rgb(0,128,0)"), Color { r: 0, g: 128, b: 0, a: 255 });
    }
}
