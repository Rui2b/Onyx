//! 极简 SVG 光栅化器。
//!
//! 覆盖范围：`<rect> <circle> <ellipse> <line> <polyline> <polygon> <path>`，
//! `fill` / `stroke` / `fill-opacity` / `opacity` / `transform`（translate/
//! scale/rotate/matrix）与 `viewBox` 缩放。`<text>` 与滤镜、渐变、裁剪路径
//! 暂不支持（用纯几何填充会失真，不如明确留白）。
//!
//! 填充算法：多边形按 4× 纵向超采样扫描线求覆盖率，横向用解析覆盖率，
//! 因此斜边和圆边缘有 4 级灰度过渡，不会出现硬锯齿。

use crate::png::Bitmap;

#[derive(Debug)]
struct El {
    name: String,
    attrs: Vec<(String, String)>,
    children: Vec<El>,
    /// 直接文本内容（`<text>` 用）
    text: String,
}

impl El {
    fn attr(&self, k: &str) -> Option<&str> {
        self.attrs.iter().find(|(a, _)| a == k).map(|(_, v)| v.as_str())
    }
    fn num(&self, k: &str) -> Option<f32> {
        self.attr(k).and_then(|v| parse_len(v))
    }
}

/// 解析 `12` `12px` `12.5` 这类长度，百分比视为无效（SVG 里少见）
fn parse_len(v: &str) -> Option<f32> {
    let t = v.trim();
    let t = t.strip_suffix("px").unwrap_or(t);
    t.parse::<f32>().ok()
}

fn parse_color(v: &str) -> Option<[u8; 3]> {
    let t = v.trim();
    if let Some(h) = t.strip_prefix('#') {
        let n = h.len();
        let d = |s: &str| u8::from_str_radix(s, 16).ok();
        return match n {
            3 => {
                let r = d(&h[0..1])?;
                let g = d(&h[1..2])?;
                let b = d(&h[2..3])?;
                Some([r * 17, g * 17, b * 17])
            }
            6 => Some([d(&h[0..2])?, d(&h[2..4])?, d(&h[4..6])?]),
            _ => None,
        };
    }
    if t.starts_with("rgb(") {
        let inner = t.trim_start_matches("rgb(").trim_end_matches(')');
        let parts: Vec<&str> = inner.split(',').collect();
        if parts.len() == 3 {
            let f = |s: &str| -> Option<u8> {
                let s = s.trim();
                let v: f32 = s.parse().ok()?;
                Some(v.clamp(0.0, 255.0) as u8)
            };
            return Some([f(parts[0])?, f(parts[1])?, f(parts[2])?]);
        }
    }
    let c = match t {
        "black" => [0, 0, 0],
        "white" => [255, 255, 255],
        "red" => [255, 0, 0],
        "green" => [0, 128, 0],
        "lime" => [0, 255, 0],
        "blue" => [0, 0, 255],
        "yellow" => [255, 255, 0],
        "orange" => [255, 165, 0],
        "purple" => [128, 0, 128],
        "gray" | "grey" => [128, 128, 128],
        "silver" => [192, 192, 192],
        "navy" => [0, 0, 128],
        "teal" => [0, 128, 128],
        "maroon" => [128, 0, 0],
        "olive" => [128, 128, 0],
        "aqua" | "cyan" => [0, 255, 255],
        "fuchsia" | "magenta" => [255, 0, 255],
        "pink" => [255, 192, 203],
        "brown" => [165, 42, 42],
        "gold" => [255, 215, 0],
        "transparent" | "none" => return None,
        _ => return None,
    };
    Some(c)
}

// ---------------------------------------------------------------- XML 解析

/// 按字符索引比较一段 ASCII 前缀（避免把字符索引当字节索引用）
fn chars_at(b: &[char], i: usize, pat: &str) -> bool {
    pat.chars().enumerate().all(|(k, c)| b.get(i + k) == Some(&c))
}

fn find_chars(b: &[char], from: usize, pat: &str) -> Option<usize> {
    let n: Vec<char> = pat.chars().collect();
    if n.is_empty() || from >= b.len() {
        return None;
    }
    (from..b.len()).find(|&i| chars_at(b, i, pat))
}

fn parse_xml(src: &str) -> El {
    let bytes: Vec<char> = src.chars().collect();
    let mut i = 0usize;
    let mut stack: Vec<El> = vec![El { name: "#root".into(), attrs: Vec::new(), children: Vec::new(), text: String::new() }];
    while i < bytes.len() {
        if bytes[i] != '<' {
            let st = i;
            while i < bytes.len() && bytes[i] != '<' {
                i += 1;
            }
            if let Some(top) = stack.last_mut() {
                top.text.extend(bytes[st..i].iter());
            }
            continue;
        }
        if chars_at(&bytes, i, "<!--") {
            i = find_chars(&bytes, i, "-->").map(|k| k + 3).unwrap_or(bytes.len());
            continue;
        }
        if chars_at(&bytes, i, "<?") || chars_at(&bytes, i, "<!") {
            i = find_chars(&bytes, i, ">").map(|k| k + 1).unwrap_or(bytes.len());
            continue;
        }
        if chars_at(&bytes, i, "</") {
            let end = find_chars(&bytes, i, ">").map(|k| k + 1).unwrap_or(bytes.len());
            if stack.len() > 1 {
                let done = stack.pop().unwrap();
                stack.last_mut().unwrap().children.push(done);
            }
            i = end;
            continue;
        }
        // 开始标签
        let mut j = i + 1;
        let mut name = String::new();
        while j < bytes.len() && !bytes[j].is_whitespace() && bytes[j] != '>' && bytes[j] != '/' {
            name.push(bytes[j]);
            j += 1;
        }
        let mut el = El { name, attrs: Vec::new(), children: Vec::new(), text: String::new() };
        // 属性
        loop {
            while j < bytes.len() && bytes[j].is_whitespace() {
                j += 1;
            }
            if j >= bytes.len() {
                break;
            }
            if bytes[j] == '>' || bytes[j] == '/' {
                break;
            }
            let mut k = String::new();
            while j < bytes.len() && bytes[j] != '=' && !bytes[j].is_whitespace() && bytes[j] != '>' {
                k.push(bytes[j]);
                j += 1;
            }
            while j < bytes.len() && bytes[j].is_whitespace() {
                j += 1;
            }
            if j < bytes.len() && bytes[j] == '=' {
                j += 1;
                while j < bytes.len() && bytes[j].is_whitespace() {
                    j += 1;
                }
                let quote = if j < bytes.len() && (bytes[j] == '"' || bytes[j] == '\'') {
                    let q = bytes[j];
                    j += 1;
                    q
                } else {
                    ' '
                };
                let mut v = String::new();
                while j < bytes.len() && bytes[j] != quote && bytes[j] != '>' {
                    v.push(bytes[j]);
                    j += 1;
                }
                if j < bytes.len() && bytes[j] == quote {
                    j += 1;
                }
                el.attrs.push((k, v));
            }
        }
        let self_close = j < bytes.len() && bytes[j] == '/';
        if j < bytes.len() {
            j += 1;
        }
        if self_close {
            stack.last_mut().unwrap().children.push(el);
        } else {
            stack.push(el);
        }
        i = j;
    }
    while stack.len() > 1 {
        let done = stack.pop().unwrap();
        stack.last_mut().unwrap().children.push(done);
    }
    stack.pop().unwrap()
}

// ------------------------------------------------------------ 仿射变换

#[derive(Clone, Copy, Debug)]
struct Aff([f32; 6]);

impl Aff {
    fn id() -> Self {
        Aff([1.0, 0.0, 0.0, 1.0, 0.0, 0.0])
    }
    fn apply(&self, x: f32, y: f32) -> (f32, f32) {
        let m = self.0;
        (m[0] * x + m[2] * y + m[4], m[1] * x + m[3] * y + m[5])
    }
    /// self ∘ other（先 other 后 self）
    fn then(&self, other: &Aff) -> Aff {
        let a = self.0;
        let b = other.0;
        Aff([
            a[0] * b[0] + a[2] * b[1],
            a[1] * b[0] + a[3] * b[1],
            a[0] * b[2] + a[2] * b[3],
            a[1] * b[2] + a[3] * b[3],
            a[0] * b[4] + a[2] * b[5] + a[4],
            a[1] * b[4] + a[3] * b[5] + a[5],
        ])
    }
}

fn parse_transform(v: &str) -> Aff {
    let mut out = Aff::id();
    let mut rest = v;
    while let Some(open) = rest.find('(') {
        let name = rest[..open].trim().trim_matches(',');
        let Some(close) = rest[open..].find(')') else { break };
        let args: Vec<f32> = rest[open + 1..open + close]
            .split(|c: char| c == ',' || c.is_whitespace())
            .filter(|s| !s.is_empty())
            .filter_map(|s| s.parse::<f32>().ok())
            .collect();
        let m = match name {
            "translate" if !args.is_empty() => {
                Aff([1.0, 0.0, 0.0, 1.0, args[0], *args.get(1).unwrap_or(&0.0)])
            }
            "scale" if !args.is_empty() => {
                let s = args[0];
                Aff([s, 0.0, 0.0, *args.get(1).unwrap_or(&s), 0.0, 0.0])
            }
            "rotate" if !args.is_empty() => {
                let r = args[0].to_radians();
                let (c, s) = (r.cos(), r.sin());
                let rot = Aff([c, s, -s, c, 0.0, 0.0]);
                if args.len() >= 3 {
                    let (cx, cy) = (args[1], args[2]);
                    Aff([1.0, 0.0, 0.0, 1.0, cx, cy])
                        .then(&rot)
                        .then(&Aff([1.0, 0.0, 0.0, 1.0, -cx, -cy]))
                } else {
                    rot
                }
            }
            "matrix" if args.len() >= 6 => {
                Aff([args[0], args[1], args[2], args[3], args[4], args[5]])
            }
            _ => Aff::id(),
        };
        out = out.then(&m);
        rest = &rest[(open + close + 1)..];
    }
    out
}

// ------------------------------------------------------------ 路径解析

/// 把 path 的 `d` 展开成折线（曲线按 12 段折线近似）
fn path_points(d: &str) -> Vec<Vec<(f32, f32)>> {
    let mut subs: Vec<Vec<(f32, f32)>> = Vec::new();
    let mut cur: Vec<(f32, f32)> = Vec::new();
    let _nums: Vec<char> = Vec::new();
    let mut cmd = ' ';
    let mut x = 0.0f32;
    let mut y = 0.0f32;
    let mut sx = 0.0f32;
    let mut sy = 0.0f32;
    let mut last_ctrl: Option<(f32, f32)> = None;

    let mut tokens: Vec<(char, Vec<f32>)> = Vec::new();
    let bytes: Vec<char> = d.chars().collect();
    let mut i = 0usize;
    while i < bytes.len() {
        let c = bytes[i];
        i += 1;
        if !c.is_ascii_alphabetic() {
            continue;
        }
        cmd = c;
        let mut args: Vec<f32> = Vec::new();
        loop {
            while i < bytes.len() && (bytes[i] == ',' || bytes[i].is_whitespace()) {
                i += 1;
            }
            if i >= bytes.len() || bytes[i].is_ascii_alphabetic() {
                break;
            }
            let st = i;
            if bytes[i] == '-' || bytes[i] == '+' {
                i += 1;
            }
            let mut seen_dot = false;
            while i < bytes.len()
                && (bytes[i].is_ascii_digit() || (bytes[i] == '.' && !seen_dot))
            {
                if bytes[i] == '.' {
                    seen_dot = true;
                }
                i += 1;
            }
            if i == st {
                i += 1;
                continue;
            }
            if let Ok(v) = bytes[st..i].iter().collect::<String>().parse::<f32>() {
                args.push(v);
            }
        }
        tokens.push((cmd, args));
    }

    for (c, args) in tokens {
        let rel = c.is_ascii_lowercase();
        let mut it = args.iter();
        match c.to_ascii_uppercase() {
            'M' => {
                let mut first = true;
                while let (Some(a), Some(b)) = (it.next(), it.next()) {
                    let (mut px, mut py) = (*a, *b);
                    if rel {
                        px += x;
                        py += y;
                    }
                    if first {
                        if cur.len() > 1 {
                            subs.push(std::mem::take(&mut cur));
                        } else {
                            cur.clear();
                        }
                        x = px;
                        y = py;
                        sx = px;
                        sy = py;
                        cur.push((x, y));
                        first = false;
                    } else {
                        x = px;
                        y = py;
                        cur.push((x, y));
                    }
                }
                last_ctrl = None;
            }
            'L' => {
                while let (Some(a), Some(b)) = (it.next(), it.next()) {
                    let (mut px, mut py) = (*a, *b);
                    if rel {
                        px += x;
                        py += y;
                    }
                    x = px;
                    y = py;
                    cur.push((x, y));
                }
                last_ctrl = None;
            }
            'H' => {
                while let Some(a) = it.next() {
                    let px = if rel { *a + x } else { *a };
                    x = px;
                    cur.push((x, y));
                }
                last_ctrl = None;
            }
            'V' => {
                while let Some(a) = it.next() {
                    let py = if rel { *a + y } else { *a };
                    y = py;
                    cur.push((x, y));
                }
                last_ctrl = None;
            }
            'C' => {
                while let (Some(a), Some(b), Some(cc), Some(dd), Some(e), Some(f)) =
                    (it.next(), it.next(), it.next(), it.next(), it.next(), it.next())
                {
                    let (mut c1x, mut c1y, mut c2x, mut c2y, mut px, mut py) =
                        (*a, *b, *cc, *dd, *e, *f);
                    if rel {
                        c1x += x;
                        c1y += y;
                        c2x += x;
                        c2y += y;
                        px += x;
                        py += y;
                    }
                    flatten_cubic(&mut cur, x, y, c1x, c1y, c2x, c2y, px, py);
                    last_ctrl = Some((c2x, c2y));
                    x = px;
                    y = py;
                }
            }
            'S' => {
                while let (Some(cc), Some(dd), Some(e), Some(f)) =
                    (it.next(), it.next(), it.next(), it.next())
                {
                    let (mut c2x, mut c2y, mut px, mut py) = (*cc, *dd, *e, *f);
                    if rel {
                        c2x += x;
                        c2y += y;
                        px += x;
                        py += y;
                    }
                    let (c1x, c1y) = match last_ctrl {
                        Some((a, b)) => (2.0 * x - a, 2.0 * y - b),
                        None => (x, y),
                    };
                    flatten_cubic(&mut cur, x, y, c1x, c1y, c2x, c2y, px, py);
                    last_ctrl = Some((c2x, c2y));
                    x = px;
                    y = py;
                }
            }
            'Q' => {
                while let (Some(a), Some(b), Some(cc), Some(dd)) =
                    (it.next(), it.next(), it.next(), it.next())
                {
                    let (mut qx, mut qy, mut px, mut py) = (*a, *b, *cc, *dd);
                    if rel {
                        qx += x;
                        qy += y;
                        px += x;
                        py += y;
                    }
                    flatten_quad(&mut cur, x, y, qx, qy, px, py);
                    last_ctrl = Some((qx, qy));
                    x = px;
                    y = py;
                }
            }
            'A' | 'a' => {
                while let (Some(rx), Some(ry), Some(rot), Some(large), Some(sweep), Some(px), Some(py)) =
                    (it.next(), it.next(), it.next(), it.next(), it.next(), it.next(), it.next())
                {
                    let (mut ex, mut ey) = (*px, *py);
                    if rel {
                        ex += x;
                        ey += y;
                    }
                    arc_to_cubics(&mut cur, x, y, *rx, *ry, *rot, *large != 0.0, *sweep != 0.0, ex, ey);
                    x = ex;
                    y = ey;
                    last_ctrl = None;
                }
            }
            'Z' => {
                if !cur.is_empty() {
                    cur.push((sx, sy));
                    if cur.len() > 1 {
                        subs.push(std::mem::take(&mut cur));
                    }
                }
                x = sx;
                y = sy;
                last_ctrl = None;
            }
            _ => {}
        }
    }
    if cur.len() > 1 {
        subs.push(cur);
    }
    subs
}

/// SVG 的椭圆弧（A 命令）→ 若干三次贝塞尔（端点参数化，规范 F.6.5）
fn arc_to_cubics(
    cur: &mut Vec<(f32, f32)>,
    x1: f32,
    y1: f32,
    rx: f32,
    ry: f32,
    rot_deg: f32,
    large: bool,
    sweep: bool,
    x2: f32,
    y2: f32,
) {
    let mut rx = rx.abs();
    let mut ry = ry.abs();
    if rx == 0.0 || ry == 0.0 || (x1 == x2 && y1 == y2) {
        cur.push((x2, y2));
        return;
    }
    let phi = rot_deg.to_radians();
    let (sin_p, cos_p) = phi.sin_cos();
    let dx2 = (x1 - x2) / 2.0;
    let dy2 = (y1 - y2) / 2.0;
    let x1p = cos_p * dx2 + sin_p * dy2;
    let y1p = -sin_p * dx2 + cos_p * dy2;
    // 半径不够大时按规范放大
    let lam = (x1p * x1p) / (rx * rx) + (y1p * y1p) / (ry * ry);
    if lam > 1.0 {
        let k = lam.sqrt();
        rx *= k;
        ry *= k;
    }
    let sign = if large != sweep { 1.0 } else { -1.0 };
    let num = rx * rx * ry * ry - rx * rx * y1p * y1p - ry * ry * x1p * x1p;
    let den = rx * rx * y1p * y1p + ry * ry * x1p * x1p;
    let coef = sign * (num / den).max(0.0).sqrt();
    let cxp = coef * rx * y1p / ry;
    let cyp = -coef * ry * x1p / rx;
    let cx = cos_p * cxp - sin_p * cyp + (x1 + x2) / 2.0;
    let cy = sin_p * cxp + cos_p * cyp + (y1 + y2) / 2.0;
    let ang = |ux: f32, uy: f32, vx: f32, vy: f32| -> f32 {
        let dot = ux * vx + uy * vy;
        let len = (ux * ux + uy * uy).sqrt() * (vx * vx + vy * vy).sqrt();
        let mut a = (dot / len).clamp(-1.0, 1.0).acos();
        if ux * vy - uy * vx < 0.0 {
            a = -a;
        }
        a
    };
    let ux = (x1p - cxp) / rx;
    let uy = (y1p - cyp) / ry;
    let vx = (-x1p - cxp) / rx;
    let vy = (-y1p - cyp) / ry;
    let theta1 = ang(1.0, 0.0, ux, uy);
    let mut dtheta = ang(ux, uy, vx, vy);
    if !sweep && dtheta > 0.0 {
        dtheta -= std::f32::consts::TAU;
    } else if sweep && dtheta < 0.0 {
        dtheta += std::f32::consts::TAU;
    }
    let n = ((dtheta.abs() / (std::f32::consts::FRAC_PI_2)).ceil() as usize).max(1);
    let step = dtheta / n as f32;
    let k = 4.0 / 3.0 * (step / 4.0).tan();
    let mut t = theta1;
    for _ in 0..n {
        let (s0, c0) = t.sin_cos();
        let (s1, c1) = (t + step).sin_cos();
        // 单位圆上的点
        let p0 = (c0, s0);
        let p1 = (c1, s1);
        let c0t = (c0 - k * s0, s0 + k * c0);
        let c1t = (c1 + k * s1, s1 - k * c1);
        let map = |p: (f32, f32)| -> (f32, f32) {
            (rx * p.0 * cos_p - ry * p.1 * sin_p + cx, rx * p.0 * sin_p + ry * p.1 * cos_p + cy)
        };
        let (a0, b0) = map(p0);
        let (ca, cb) = map(c0t);
        let (da, db) = map(c1t);
        let (a1, b1) = map(p1);
        flatten_cubic(cur, a0, b0, ca, cb, da, db, a1, b1);
        t += step;
    }
}

fn flatten_cubic(cur: &mut Vec<(f32, f32)>, x0: f32, y0: f32, x1: f32, y1: f32, x2: f32, y2: f32, x3: f32, y3: f32) {
    const N: usize = 12;
    for i in 1..=N {
        let t = i as f32 / N as f32;
        let mt = 1.0 - t;
        let px = mt * mt * mt * x0 + 3.0 * mt * mt * t * x1 + 3.0 * mt * t * t * x2 + t * t * t * x3;
        let py = mt * mt * mt * y0 + 3.0 * mt * mt * t * y1 + 3.0 * mt * t * t * y2 + t * t * t * y3;
        cur.push((px, py));
    }
}

fn flatten_quad(cur: &mut Vec<(f32, f32)>, x0: f32, y0: f32, x1: f32, y1: f32, x2: f32, y2: f32) {
    const N: usize = 10;
    for i in 1..=N {
        let t = i as f32 / N as f32;
        let mt = 1.0 - t;
        let px = mt * mt * x0 + 2.0 * mt * t * x1 + t * t * x2;
        let py = mt * mt * y0 + 2.0 * mt * t * y1 + t * t * y2;
        cur.push((px, py));
    }
}

// ------------------------------------------------------------- 光栅化

struct Canvas {
    w: usize,
    h: usize,
    /// 累积覆盖率，>1 按遮罩处理（重叠处不加倍）
    cov: Vec<f32>,
    out: Bitmap,
}

impl Canvas {
    fn new(w: usize, h: usize) -> Self {
        Canvas { w, h, cov: vec![0.0; w * h], out: Bitmap::new(w, h, [0, 0, 0, 0]) }
    }

    /// 把当前覆盖率当遮罩，用纯色叠到输出位图，然后清空覆盖率
    fn flush(&mut self, rgb: [u8; 3], alpha: f32) {
        self.flush_paint(alpha, &|_, _| (rgb, 1.0));
    }

    /// 把当前覆盖率当遮罩，逐像素取色（渐变）后叠到输出位图
    fn flush_paint(&mut self, alpha: f32, pick: &dyn Fn(f32, f32) -> ([u8; 3], f32)) {
        let Canvas { w, h, cov, out } = self;
        let n = *w * *h;
        for i in 0..n {
            let c = cov[i].clamp(0.0, 1.0) * alpha;
            if c <= 0.001 {
                cov[i] = 0.0;
                continue;
            }
            let (rgb, ga) = pick((i % *w) as f32 + 0.5, (i / *w) as f32 + 0.5);
            let c = c * ga;
            if c <= 0.001 {
                continue;
            }
            cov[i] = 0.0;
            let o = i * 4;
            let da = out.data[o + 3] as f32 / 255.0;
            let na = c + da * (1.0 - c);
            if na <= 0.0 {
                continue;
            }
            for k in 0..3 {
                let dst = out.data[o + k] as f32;
                let src = rgb[k] as f32;
                out.data[o + k] =
                    ((src * c + dst * da * (1.0 - c)) / na).round().clamp(0.0, 255.0) as u8;
            }
            out.data[o + 3] = (na * 255.0).round().clamp(0.0, 255.0) as u8;
        }
    }

    /// 用一组多边形当裁剪区：覆盖率落在区外的清零
    fn mask(&mut self, polys: &[Vec<(f32, f32)>]) {
        if polys.is_empty() {
            self.cov.iter_mut().for_each(|c| *c = 0.0);
            return;
        }
        let (w, h) = (self.w, self.h);
        for y in 0..h {
            for x in 0..w {
                let cov = &mut self.cov[y * w + x];
                if *cov <= 0.0 {
                    continue;
                }
                if !point_in_polys(polys, x as f32 + 0.5, y as f32 + 0.5) {
                    *cov = 0.0;
                }
            }
        }
    }

    /// 直接混合一个像素（文字用）
    fn blend(&mut self, x: i64, y: i64, rgb: [u8; 3], a: f32) {
        if x < 0 || y < 0 || x >= self.w as i64 || y >= self.h as i64 || a <= 0.001 {
            return;
        }
        let o = (y as usize * self.w + x as usize) * 4;
        let c = a.clamp(0.0, 1.0);
        let da = self.out.data[o + 3] as f32 / 255.0;
        let na = c + da * (1.0 - c);
        if na <= 0.0 {
            return;
        }
        for k in 0..3 {
            let dst = self.out.data[o + k] as f32;
            let src = rgb[k] as f32;
            self.out.data[o + k] =
                ((src * c + dst * da * (1.0 - c)) / na).round().clamp(0.0, 255.0) as u8;
        }
        self.out.data[o + 3] = (na * 255.0).round().clamp(0.0, 255.0) as u8;
    }

    /// 偶奇规则多边形填充（4× 纵向超采样 + 横向解析覆盖率）
    fn fill(&mut self, poly: &[(f32, f32)]) {
        if poly.len() < 3 {
            return;
        }
        let mut miny = f32::INFINITY;
        let mut maxy = f32::NEG_INFINITY;
        for p in poly {
            miny = miny.min(p.1);
            maxy = maxy.max(p.1);
        }
        let y0 = (miny.floor() as i64).max(0);
        let y1 = (maxy.ceil() as i64).min(self.h as i64);
        const SS: usize = 4;
        let mut xs: Vec<f32> = Vec::with_capacity(poly.len());
        for row in y0..y1 {
            for s in 0..SS {
                let sy = row as f32 + (s as f32 + 0.5) / SS as f32;
                xs.clear();
                for i in 0..poly.len() {
                    let (ax, ay) = poly[i];
                    let (bx, by) = poly[(i + 1) % poly.len()];
                    if (ay <= sy && by > sy) || (by <= sy && ay > sy) {
                        let t = (sy - ay) / (by - ay);
                        xs.push(ax + t * (bx - ax));
                    }
                }
                if xs.len() < 2 {
                    continue;
                }
                xs.sort_by(|a, b| a.partial_cmp(b).unwrap_or(std::cmp::Ordering::Equal));
                let w = 1.0 / SS as f32;
                let mut k = 0;
                while k + 1 < xs.len() {
                    let (mut xa, mut xb) = (xs[k], xs[k + 1]);
                    k += 2;
                    if xb < 0.0 || xa > self.w as f32 {
                        continue;
                    }
                    xa = xa.max(0.0);
                    xb = xb.min(self.w as f32);
                    if xb <= xa {
                        continue;
                    }
                    let i0 = xa.floor() as usize;
                    let i1 = (xb.ceil() as usize).min(self.w);
                    for i in i0..i1 {
                        let px0 = i as f32;
                        let px1 = px0 + 1.0;
                        let cover = (xb.min(px1) - xa.max(px0)).clamp(0.0, 1.0);
                        if cover > 0.0 {
                            self.cov[row as usize * self.w + i] += cover * w;
                        }
                    }
                }
            }
        }
    }
}

fn circle_poly(cx: f32, cy: f32, rx: f32, ry: f32) -> Vec<(f32, f32)> {
    let n = ((rx.max(ry) * 2.0) as usize).clamp(16, 96);
    (0..n)
        .map(|i| {
            let a = i as f32 / n as f32 * std::f32::consts::TAU;
            (cx + rx * a.cos(), cy + ry * a.sin())
        })
        .collect()
}

fn thick_line(x1: f32, y1: f32, x2: f32, y2: f32, w: f32) -> Vec<(f32, f32)> {
    let (dx, dy) = (x2 - x1, y2 - y1);
    let len = (dx * dx + dy * dy).sqrt();
    if len < 0.001 {
        return vec![];
    }
    let (nx, ny) = (-dy / len * w / 2.0, dx / len * w / 2.0);
    vec![
        (x1 + nx, y1 + ny),
        (x2 + nx, y2 + ny),
        (x2 - nx, y2 - ny),
        (x1 - nx, y1 - ny),
    ]
}

struct Ctx<'a> {
    canvas: &'a mut Canvas,
    /// 原始用户坐标 → 输出像素
    base: Aff,
    /// 内容包围盒（用户坐标），用于裁到 viewBox
    vb: (f32, f32, f32, f32),
    /// 渐变定义表
    grads: std::collections::HashMap<String, Grad>,
    /// 裁剪路径定义表
    clips: std::collections::HashMap<String, El>,
    /// 字体（首次遇到 <text> 才加载）
    fonts: Option<crate::font::Fonts>,
    /// 渐变采样用的兜底包围盒（像素）
    bbox: (f32, f32, f32, f32),
}

#[derive(Clone, Debug)]
enum Paint {
    None,
    Solid([u8; 3]),
    Grad(String),
}

impl Paint {
    fn parse(v: &str) -> Paint {
        let t = v.trim();
        let lower = t.to_ascii_lowercase();
        if lower == "none" || lower == "transparent" {
            return Paint::None;
        }
        if let Some(rest) = lower.strip_prefix("url(") {
            let id = rest.trim_end_matches(')').trim().trim_start_matches('#').to_string();
            return Paint::Grad(id);
        }
        match parse_color(t) {
            Some(c) => Paint::Solid(c),
            None => Paint::None,
        }
    }
}

#[derive(Debug, Clone)]
struct Stop {
    off: f32,
    rgb: [u8; 3],
    alpha: f32,
}

#[derive(Debug, Clone)]
enum GradKind {
    Linear { x1: f32, y1: f32, x2: f32, y2: f32 },
    Radial { cx: f32, cy: f32, r: f32 },
}

#[derive(Debug, Clone)]
struct Grad {
    kind: GradKind,
    /// 坐标按包围盒比例解释（objectBoundingBox，SVG 默认）
    bbox: bool,
    stops: Vec<Stop>,
}

fn parse_ratio(v: &str) -> Option<f32> {
    let t = v.trim();
    if let Some(n) = t.strip_suffix('%') {
        return n.trim().parse::<f32>().ok().map(|x| x / 100.0);
    }
    t.parse::<f32>().ok()
}

/// 收集文档里所有 `<linearGradient>` / `<radialGradient>` 定义
fn collect_grads(el: &El, out: &mut std::collections::HashMap<String, Grad>) {
    if el.name == "linearGradient" || el.name == "radialGradient" {
        if let Some(id) = el.attr("id") {
            let bbox = el
                .attr("gradientUnits")
                .map(|u| !u.contains("userSpaceOnUse"))
                .unwrap_or(true);
            let kind = if el.name == "linearGradient" {
                GradKind::Linear {
                    x1: el.attr("x1").and_then(parse_ratio).unwrap_or(0.0),
                    y1: el.attr("y1").and_then(parse_ratio).unwrap_or(0.0),
                    x2: el.attr("x2").and_then(parse_ratio).unwrap_or(1.0),
                    y2: el.attr("y2").and_then(parse_ratio).unwrap_or(0.0),
                }
            } else {
                GradKind::Radial {
                    cx: el.attr("cx").and_then(parse_ratio).unwrap_or(0.5),
                    cy: el.attr("cy").and_then(parse_ratio).unwrap_or(0.5),
                    r: el.attr("r").and_then(parse_ratio).unwrap_or(0.5),
                }
            };
            let mut stops: Vec<Stop> = Vec::new();
            for c in &el.children {
                if c.name != "stop" {
                    continue;
                }
                let off = c.attr("offset").and_then(parse_ratio).unwrap_or(0.0).clamp(0.0, 1.0);
                let rgb = c
                    .attr("stop-color")
                    .and_then(parse_color)
                    .or_else(|| c.attr("stop-color").and_then(|v| parse_color(v.trim())))
                    .unwrap_or([0, 0, 0]);
                let alpha = c.attr("stop-opacity").and_then(parse_ratio).unwrap_or(1.0);
                stops.push(Stop { off, rgb, alpha });
            }
            if !stops.is_empty() {
                out.insert(id.to_string(), Grad { kind, bbox, stops });
            }
        }
    }
    for c in &el.children {
        collect_grads(c, out);
    }
}

/// 收集所有 `<clipPath>` 定义（保留子树，应用时按当时的变换展开）
fn collect_clips(el: &El, out: &mut std::collections::HashMap<String, El>) {
    if el.name == "clipPath" {
        if let Some(id) = el.attr("id") {
            out.insert(id.to_string(), clone_el(el));
        }
    }
    for c in &el.children {
        collect_clips(c, out);
    }
}

fn clone_el(el: &El) -> El {
    El {
        name: el.name.clone(),
        attrs: el.attrs.clone(),
        children: el.children.iter().map(clone_el).collect(),
        text: el.text.clone(),
    }
}

fn clip_polys(def: &El, parent: Aff) -> Vec<Vec<(f32, f32)>> {
    let mut m = parent;
    if let Some(t) = def.attr("transform") {
        m = parent.then(&parse_transform(t));
    }
    let mut out: Vec<Vec<(f32, f32)>> = Vec::new();
    for p in shape_polys(def, 1.0) {
        out.push(p.into_iter().map(|(x, y)| m.apply(x, y)).collect());
    }
    for c in &def.children {
        out.extend(clip_polys(c, m));
    }
    out
}

/// 元素几何（用户坐标），描边在外部按折线展开
fn shape_polys(el: &El, sw: f32) -> Vec<Vec<(f32, f32)>> {
    let mut polys: Vec<Vec<(f32, f32)>> = Vec::new();
    match el.name.as_str() {
        "rect" => {
            let (x, y) = (el.num("x").unwrap_or(0.0), el.num("y").unwrap_or(0.0));
            let (w, h) = (el.num("width").unwrap_or(0.0), el.num("height").unwrap_or(0.0));
            let rx = el.num("rx").or_else(|| el.num("ry")).unwrap_or(0.0).min(w / 2.0);
            if w > 0.0 && h > 0.0 {
                if rx > 0.5 {
                    polys.push(round_rect(x, y, w, h, rx));
                } else {
                    polys.push(vec![(x, y), (x + w, y), (x + w, y + h), (x, y + h)]);
                }
            }
        }
        "circle" => {
            let (cx, cy) = (el.num("cx").unwrap_or(0.0), el.num("cy").unwrap_or(0.0));
            let r = el.num("r").unwrap_or(0.0);
            if r > 0.0 {
                polys.push(circle_poly(cx, cy, r, r));
            }
        }
        "ellipse" => {
            let (cx, cy) = (el.num("cx").unwrap_or(0.0), el.num("cy").unwrap_or(0.0));
            let (rx, ry) = (el.num("rx").unwrap_or(0.0), el.num("ry").unwrap_or(0.0));
            if rx > 0.0 && ry > 0.0 {
                polys.push(circle_poly(cx, cy, rx, ry));
            }
        }
        "line" => {
            let x1 = el.num("x1").unwrap_or(0.0);
            let y1 = el.num("y1").unwrap_or(0.0);
            let x2 = el.num("x2").unwrap_or(0.0);
            let y2 = el.num("y2").unwrap_or(0.0);
            let w = if sw > 0.0 { sw } else { 1.0 };
            polys.push(thick_line(x1, y1, x2, y2, w));
        }
        "polyline" | "polygon" => {
            if let Some(pts) = el.attr("points") {
                let nums: Vec<f32> = pts
                    .split(|c: char| c == ',' || c.is_whitespace())
                    .filter(|s| !s.is_empty())
                    .filter_map(|s| s.parse::<f32>().ok())
                    .collect();
                let mut poly = Vec::new();
                for pair in nums.chunks(2) {
                    if pair.len() == 2 {
                        poly.push((pair[0], pair[1]));
                    }
                }
                if el.name == "polygon" && poly.len() > 2 {
                    let first = poly[0];
                    poly.push(first);
                }
                polys.push(poly);
            }
        }
        "path" => {
            if let Some(d) = el.attr("d") {
                for p in path_points(d) {
                    polys.push(p);
                }
            }
        }
        _ => {}
    }
    polys
}

/// 圆角矩形：四角用三次贝塞尔近似（这里直接折线密采样）
fn round_rect(x: f32, y: f32, w: f32, h: f32, r: f32) -> Vec<(f32, f32)> {
    let mut p: Vec<(f32, f32)> = Vec::new();
    let r = r.min(w / 2.0).min(h / 2.0);
    let corner = |cx: f32, cy: f32, a0: f32| -> Vec<(f32, f32)> {
        const N: usize = 8;
        (0..=N)
            .map(|i| {
                let a = a0 + std::f32::consts::FRAC_PI_2 * (i as f32 / N as f32);
                (cx + r * a.cos(), cy + r * a.sin())
            })
            .collect()
    };
    // 左上 → 右上 → 右下 → 左下（角度自 180° 起顺时针在屏幕坐标里递减）
    p.extend(corner(x + r, y + r, std::f32::consts::PI));
    p.extend(corner(x + w - r, y + r, -std::f32::consts::FRAC_PI_2));
    p.extend(corner(x + w - r, y + h - r, 0.0));
    p.extend(corner(x + r, y + h - r, std::f32::consts::FRAC_PI_2));
    p
}

fn bbox_of(world: &[Vec<(f32, f32)>]) -> (f32, f32, f32, f32) {
    let mut x0 = f32::INFINITY;
    let mut y0 = f32::INFINITY;
    let mut x1 = f32::NEG_INFINITY;
    let mut y1 = f32::NEG_INFINITY;
    for p in world {
        for (x, y) in p {
            x0 = x0.min(*x);
            y0 = y0.min(*y);
            x1 = x1.max(*x);
            y1 = y1.max(*y);
        }
    }
    if !x0.is_finite() {
        return (0.0, 0.0, 0.0, 0.0);
    }
    (x0, y0, x1 - x0, y1 - y0)
}

fn sample_grad(g: &Grad, m: Aff, bb: (f32, f32, f32, f32), px: f32, py: f32) -> ([u8; 3], f32) {
    let (bx, by, bw, bh) = bb;
    let t = match g.kind {
        GradKind::Linear { x1, y1, x2, y2 } => {
            let (ax, ay, ex, ey) = if g.bbox {
                (bx + x1 * bw, by + y1 * bh, bx + x2 * bw, by + y2 * bh)
            } else {
                let a = m.apply(x1, y1);
                let e = m.apply(x2, y2);
                (a.0, a.1, e.0, e.1)
            };
            let (dx, dy) = (ex - ax, ey - ay);
            let l2 = dx * dx + dy * dy;
            if l2 <= 1e-6 {
                0.0
            } else {
                ((px - ax) * dx + (py - ay) * dy) / l2
            }
        }
        GradKind::Radial { cx, cy, r } => {
            let (ccx, ccy, rr) = if g.bbox {
                (bx + cx * bw, by + cy * bh, r * bw.max(bh))
            } else {
                let c = m.apply(cx, cy);
                let e = m.apply(cx + r, cy);
                (c.0, c.1, ((e.0 - c.0).powi(2) + (e.1 - c.1).powi(2)).sqrt())
            };
            if rr <= 1e-6 {
                0.0
            } else {
                (((px - ccx).powi(2) + (py - ccy).powi(2)).sqrt()) / rr
            }
        }
    }
    .clamp(0.0, 1.0);
    let st = &g.stops;
    if st.len() == 1 {
        return (st[0].rgb, st[0].alpha);
    }
    let mut i = 0;
    while i + 1 < st.len() && t > st[i + 1].off {
        i += 1;
    }
    let a = &st[i];
    let b = &st[(i + 1).min(st.len() - 1)];
    let span = b.off - a.off;
    let k = if span.abs() < 1e-6 { 0.0 } else { ((t - a.off) / span).clamp(0.0, 1.0) };
    let mut rgb = [0u8; 3];
    for c in 0..3 {
        rgb[c] = (a.rgb[c] as f32 * (1.0 - k) + b.rgb[c] as f32 * k).round().clamp(0.0, 255.0) as u8;
    }
    (rgb, a.alpha * (1.0 - k) + b.alpha * k)
}

/// 把一组元素里的文字拼起来（`<text>` / `<tspan>`）
fn text_of(el: &El) -> String {
    let mut s = String::new();
    let raw = el.text.clone();
    if !raw.trim().is_empty() {
        s.push_str(raw.trim());
    }
    for c in &el.children {
        let t = text_of(c);
        if !t.is_empty() {
            s.push_str(&t);
        }
    }
    s
}

fn draw_text(
    el: &El,
    m: Aff,
    paint: &Paint,
    op: f32,
    fs: f32,
    ctx: &mut Ctx,
) {
    let text = text_of(el);
    if text.is_empty() {
        return;
    }
    let size = el.num("font-size").unwrap_or(fs);
    let scale = (m.0[0] * m.0[0] + m.0[1] * m.0[1]).sqrt().max(0.01);
    let dev_size = (size * scale).clamp(1.0, 512.0);
    let bold = el
        .attr("font-weight")
        .map(|w| w == "bold" || w.parse::<f32>().map(|n| n >= 600.0).unwrap_or(false))
        .unwrap_or(false);
    let fam = match el.attr("font-family").unwrap_or("").to_ascii_lowercase() {
        f if f.contains("mono") => crate::style::Family::Mono,
        f if f.contains("serif") => crate::style::Family::Serif,
        _ => crate::style::Family::Sans,
    };
    if ctx.fonts.is_none() {
        ctx.fonts = Some(crate::font::Fonts::load_default());
    }
    let fonts = ctx.fonts.as_mut().unwrap();

    // 先量一遍总宽，用于 text-anchor
    let mut total = 0.0f32;
    for ch in text.chars() {
        if let Some(g) = fonts.glyph(fam, dev_size, ch, bold, false) {
            total += g.advance;
        }
    }
    let anchor = el.attr("text-anchor").unwrap_or("start");
    let mut pen = match anchor {
        "middle" => -total / 2.0,
        "end" => -total,
        _ => 0.0,
    };
    let (x, y) = (el.num("x").unwrap_or(0.0), el.num("y").unwrap_or(0.0));
    let origin = m.apply(x, y);
    let base_y = origin.1;
    let mut pen_x = origin.0 + pen * scale;
    pen = 0.0;
    let _ = pen;
    let bb = ctx.bbox;
    let grads = &ctx.grads;
    for ch in text.chars() {
        let g = match fonts.glyph(fam, dev_size, ch, bold, false) {
            Some(g) => g,
            None => continue,
        };
        if ch == ' ' {
            pen_x += g.advance;
            continue;
        }
        for row in 0..g.h {
            for col in 0..g.w {
                let cov = g.cov[row * g.w + col] as f32 / 255.0;
                if cov <= 0.0 {
                    continue;
                }
                let px = pen_x + g.left + col as f32;
                let py = base_y - g.top + row as f32;
                let (rgb, ga) = paint_at(paint, grads, m, bb, px + 0.5, py + 0.5);
                ctx.canvas.blend(px.round() as i64, py.round() as i64, rgb, cov * op * ga);
            }
        }
        pen_x += g.advance;
    }
}

fn paint_at(
    paint: &Paint,
    grads: &std::collections::HashMap<String, Grad>,
    m: Aff,
    bb: (f32, f32, f32, f32),
    px: f32,
    py: f32,
) -> ([u8; 3], f32) {
    match paint {
        Paint::None => ([0, 0, 0], 0.0),
        Paint::Solid(c) => (*c, 1.0),
        Paint::Grad(id) => match grads.get(id) {
            Some(g) => sample_grad(g, m, bb, px, py),
            None => ([0, 0, 0], 0.0),
        },
    }
}

fn walk(el: &El, parent: Aff, fill: Paint, stroke: Paint, stroke_w: f32, opacity: f32, fs: f32, ctx: &mut Ctx) {
    let mut m = parent;
    if let Some(t) = el.attr("transform") {
        m = parent.then(&parse_transform(t));
    }
    let mut f = fill;
    let mut s = stroke;
    let mut sw = stroke_w;
    let mut op = opacity;
    let mut fsize = fs;
    if let Some(v) = el.attr("fill") {
        f = Paint::parse(v);
    }
    if let Some(v) = el.attr("stroke") {
        s = Paint::parse(v);
    }
    if let Some(v) = el.attr("stroke-width") {
        if let Some(n) = parse_len(v) {
            sw = n;
        }
    }
    if let Some(v) = el.attr("opacity") {
        if let Some(n) = parse_len(v) {
            op *= n.clamp(0.0, 1.0);
        }
    }
    if let Some(n) = el.num("font-size") {
        fsize = n;
    }

    let polys = shape_polys(el, sw);

    // 世界坐标变换
    let mut world: Vec<Vec<(f32, f32)>> = polys
        .into_iter()
        .map(|p| p.into_iter().map(|(x, y)| m.apply(x, y)).collect())
        .collect();

    // 裁剪路径（元素自身带的 clip-path）
    let clip = el.attr("clip-path").and_then(|v| {
        let id = v.trim().trim_start_matches("url(").trim_end_matches(')').trim_start_matches('#');
        ctx.clips.get(id).map(|def| clip_polys(def, m))
    });

    let bb = bbox_of(&world);
    let alpha_f = op * fill_alpha(el, "fill-opacity");
    let alpha_s = op * fill_alpha(el, "stroke-opacity");

    // 描边：把折线展开成带宽度的四边形
    if !matches!(s, Paint::None) {
        let w = if sw > 0.0 { sw } else { 1.0 };
        let mut strokes: Vec<Vec<(f32, f32)>> = Vec::new();
        for p in &world {
            for i in 0..p.len().saturating_sub(1) {
                let q = thick_line(p[i].0, p[i].1, p[i + 1].0, p[i + 1].1, w);
                if !q.is_empty() {
                    strokes.push(q);
                }
            }
        }
        for q in &strokes {
            ctx.canvas.fill(q);
        }
        if let Some(cp) = &clip {
            ctx.canvas.mask(cp);
        }
        let sclone = s.clone();
        let grads = &ctx.grads;
        let bb2 = bbox_of(&strokes);
        let bbu = if bb2.2 > 0.0 { bb2 } else { bb };
        ctx.canvas.flush_paint(alpha_s, &|px, py| paint_at(&sclone, grads, m, bbu, px, py));
    }
    if !matches!(f, Paint::None) {
        for p in &world {
            ctx.canvas.fill(p);
        }
        if let Some(cp) = &clip {
            ctx.canvas.mask(cp);
        }
        let fclone = f.clone();
        let grads = &ctx.grads;
        ctx.canvas.flush_paint(alpha_f, &|px, py| paint_at(&fclone, grads, m, bb, px, py));
    }

    if el.name == "text" {
        draw_text(el, m, &f, op * alpha_of(el), fsize, ctx);
    }
    // 渐变/裁剪定义本身不参与绘制
    if el.name != "linearGradient"
        && el.name != "radialGradient"
        && el.name != "clipPath"
        && el.name != "defs"
    {
        for c in &el.children {
            walk(c, m, f.clone(), s.clone(), sw, op, fsize, ctx);
        }
    }
    world.clear();
}

fn alpha_of(el: &El) -> f32 {
    el.attr("fill-opacity").and_then(parse_len).map(|v| v.clamp(0.0, 1.0)).unwrap_or(1.0)
}

fn fill_alpha(el: &El, key: &str) -> f32 {
    el.attr(key)
        .and_then(parse_len)
        .map(|v| v.clamp(0.0, 1.0))
        .unwrap_or(1.0)
}

fn point_in_polys(polys: &[Vec<(f32, f32)>], px: f32, py: f32) -> bool {
    let mut inside = false;
    for p in polys {
        if p.len() < 3 {
            continue;
        }
        let mut j = p.len() - 1;
        for i in 0..p.len() {
            let (xi, yi) = p[i];
            let (xj, yj) = p[j];
            if (yi > py) != (yj > py) && px < (xj - xi) * (py - yi) / (yj - yi) + xi {
                inside = !inside;
            }
            j = i;
        }
    }
    inside
}

fn fill_alpha_unused(el: &El, key: &str) -> f32 {
    el.attr(key)
        .and_then(parse_len)
        .map(|v| v.clamp(0.0, 1.0))
        .unwrap_or(1.0)
}

/// 把 SVG 源码光栅化成位图；`want_w` 为期望宽度（None 用元素自带尺寸）
pub fn rasterize(src: &str, want_w: Option<f32>) -> Result<Bitmap, String> {
    let root = parse_xml(src);
    let svg = root
        .children
        .iter()
        .find(|e| e.name == "svg")
        .ok_or_else(|| "SVG 里没有 <svg> 根元素".to_string())?;

    let vb = svg.attr("viewBox").and_then(|v| {
        let n: Vec<f32> = v
            .split(|c: char| c == ',' || c.is_whitespace())
            .filter(|s| !s.is_empty())
            .filter_map(|s| s.parse::<f32>().ok())
            .collect();
        if n.len() == 4 {
            Some((n[0], n[1], n[2], n[3]))
        } else {
            None
        }
    });
    let iw = svg.num("width").or_else(|| vb.map(|v| v.2)).unwrap_or(300.0);
    let ih = svg.num("height").or_else(|| vb.map(|v| v.3)).unwrap_or(150.0);
    if iw <= 0.0 || ih <= 0.0 {
        return Err("SVG 尺寸非法".into());
    }
    let (ox, oy, vw, vh) = vb.unwrap_or((0.0, 0.0, iw, ih));
    let out_w = want_w.unwrap_or(iw).clamp(1.0, 4096.0);
    let scale = out_w / vw;
    let out_h = (vh * scale).clamp(1.0, 4096.0);

    let w = out_w.round() as usize;
    let h = out_h.round() as usize;
    let mut canvas = Canvas::new(w, h);
    // 用户坐标 → 像素：先减 viewBox 原点再缩放
    let base = Aff([scale, 0.0, 0.0, scale, -ox * scale, -oy * scale]);
    let mut grads = std::collections::HashMap::new();
    let mut clips = std::collections::HashMap::new();
    collect_grads(&root, &mut grads);
    collect_clips(&root, &mut clips);
    let mut ctx = Ctx {
        canvas: &mut canvas,
        base,
        vb: (ox, oy, vw, vh),
        grads,
        clips,
        fonts: None,
        bbox: (0.0, 0.0, w as f32, h as f32),
    };
    // 根元素的 fill 默认黑色；stroke / stroke-width / opacity 同样从 <svg> 继承给子元素
    let root_fill = match svg.attr("fill") {
        Some(v) => Paint::parse(v),
        None => Paint::Solid([0, 0, 0]),
    };
    let root_stroke = match svg.attr("stroke") {
        Some(v) => Paint::parse(v),
        None => Paint::None,
    };
    let root_sw = svg.num("stroke-width").unwrap_or(1.0);
    let root_op = svg.num("opacity").unwrap_or(1.0).clamp(0.0, 1.0);
    for c in &svg.children {
        walk(c, base, root_fill.clone(), root_stroke.clone(), root_sw, root_op, 16.0, &mut ctx);
    }
    Ok(canvas.out)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn rect_fill() {
        let svg = r##"<svg xmlns="http://www.w3.org/2000/svg" width="20" height="10">
            <rect x="2" y="2" width="6" height="4" fill="#ff0000"/></svg>"##;
        let b = rasterize(svg, None).unwrap();
        assert_eq!((b.w, b.h), (20, 10));
        let o = (4 * 20 + 4) * 4;
        assert_eq!(&b.data[o..o + 4], &[255, 0, 0, 255]);
        let o2 = (9 * 20 + 19) * 4;
        assert_eq!(b.data[o2 + 3], 0);
    }

    #[test]
    fn viewbox_scale() {
        let svg = r##"<svg viewBox="0 0 10 10"><rect width="10" height="10" fill="#0000ff"/></svg>"##;
        let b = rasterize(svg, Some(50.0)).unwrap();
        assert_eq!((b.w, b.h), (50, 50));
        assert_eq!(b.data[3], 255);
    }
}
