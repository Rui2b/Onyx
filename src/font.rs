//! 自研字体引擎：TrueType(glyf) 解析 → 二次贝塞尔展平 → 4×4 超采样抗锯齿光栅化。
//!
//! 不依赖 FreeType / HarfBuzz / fontdue 等任何外部库，字库文件直接从系统路径读取。

use std::collections::HashMap;
use std::fs;
use std::rc::Rc;

use crate::style::Family;

fn u8at(d: &[u8], i: usize) -> u8 {
    d.get(i).copied().unwrap_or(0)
}
fn u16at(d: &[u8], i: usize) -> u16 {
    ((u8at(d, i) as u16) << 8) | u8at(d, i + 1) as u16
}
fn i16at(d: &[u8], i: usize) -> i16 {
    u16at(d, i) as i16
}
fn u32at(d: &[u8], i: usize) -> u32 {
    ((u16at(d, i) as u32) << 16) | u16at(d, i + 2) as u32
}

/// 一个 TrueType 字体面。
#[derive(Clone)]
pub struct Face {
    data: std::sync::Arc<Vec<u8>>,
    upem: f32,
    ascender: f32,
    descender: f32,
    num_glyphs: u16,
    loca: Vec<u32>,
    glyf_off: usize,
    hmtx_off: usize,
    num_hmetrics: u16,
    cmap: HashMap<u32, u16>,
    bold_weight: u16,
    italic: bool,
    /// CFF/OpenType 轮廓（.otf 或 CID-keyed 字体），有它就不用 glyf
    cff: Option<crate::cff::CffFont>,
    /// P9：可变字体（CFF2 轮廓 / fvar 轴 / avar 映射 / gvar 轮廓增量 / HVAR 宽度增量）
    cff2: Option<crate::cff::Cff2Font>,
    fvar: Option<crate::varfont::Fvar>,
    avar: Option<crate::varfont::Avar>,
    gvar: Option<crate::varfont::Gvar>,
    hvar: Option<crate::varfont::Hvar>,
}

impl Face {
    pub fn load(path: &str) -> Option<Face> {
        let data = fs::read(path).ok()?;
        Face::from_bytes(data)
    }

    /// 从字体文件里加载指定 face（TTC 里第 index 个），普通字体忽略 index。
    pub fn load_face(path: &str, index: usize) -> Option<Face> {
        let data = fs::read(path).ok()?;
        Face::from_bytes_face(data, index)
    }

    /// face_index：TTC（字体集合）里要取第几个 face；普通 .ttf 忽略。
    pub fn from_bytes(data: Vec<u8>) -> Option<Face> {
        Face::from_bytes_face(data, 0)
    }

    pub fn data_arc(&self) -> std::sync::Arc<Vec<u8>> {
        self.data.clone()
    }

    pub fn from_bytes_face(data: Vec<u8>, face_index: usize) -> Option<Face> {
        if data.len() < 12 {
            return None;
        }
        // TTC：`ttcf` + 版本 + face 数 + face 偏移表
        let data = std::sync::Arc::new(data);
        let dir_off = if &data[0..4] == b"ttcf" {
            let n = u32at(&data, 8) as usize;
            if face_index >= n {
                return None;
            }
            u32at(&data, 12 + face_index * 4) as usize
        } else {
            0
        };
        if dir_off + 12 > data.len() {
            return None;
        }
        let num_tables = u16at(&data, dir_off + 4) as usize;
        let mut tables: Vec<([u8; 4], usize, usize)> = Vec::new();
        for i in 0..num_tables {
            let rec = dir_off + 12 + i * 16;
            if rec + 16 > data.len() {
                break;
            }
            let tag = [data[rec], data[rec + 1], data[rec + 2], data[rec + 3]];
            let off = u32at(&data, rec + 8) as usize;
            let len = u32at(&data, rec + 12) as usize;
            tables.push((tag, off, len));
        }
        let find = |t: &[u8; 4]| {
            tables
                .iter()
                .find(|(tag, _, _)| tag == t)
                .map(|(_, o, l)| (*o, *l))
        };
        let (head_off, _) = find(b"head")?;
        let (hhea_off, _) = find(b"hhea")?;
        let (maxp_off, _) = find(b"maxp")?;
        let (cmap_off, _) = find(b"cmap")?;
        let (hmtx_off, _) = find(b"hmtx")?;
        let loca_off = find(b"loca").map(|(o, _)| o).unwrap_or(0);
        let glyf_off = find(b"glyf").map(|(o, _)| o).unwrap_or(0);
        let cff = find(b"CFF ").and_then(|(o, l)| {
            crate::cff::CffFont::parse(&data[o..(o + l).min(data.len())])
        });
        let cff2 = find(b"CFF2").and_then(|(o, l)| {
            crate::cff::Cff2Font::parse(&data[o..(o + l).min(data.len())])
        });
        if cff.is_none() && cff2.is_none() && find(b"glyf").is_none() {
            return None;
        }
        let fvar = find(b"fvar").and_then(|(o, l)| crate::varfont::Fvar::parse(&data[o..(o + l).min(data.len())]));
        let avar = find(b"avar").and_then(|(o, l)| crate::varfont::Avar::parse(&data[o..(o + l).min(data.len())]));
        let gvar = find(b"gvar").and_then(|(o, l)| {
            crate::varfont::Gvar::parse(&data[o..(o + l).min(data.len())], u16at(&data, maxp_off + 4) as usize)
        });
        let hvar = find(b"HVAR").and_then(|(o, l)| crate::varfont::Hvar::parse(&data[o..(o + l).min(data.len())]));

        let mut upem = u16at(&data, head_off + 18);
        if upem == 0 {
            upem = 1000;
        }
        let long_loca = i16at(&data, head_off + 50) == 1;
        let num_hmetrics = u16at(&data, hhea_off + 34);
        let ascender = i16at(&data, hhea_off + 4) as f32;
        let descender = i16at(&data, hhea_off + 6) as f32;
        let num_glyphs = u16at(&data, maxp_off + 4);

        let mut loca = Vec::with_capacity(num_glyphs as usize + 1);
        for i in 0..=num_glyphs as usize {
            let v = if loca_off == 0 {
                0
            } else if long_loca {
                u32at(&data, loca_off + i * 4)
            } else {
                u16at(&data, loca_off + i * 2) as u32 * 2
            };
            loca.push(v);
        }
        let cmap = parse_cmap(&data, cmap_off)?;

        // OS/2 里能拿到更准确的字重
        let mut bold_weight = 400;
        if let Some((os2, _)) = find(b"OS/2") {
            let w = u16at(&data, os2 + 4);
            if w > 0 {
                bold_weight = w;
            }
        }

        let upem_final = match (&cff, &cff2) {
            (_, Some(_)) => upem as f32,
            (Some(c), None) => c.units_per_em(),
            (None, None) => upem as f32,
        };
        Some(Face {
            data,
            cff,
            cff2,
            fvar,
            avar,
            gvar,
            hvar,
            upem: upem_final,
            ascender,
            descender,
            num_glyphs,
            loca,
            glyf_off,
            hmtx_off,
            num_hmetrics,
            cmap,
            bold_weight,
            italic: false,
        })
    }

    pub fn glyph_id(&self, ch: char) -> Option<u16> {
        let code = ch as u32;
        if let Some(&g) = self.cmap.get(&code) {
            return Some(g);
        }
        // 常见替代：全角空格、连续字符
        if ch == '\u{a0}' || ch == '\u{3000}' {
            return self.cmap.get(&32).copied();
        }
        if ch == '\t' {
            return self.cmap.get(&32).copied();
        }
        None
    }

    pub fn advance_units(&self, gid: u16) -> u16 {
        if self.num_hmetrics == 0 {
            return 0;
        }
        if gid < self.num_hmetrics {
            u16at(&self.data, self.hmtx_off + gid as usize * 4)
        } else {
            u16at(&self.data, self.hmtx_off + (self.num_hmetrics as usize - 1) * 4)
        }
    }

    /// 该字体是否有 `wght` 轴（可变粗细）。
    pub fn varies_weight(&self) -> bool {
        self.fvar.as_ref().and_then(|f| f.axis(b"wght")).is_some()
    }

    /// 给定 CSS 字重 → 归一化轴坐标（未声明 wght 轴则返回空）。
    pub fn weight_coords(&self, weight: u16) -> Vec<f32> {
        let Some(f) = &self.fvar else { return Vec::new() };
        let Some(ai) = f.axis_index(b"wght") else { return Vec::new() };
        let ax = &f.axes[ai];
        let w = (weight as f32).clamp(ax.min.min(ax.max), ax.max.max(ax.min));
        let mut c = f.normalize(&[(ai, w)]);
        if let Some(a) = &self.avar {
            a.apply(&mut c);
        }
        c
    }

    /// 含 HVAR 宽度增量的水平前进宽度（设计单位）。
    pub fn advance_units_at(&self, gid: u16, coords: &[f32]) -> f32 {
        let mut base = if gid < self.num_hmetrics {
            u16at(&self.data, self.hmtx_off + gid as usize * 4) as f32
        } else if self.num_hmetrics > 0 {
            u16at(&self.data, self.hmtx_off + (self.num_hmetrics as usize - 1) * 4) as f32
        } else {
            0.0
        };
        if !coords.is_empty() {
            if let Some(h) = &self.hvar {
                base += h.advance_delta(gid, coords);
            }
        }
        base.max(0.0)
    }

    pub fn has_glyph(&self, ch: char) -> bool {
        self.glyph_id(ch).is_some()
    }

    pub fn num_glyphs(&self) -> u16 {
        self.num_glyphs
    }

    pub fn ascender_px(&self, size: f32) -> f32 {
        self.ascender / self.upem * size
    }

    pub fn descender_px(&self, size: f32) -> f32 {
        -self.descender / self.upem * size
    }

    pub fn weight(&self) -> u16 {
        self.bold_weight
    }

    pub fn clone_face(&self) -> Face {
        self.clone()
    }

    pub fn is_italic(&self) -> bool {
        self.italic
    }

    /// 取字形轮廓（字体单位），复合字形会递归展开。
    fn raw_rings(&self, gid: u16, depth: u32) -> Vec<Vec<(f32, f32)>> {
        self.raw_rings_at(gid, depth, None)
    }

    /// P9：带可变字体轴坐标（归一化）的字形轮廓。coords 为空时同 `raw_rings`。
    pub(crate) fn raw_rings_at(&self, gid: u16, depth: u32, coords: Option<&[f32]>) -> Vec<Vec<(f32, f32)>> {
        if let Some(c2) = &self.cff2 {
            return c2.rings_at(gid, coords.unwrap_or(&[]));
        }
        if let Some(cff) = &self.cff {
            return cff.rings(gid);
        }
        if depth > 6 || gid as usize + 1 >= self.loca.len() {
            return Vec::new();
        }
        let start = self.glyf_off + self.loca[gid as usize] as usize;
        let end = self.glyf_off + self.loca[gid as usize + 1] as usize;
        if end <= start || end > self.data.len() {
            return Vec::new();
        }
        let nc = i16at(&self.data, start);
        if nc >= 0 {
            let deltas = match (coords, &self.gvar) {
                (Some(c), Some(g)) if !c.is_empty() && nc > 0 => {
                    let last = u16at(&self.data, start + 10 + (nc as usize - 1) * 2) as usize;
                    let npoints = last + 1;
                    let d = g.apply(gid as usize, c, npoints);
                    if d.iter().any(|&(x, y)| x != 0.0 || y != 0.0) { Some(d) } else { None }
                }
                _ => None,
            };
            self.simple_rings(start, nc as usize, deltas.as_deref())
        } else {
            self.composite_rings(start, depth, coords)
        }
    }

    fn simple_rings(&self, off: usize, nc: usize, deltas: Option<&[(f32, f32)]>) -> Vec<Vec<(f32, f32)>> {
        let mut p = off + 10;
        let mut end_pts = Vec::with_capacity(nc);
        for _ in 0..nc {
            end_pts.push(u16at(&self.data, p) as usize);
            p += 2;
        }
        let il = u16at(&self.data, p) as usize;
        p += 2 + il;
        let npoints = end_pts.last().map(|v| v + 1).unwrap_or(0);
        if npoints == 0 {
            return Vec::new();
        }
        let mut flags: Vec<u8> = Vec::with_capacity(npoints);
        while flags.len() < npoints {
            let f = u8at(&self.data, p);
            p += 1;
            flags.push(f);
            if f & 8 != 0 {
                let rep = u8at(&self.data, p);
                p += 1;
                for _ in 0..rep {
                    if flags.len() < npoints {
                        flags.push(f);
                    }
                }
            }
        }
        let mut xs = vec![0f32; npoints];
        let mut v: i32 = 0;
        for i in 0..npoints {
            let f = flags[i];
            if f & 2 != 0 {
                let d = u8at(&self.data, p) as i32;
                p += 1;
                v += if f & 16 != 0 { d } else { -d };
            } else if f & 16 == 0 {
                v += i16at(&self.data, p) as i32;
                p += 2;
            }
            xs[i] = v as f32;
        }
        let mut ys = vec![0f32; npoints];
        let mut v: i32 = 0;
        for i in 0..npoints {
            let f = flags[i];
            if f & 4 != 0 {
                let d = u8at(&self.data, p) as i32;
                p += 1;
                v += if f & 32 != 0 { d } else { -d };
            } else if f & 32 == 0 {
                v += i16at(&self.data, p) as i32;
                p += 2;
            }
            ys[i] = v as f32;
        }
        if let Some(ds) = deltas {
            for i in 0..npoints {
                if let Some(&(dx, dy)) = ds.get(i) {
                    xs[i] += dx;
                    ys[i] += dy;
                }
            }
        }
        // 组装轮廓并展平二次曲线
        let mut rings = Vec::new();
        let mut start_i = 0usize;
        for &e in &end_pts {
            if e < start_i || e >= npoints {
                continue;
            }
            let pts: Vec<(f32, f32, bool)> = (start_i..=e)
                .map(|i| (xs[i], ys[i], flags[i] & 1 != 0))
                .collect();
            start_i = e + 1;
            if pts.len() < 2 {
                continue;
            }
            rings.push(flatten_contour(&pts));
        }
        rings
    }

    fn composite_rings(&self, off: usize, depth: u32, coords: Option<&[f32]>) -> Vec<Vec<(f32, f32)>> {
        let mut p = off + 10;
        let mut out = Vec::new();
        loop {
            if p + 4 > self.data.len() {
                break;
            }
            let flags = u16at(&self.data, p);
            let gid = u16at(&self.data, p + 2);
            p += 4;
            let dx: f32;
            let dy: f32;
            if flags & 0x0001 != 0 {
                // ARG_1_AND_2_ARE_WORDS
                if flags & 0x0002 != 0 {
                    dx = i16at(&self.data, p) as f32;
                    dy = i16at(&self.data, p + 2) as f32;
                } else {
                    dx = u16at(&self.data, p) as f32;
                    dy = u16at(&self.data, p + 2) as f32;
                }
                p += 4;
            } else {
                if flags & 0x0002 != 0 {
                    dx = u8at(&self.data, p) as i8 as f32;
                    dy = u8at(&self.data, p + 1) as i8 as f32;
                } else {
                    dx = u8at(&self.data, p) as f32;
                    dy = u8at(&self.data, p + 1) as f32;
                }
                p += 2;
            }
            // 变换矩阵：a b c d（2.14 定点）
            let mut a = 1.0f32;
            let mut b = 0.0f32;
            let mut c = 0.0f32;
            let mut d = 1.0f32;
            let f2 = |raw: i16| raw as f32 / 16384.0;
            if flags & 0x0008 != 0 {
                a = f2(i16at(&self.data, p));
                d = a;
                p += 2;
            } else if flags & 0x0040 != 0 {
                a = f2(i16at(&self.data, p));
                d = f2(i16at(&self.data, p + 2));
                p += 4;
            } else if flags & 0x0080 != 0 {
                a = f2(i16at(&self.data, p));
                b = f2(i16at(&self.data, p + 2));
                c = f2(i16at(&self.data, p + 4));
                d = f2(i16at(&self.data, p + 6));
                p += 8;
            }
            for ring in self.raw_rings_at(gid, depth + 1, coords) {
                let mapped = ring
                    .iter()
                    .map(|&(x, y)| (a * x + c * y + dx, b * x + d * y + dy))
                    .collect();
                out.push(mapped);
            }
            if flags & 0x0020 == 0 {
                break; // MORE_COMPONENTS
            }
        }
        out
    }
}

/// 把「在线/离线点」序列转换成展平后的折线（每段是直线，首尾不重复）。
fn flatten_contour(pts: &[(f32, f32, bool)]) -> Vec<(f32, f32)> {
    let n = pts.len();
    let mid = |a: (f32, f32), b: (f32, f32)| ((a.0 + b.0) * 0.5, (a.1 + b.1) * 0.5);
    let first_on = pts[0].2;
    let last_on = pts[n - 1].2;
    let start = if first_on {
        (pts[0].0, pts[0].1)
    } else if last_on {
        (pts[n - 1].0, pts[n - 1].1)
    } else {
        mid((pts[0].0, pts[0].1), (pts[n - 1].0, pts[n - 1].1))
    };
    let mut ring = vec![start];
    let mut cur = start;
    let start_idx = if first_on { 1 } else { 0 };
    let mut ctrl: Option<(f32, f32)> = None;
    for k in 0..n {
        let p = pts[(start_idx + k) % n];
        let pt = (p.0, p.1);
        if p.2 {
            if let Some(c) = ctrl.take() {
                flatten_quad(cur, c, pt, &mut ring);
            } else if (pt.0 - cur.0).abs() > 1e-4 || (pt.1 - cur.1).abs() > 1e-4 {
                ring.push(pt);
            }
            cur = pt;
        } else {
            if let Some(c) = ctrl.take() {
                let m = mid(c, pt);
                flatten_quad(cur, c, m, &mut ring);
                cur = m;
            }
            ctrl = Some(pt);
        }
    }
    if let Some(c) = ctrl {
        flatten_quad(cur, c, ring[0], &mut ring);
    }
    ring
}

fn flatten_quad(p0: (f32, f32), c: (f32, f32), p1: (f32, f32), out: &mut Vec<(f32, f32)>) {
    let d = ((c.0 - p0.0).abs() + (c.1 - p0.1).abs()) + ((p1.0 - c.0).abs() + (p1.1 - c.1).abs());
    let steps = ((d as f64 / 40.0).ceil() as usize).clamp(3, 24);
    for i in 1..=steps {
        let t = i as f32 / steps as f32;
        let mt = 1.0 - t;
        out.push((
            mt * mt * p0.0 + 2.0 * mt * t * c.0 + t * t * p1.0,
            mt * mt * p0.1 + 2.0 * mt * t * c.1 + t * t * p1.1,
        ));
    }
}

fn parse_cmap(data: &[u8], off: usize) -> Option<HashMap<u32, u16>> {
    let n = u16at(data, off + 2) as usize;
    let mut best: Option<(u8, usize)> = None;
    for i in 0..n {
        let rec = off + 4 + i * 8;
        if rec + 8 > data.len() {
            break;
        }
        let pid = u16at(data, rec);
        let eid = u16at(data, rec + 2);
        let sub = off + u32at(data, rec + 4) as usize;
        if sub + 2 > data.len() {
            continue;
        }
        let format = u16at(data, sub);
        let prio = match (pid, eid, format) {
            (3, 10, 12) => 0,
            (0, 4 | 5 | 6, 12) => 1,
            (3, 1, 4) => 2,
            (0, 1..=3, 4) => 3,
            (_, _, 12) => 4,
            (_, _, 4) => 5,
            _ => continue,
        };
        if best.map(|(p, _)| prio < p).unwrap_or(true) {
            best = Some((prio, sub));
        }
    }
    let sub = best?.1;
    let format = u16at(data, sub);
    let mut map: HashMap<u32, u16> = HashMap::new();
    if format == 4 {
        let seg_x2 = u16at(data, sub + 6) as usize;
        let end_off = sub + 14;
        let start_off = end_off + seg_x2 + 2;
        let delta_off = start_off + seg_x2;
        let range_off = delta_off + seg_x2;
        for i in 0..seg_x2 / 2 {
            let end = u16at(data, end_off + i * 2) as u32;
            let start = u16at(data, start_off + i * 2) as u32;
            if start > end || start == 0xFFFF {
                continue;
            }
            let delta = i16at(data, delta_off + i * 2);
            let ro = u16at(data, range_off + i * 2) as usize;
            for code in start..=end {
                let gid = if ro == 0 {
                    (code as i32 + delta as i32) as u16
                } else {
                    let addr = range_off + i * 2 + ro + (code - start) as usize * 2;
                    if addr + 2 > data.len() {
                        continue;
                    }
                    let g = u16at(data, addr);
                    if g == 0 {
                        continue;
                    }
                    (g as i32 + delta as i32) as u16
                };
                if gid != 0 {
                    map.insert(code, gid);
                }
            }
        }
    } else if format == 12 {
        let ngroups = u32at(data, sub + 12) as usize;
        for i in 0..ngroups {
            let g = sub + 16 + i * 12;
            if g + 12 > data.len() {
                break;
            }
            let start = u32at(data, g);
            let end = u32at(data, g + 4);
            let sg = u32at(data, g + 8);
            let lim = end.min(start + 0xFFFF);
            for code in start..=lim {
                let gid = sg + (code - start);
                if gid < 65536 {
                    map.insert(code, gid as u16);
                }
            }
        }
    }
    Some(map)
}

// ---------------------------------------------------------------- 光栅化

#[derive(Clone, Debug)]
pub struct Glyph {
    pub w: usize,
    pub h: usize,
    /// 位图左边相对笔位（像素）
    pub left: f32,
    /// 位图顶部相对基线（正数在基线之上）
    pub top: f32,
    pub advance: f32,
    /// 需要合成加粗（字体本身没有粗体字面时）
    pub synth_bold: bool,
    /// 覆盖率 0..255
    pub cov: Vec<u8>,
}

impl Glyph {
    pub fn empty(advance: f32) -> Glyph {
        Glyph { w: 0, h: 0, left: 0.0, top: 0.0, advance, synth_bold: false, cov: Vec::new() }
    }
}

const SS: usize = 4; // 超采样倍数

/// 非零环绕规则的扫描线填充 + 超采样抗锯齿。
fn rasterize(rings: &[Vec<(f32, f32)>], w: usize, h: usize) -> Vec<u8> {
    if w == 0 || h == 0 {
        return Vec::new();
    }
    let mw = w * SS;
    let mh = h * SS;
    let mut mask = vec![0u8; mw * mh];
    let mut rows: Vec<Vec<(f32, i32)>> = vec![Vec::new(); mh];
    for ring in rings {
        if ring.len() < 2 {
            continue;
        }
        for i in 0..ring.len() {
            let (x0, y0) = ring[i];
            let (x1, y1) = ring[(i + 1) % ring.len()];
            let (x0, y0, x1, y1) = (x0 * SS as f32, y0 * SS as f32, x1 * SS as f32, y1 * SS as f32);
            let (xa, ya, xb, yb, dir) = if y0 < y1 {
                (x0, y0, x1, y1, 1i32)
            } else if y0 > y1 {
                (x1, y1, x0, y0, -1i32)
            } else {
                continue;
            };
            let y_start = ya.max(0.0).floor() as usize;
            let y_end = yb.min(mh as f32).ceil() as usize;
            if ya >= mh as f32 || yb <= 0.0 {
                continue;
            }
            let dxdy = (xb - xa) / (yb - ya);
            for row in y_start..y_end.min(mh) {
                let sy = row as f32 + 0.5;
                if sy < ya || sy >= yb {
                    continue;
                }
                let x = xa + (sy - ya) * dxdy;
                rows[row].push((x, dir));
            }
        }
    }
    for row in 0..mh {
        let xs = &mut rows[row];
        if xs.is_empty() {
            continue;
        }
        xs.sort_by(|a, b| a.0.partial_cmp(&b.0).unwrap_or(std::cmp::Ordering::Equal));
        let mut wind = 0i32;
        let mut start = 0f32;
        for &(x, dir) in xs.iter() {
            if wind == 0 {
                start = x;
            }
            wind += dir;
            if wind == 0 {
                let a = start.max(0.0);
                let b = x.min(mw as f32);
                if b > a {
                    let ia = a.floor() as usize;
                    let ib = (b.ceil() as usize).min(mw);
                    for px in &mut mask[row * mw + ia..row * mw + ib] {
                        if *px < 255 {
                            *px += 1;
                        }
                    }
                }
            }
        }
    }
    // 4×4 平均降采样
    let area = (SS * SS) as u32;
    let mut cov = vec![0u8; w * h];
    for y in 0..h {
        for x in 0..w {
            let mut sum = 0u32;
            for sy in 0..SS {
                let base = (y * SS + sy) * mw + x * SS;
                for sx in 0..SS {
                    if mask[base + sx] > 0 {
                        sum += 1;
                    }
                }
            }
            cov[y * w + x] = ((sum * 255) / area) as u8;
        }
    }
    cov
}

// ---------------------------------------------------------------- 字体栈

const FACE_SLOTS: usize = 13;

/// 13 个槽位：0..4 无衬线、4..8 衬线、8..12 等宽、12 CJK。
fn slot(family: Family, bold: bool, italic: bool) -> usize {
    let base = match family {
        Family::Sans => 0,
        Family::Serif => 4,
        Family::Mono => 8,
        // 自定义（@font-face）字体追加在固定槽位之后，粗细/斜体由同一份面近似
        Family::Custom(i) => return FACE_SLOTS + i as usize,
    };
    base + (italic as usize) * 2 + bold as usize
}

pub struct Fonts {
    faces: std::sync::Arc<Vec<Option<Face>>>,
    glyphs: HashMap<(usize, i32, u16, char), Rc<Glyph>>,
    advances: HashMap<(usize, i32, u16, char), f32>,
    pub loaded: Vec<String>,
}

/// 各平台的默认字体候选表：每个槽位一组路径，按顺序试，第一个能解析的胜出
#[cfg(target_os = "linux")]
fn default_font_candidates() -> (Vec<Vec<String>>, Vec<Vec<String>>, Vec<Vec<String>>) {
    let dejavu = "/usr/share/fonts/truetype/dejavu";
    let lib = "/usr/share/fonts/truetype/liberation";
    let p = |dir: &str, name: &str| format!("{dir}/{name}");
    let sans = vec![
        vec![p(dejavu, "DejaVuSans.ttf"), p(lib, "LiberationSans-Regular.ttf")],
        vec![p(dejavu, "DejaVuSans-Bold.ttf"), p(lib, "LiberationSans-Bold.ttf")],
        vec![p(dejavu, "DejaVuSans-Oblique.ttf"), p(lib, "LiberationSans-Italic.ttf")],
        vec![p(dejavu, "DejaVuSans-BoldOblique.ttf"), p(lib, "LiberationSans-BoldItalic.ttf")],
    ];
    let serif = vec![
        vec![p(dejavu, "DejaVuSerif.ttf"), p(lib, "LiberationSerif-Regular.ttf")],
        vec![p(dejavu, "DejaVuSerif-Bold.ttf"), p(lib, "LiberationSerif-Bold.ttf")],
        vec![p(dejavu, "DejaVuSerif-Italic.ttf"), p(lib, "LiberationSerif-Italic.ttf")],
        vec![p(dejavu, "DejaVuSerif-BoldItalic.ttf"), p(lib, "LiberationSerif-BoldItalic.ttf")],
    ];
    let mono = vec![
        vec![p(dejavu, "DejaVuSansMono.ttf"), p(lib, "LiberationMono-Regular.ttf")],
        vec![p(dejavu, "DejaVuSansMono-Bold.ttf"), p(lib, "LiberationMono-Bold.ttf")],
        vec![p(dejavu, "DejaVuSansMono-Oblique.ttf"), p(lib, "LiberationMono-Italic.ttf")],
        vec![p(dejavu, "DejaVuSansMono-BoldOblique.ttf"), p(lib, "LiberationMono-BoldItalic.ttf")],
    ];
    (sans, serif, mono)
}

/// macOS：Supplemental 目录里有 Arial / Times New Roman / Courier New 的完整四口之家，
/// 都是纯 TrueType（自研光栅器能直接吃），比 SF 那套可变字体稳。
#[cfg(target_os = "macos")]
fn default_font_candidates() -> (Vec<Vec<String>>, Vec<Vec<String>>, Vec<Vec<String>>) {
    let sup = "/System/Library/Fonts/Supplemental";
    let sys = "/System/Library/Fonts";
    let p = |dir: &str, name: &str| format!("{dir}/{name}");
    let sans = vec![
        vec![p(sup, "Arial.ttf"), p(sys, "Geneva.ttf"), p(sys, "Helvetica.ttc")],
        vec![p(sup, "Arial Bold.ttf"), p(sys, "Helvetica.ttc")],
        vec![p(sup, "Arial Italic.ttf"), p(sys, "Helvetica.ttc")],
        vec![p(sup, "Arial Bold Italic.ttf"), p(sys, "Helvetica.ttc")],
    ];
    let serif = vec![
        vec![p(sup, "Times New Roman.ttf"), p(sys, "Times.ttc")],
        vec![p(sup, "Times New Roman Bold.ttf"), p(sys, "Times.ttc")],
        vec![p(sup, "Times New Roman Italic.ttf"), p(sys, "Times.ttc")],
        vec![p(sup, "Times New Roman Bold Italic.ttf"), p(sys, "Times.ttc")],
    ];
    let mono = vec![
        vec![p(sup, "Courier New.ttf"), p(sys, "Menlo.ttc")],
        vec![p(sup, "Courier New Bold.ttf"), p(sys, "Menlo.ttc")],
        vec![p(sup, "Courier New Italic.ttf"), p(sys, "Menlo.ttc")],
        vec![p(sup, "Courier New Bold Italic.ttf"), p(sys, "Menlo.ttc")],
    ];
    (sans, serif, mono)
}


/// Windows：系统自带 Arial / Times New Roman / Consolas 的完整四口之家，
/// 都是自研光栅器能直接解析的 TrueType 轮廓。
#[cfg(target_os = "windows")]
fn default_font_candidates() -> (Vec<Vec<String>>, Vec<Vec<String>>, Vec<Vec<String>>) {
    let windir = std::env::var("WINDIR").unwrap_or_else(|_| "C:\\Windows".into());
    let fonts = format!("{windir}\\Fonts");
    let p = |name: &str| format!("{fonts}\\{name}");
    let sans = vec![
        vec![p("arial.ttf"), p("segoeui.ttf")],
        vec![p("arialbd.ttf"), p("segoeuib.ttf")],
        vec![p("ariali.ttf"), p("segoeuii.ttf")],
        vec![p("arialbi.ttf"), p("segoeuiz.ttf")],
    ];
    let serif = vec![
        vec![p("times.ttf"), p("georgia.ttf")],
        vec![p("timesbd.ttf"), p("georgiab.ttf")],
        vec![p("timesi.ttf"), p("georgiai.ttf")],
        vec![p("timesbi.ttf"), p("georgiaz.ttf")],
    ];
    let mono = vec![
        vec![p("consola.ttf"), p("cour.ttf")],
        vec![p("consolab.ttf"), p("courbd.ttf")],
        vec![p("consolai.ttf"), p("couri.ttf")],
        vec![p("consolaz.ttf"), p("courbi.ttf")],
    ];
    (sans, serif, mono)
}

/// 其它平台：给个空表，靠 PRISM_FONT_* 环境变量兜底
#[cfg(not(any(target_os = "linux", target_os = "macos", target_os = "windows")))]
fn default_font_candidates() -> (Vec<Vec<String>>, Vec<Vec<String>>, Vec<Vec<String>>) {
    (vec![vec![], vec![], vec![], vec![]], vec![vec![], vec![], vec![], vec![]], vec![vec![], vec![], vec![], vec![]])
}

/// CJK 候选：(路径, ttc 内的 face 序号)
#[cfg(target_os = "linux")]
fn default_cjk_candidates() -> Vec<(String, usize)> {
    vec![
        ("/usr/share/fonts/opentype/noto/NotoSansCJK-Regular.ttc".into(), 2usize),
        ("/usr/share/fonts/truetype/wqy/wqy-zenhei.ttc".into(), 0),
        ("/usr/share/fonts/truetype/arphic-gbsn00lp/gbsn00lp.ttf".into(), 0),
        ("/usr/share/fonts/truetype/arphic/uming.ttc".into(), 0),
    ]
}

/// macOS：冬青黑体简体（Hiragino Sans GB）→ 苹方 → 华文黑体 → 宋体
#[cfg(target_os = "macos")]
fn default_cjk_candidates() -> Vec<(String, usize)> {
    vec![
        ("/System/Library/Fonts/Hiragino Sans GB.ttc".into(), 0usize),
        ("/System/Library/Fonts/STHeiti Light.ttc".into(), 0),
        ("/System/Library/Fonts/Supplemental/Songti.ttc".into(), 0),
        ("/Library/Fonts/Arial Unicode.ttf".into(), 0),
    ]
}


/// Windows：微软雅黑 → 宋体/黑体 → 等线，覆盖简体中文
#[cfg(target_os = "windows")]
fn default_cjk_candidates() -> Vec<(String, usize)> {
    let windir = std::env::var("WINDIR").unwrap_or_else(|_| "C:\\Windows".into());
    let fonts = format!("{windir}\\Fonts");
    vec![
        (format!("{fonts}\\msyh.ttc"), 0usize),
        (format!("{fonts}\\msyhbd.ttc"), 0),
        (format!("{fonts}\\simsun.ttc"), 0),
        (format!("{fonts}\\simhei.ttf"), 0),
        (format!("{fonts}\\msjh.ttc"), 0),
    ]
}

#[cfg(not(any(target_os = "linux", target_os = "macos", target_os = "windows")))]
fn default_cjk_candidates() -> Vec<(String, usize)> {
    Vec::new()
}

impl Fonts {
    pub fn load_default() -> Fonts {
        let mut faces: Vec<Option<Face>> = (0..FACE_SLOTS).map(|_| None).collect();
        let mut loaded = Vec::new();
        let mut try_set = |i: usize, paths: &[String], loaded: &mut Vec<String>| {
            for p in paths {
                if let Some(f) = Face::load(p) {
                    loaded.push(format!("slot{}={}", i, p));
                    faces[i] = Some(f);
                    return;
                }
            }
        };
        let (sans, serif, mono) = default_font_candidates();
        // 无衬线 / 衬线 / 等宽：每族四个槽（常规、粗、斜、粗斜）
        for (i, cands) in sans.iter().enumerate() {
            try_set(i, cands, &mut loaded);
        }
        for (i, cands) in serif.iter().enumerate() {
            try_set(4 + i, cands, &mut loaded);
        }
        for (i, cands) in mono.iter().enumerate() {
            try_set(8 + i, cands, &mut loaded);
        }
        // CJK：优先 CFF/CID 轮廓的 Noto / 冬青黑体，再退其它
        for (path, idx) in default_cjk_candidates() {
            if let Some(f) = Face::load_face(&path, idx) {
                loaded.push(format!("slot12={}", path));
                faces[12] = Some(f);
                break;
            }
        }
        if let Some(face) = faces[2].as_mut() {
            face.italic = true;
        }
        if let Some(face) = faces[3].as_mut() {
            face.italic = true;
        }
        // 允许用环境变量覆盖字体文件，便于换字体测试
        for (var, slots) in [
            ("PRISM_FONT_SANS", [0usize, 1, 2, 3]),
            ("PRISM_FONT_SERIF", [4, 5, 6, 7]),
            ("PRISM_FONT_MONO", [8, 9, 10, 11]),
            ("PRISM_FONT_CJK", [12, 12, 12, 12]),
        ] {
            // 旧名字 RUMA_* 仍然认，方便老脚本继续用
            let legacy = var.replace("PRISM_", "RUMA_");
            let val = std::env::var(var).or_else(|_| std::env::var(&legacy));
            if let Ok(path) = val {
                match Face::load(&path) {
                    Some(face) => {
                        for slot in slots {
                            faces[slot] = Some(face.clone_face());
                        }
                        loaded.push(path);
                    }
                    None => eprintln!("[font] {var}={path} 加载失败"),
                }
            }
        }
        let mut f = Fonts {
            faces: std::sync::Arc::new(faces),
            glyphs: HashMap::new(),
            advances: HashMap::new(),
            loaded,
        };
        f
    }

    /// 空字体表（切分借用时做占位，不读磁盘、不解析任何字库）
    pub fn empty() -> Fonts {
        Fonts {
            faces: std::sync::Arc::new((0..FACE_SLOTS).map(|_| None).collect()),
            glyphs: HashMap::new(),
            advances: HashMap::new(),
            loaded: Vec::new(),
        }
    }

    /// 注册一份 `@font-face` 字体，返回它的自定义槽位序号。
    pub fn add_custom_face(&mut self, face: Face, label: String) -> usize {
        let idx = self.faces.len() - FACE_SLOTS;
        let mut v = (*self.faces).clone();
        v.push(Some(face));
        self.faces = std::sync::Arc::new(v);
        self.loaded.push(label);
        idx
    }

    /// 供多线程绘制使用：拿到可跨线程共享的字体栈数据。
    pub fn share(&self) -> std::sync::Arc<Vec<Option<Face>>> {
        self.faces.clone()
    }

    /// 用共享数据建一份独立的字体栈（字形缓存各自维护）。
    pub fn from_faces(faces: std::sync::Arc<Vec<Option<Face>>>) -> Fonts {
        Fonts { faces, glyphs: HashMap::new(), advances: HashMap::new(), loaded: Vec::new() }
    }

    pub fn is_empty(&self) -> bool {
        self.faces.iter().all(|f| f.is_none())
    }

    fn face_for(&self, family: Family, bold: bool) -> Option<usize> {
        let s = slot(family, bold, false);
        if self.faces[s].is_some() {
            return Some(s);
        }
        if self.faces[s - 1].is_some() && bold {
            return Some(s - 1);
        }
        let base = slot(family, false, false);
        if self.faces[base].is_some() {
            return Some(base);
        }
        self.faces.iter().position(|f| f.is_some())
    }

    fn pick(&self, family: Family, bold: bool, italic: bool) -> Option<usize> {
        let it = italic as usize;
        let mut cands = vec![];
        cands.push(slot(family, bold, italic));
        cands.push(slot(family, bold, false));
        cands.push(slot(family, false, italic));
        cands.push(slot(family, false, false));
        if family != Family::Sans {
            cands.push(slot(Family::Sans, bold, italic));
            cands.push(slot(Family::Sans, bold, false));
            cands.push(slot(Family::Sans, false, false));
        }
        let _ = it;
        for c in cands {
            if c < self.faces.len() && c != 12 && self.faces[c].is_some() {
                return Some(c);
            }
        }
        self.faces.iter().enumerate().find(|(i, _)| *i != 12 && f_is_some(self, *i)).map(|(i, _)| i)
    }

    /// 找到能显示该字符的 (槽位, 字形 ID)。
    fn resolve(&self, family: Family, bold: bool, italic: bool, ch: char) -> Option<(usize, u16)> {
        if let Some(fi) = self.pick(family, bold, italic) {
            if let Some(gid) = self.faces[fi].as_ref().and_then(|f| f.glyph_id(ch)) {
                return Some((fi, gid));
            }
        }
        // CJK 回退
        if let Some(face) = &self.faces[12] {
            if let Some(gid) = face.glyph_id(ch) {
                return Some((12, gid));
            }
        }
        // 任意字体回退
        for (i, f) in self.faces.iter().enumerate() {
            if let Some(face) = f {
                if let Some(gid) = face.glyph_id(ch) {
                    return Some((i, gid));
                }
            }
        }
        None
    }

    pub fn advance(&mut self, family: Family, size: f32, ch: char, bold: bool, italic: bool) -> f32 {
        let weight: u16 = if bold { 700 } else { 400 };
        self.advance_w(family, size, ch, weight, italic)
    }

    /// P9：按数值字重取前进宽度（可变字体按 wght 轴取值）。
    pub fn advance_w(&mut self, family: Family, size: f32, ch: char, weight: u16, italic: bool) -> f32 {
        let bold = weight >= 600;
        let q = quantize(size);
        let wkey = weight.clamp(100, 1000);
        let key = (slot(family, bold, italic), q, wkey, ch);
        if let Some(v) = self.advances.get(&key) {
            return *v;
        }
        let px = q as f32 / 4.0;
        let v = match self.resolve(family, bold, italic, ch) {
            Some((fi, gid)) => {
                let face = self.faces[fi].as_ref().unwrap();
                let coords = face.weight_coords(weight);
                let w = face.advance_units_at(gid, &coords) / face.upem * px;
                // 空白字符给一个可用的固定宽度
                if w <= 0.0 {
                    px * 0.35
                } else {
                    w
                }
            }
            None => px * 0.5, // 缺字：给个占位宽度
        };
        self.advances.insert(key, v);
        v
    }

    pub fn text_width(&mut self, family: Family, size: f32, s: &str, bold: bool, italic: bool) -> f32 {
        let weight: u16 = if bold { 700 } else { 400 };
        self.text_width_w(family, size, s, weight, italic)
    }

    /// P9：按数值字重测量文本宽度。
    pub fn text_width_w(&mut self, family: Family, size: f32, s: &str, weight: u16, italic: bool) -> f32 {
        let mut w = 0.0;
        for ch in s.chars() {
            w += self.advance_w(family, size, ch, weight, italic);
        }
        w
    }

    pub fn ascent(&self, family: Family, size: f32, bold: bool) -> f32 {
        match self.face_for(family, bold) {
            Some(i) => self.faces[i].as_ref().map(|f| f.ascender_px(size)).unwrap_or(size * 0.8),
            None => size * 0.8,
        }
    }

    pub fn descent(&self, family: Family, size: f32, bold: bool) -> f32 {
        match self.face_for(family, bold) {
            Some(i) => self.faces[i].as_ref().map(|f| f.descender_px(size)).unwrap_or(size * 0.2),
            None => size * 0.2,
        }
    }

    /// 取字形位图（带缓存）。
    pub fn glyph(
        &mut self,
        family: Family,
        size: f32,
        ch: char,
        bold: bool,
        italic: bool,
    ) -> Option<Rc<Glyph>> {
        let weight: u16 = if bold { 700 } else { 400 };
        self.glyph_w(family, size, ch, weight, italic)
    }

    /// P9：按数值字重取字形（可变字体按 wght 轴实例化轮廓）。
    pub fn glyph_w(
        &mut self,
        family: Family,
        size: f32,
        ch: char,
        weight: u16,
        italic: bool,
    ) -> Option<Rc<Glyph>> {
        let bold = weight >= 600;
        let q = quantize(size);
        let adv_slot = slot(family, bold, italic);
        let wkey = weight.clamp(100, 1000);
        let key = (adv_slot, q, wkey, ch);
        if let Some(g) = self.glyphs.get(&key) {
            return Some(g.clone());
        }
        let px = q as f32 / 4.0;
        let advance = self.advance_w(family, size, ch, weight, italic);
        let (fi, gid) = match self.resolve(family, bold, italic, ch) {
            Some(v) => v,
            None => {
                let g = Rc::new(Glyph::empty(advance));
                self.glyphs.insert(key, g.clone());
                return Some(g);
            }
        };
        let face = self.faces[fi].as_ref()?;
        let scale = px / face.upem;
        let coords = face.weight_coords(weight);
        let rings_units = face.raw_rings_at(gid, 0, if coords.is_empty() { None } else { Some(&coords) });
        if rings_units.is_empty() {
            let g = Rc::new(Glyph::empty(advance));
            self.glyphs.insert(key, g.clone());
            return Some(g);
        }
        // 缩放 + 计算包围盒
        let mut minx = f32::MAX;
        let mut miny = f32::MAX;
        let mut maxx = f32::MIN;
        let mut maxy = f32::MIN;
        let rings: Vec<Vec<(f32, f32)>> = rings_units
            .iter()
            .map(|r| {
                r.iter()
                    .map(|&(x, y)| {
                        let px_ = x * scale;
                        let py_ = -y * scale;
                        minx = minx.min(px_);
                        miny = miny.min(py_);
                        maxx = maxx.max(px_);
                        maxy = maxy.max(py_);
                        (px_, py_)
                    })
                    .collect()
            })
            .collect();
        if !minx.is_finite() {
            let g = Rc::new(Glyph::empty(advance));
            self.glyphs.insert(key, g.clone());
            return Some(g);
        }
        let pad = 1.0f32;
        let x0 = (minx - pad).floor();
        let y0 = (miny - pad).floor();
        let w = ((maxx + pad).ceil() - x0).max(0.0) as usize;
        let h = ((maxy + pad).ceil() - y0).max(0.0) as usize;
        if w == 0 || h == 0 || w > 2048 || h > 2048 {
            let g = Rc::new(Glyph::empty(advance));
            self.glyphs.insert(key, g.clone());
            return Some(g);
        }
        let shifted: Vec<Vec<(f32, f32)>> = rings
            .iter()
            .map(|r| r.iter().map(|&(x, y)| (x - x0, y - y0)).collect())
            .collect();
        let cov = rasterize(&shifted, w, h);
        let synth_bold = bold && face.weight() < 600 && !face.varies_weight();
        let g = Rc::new(Glyph { w, h, left: x0, top: -y0, advance, synth_bold, cov });
        self.glyphs.insert(key, g.clone());
        Some(g)
    }

    pub fn cache_len(&self) -> usize {
        self.glyphs.len()
    }
}

fn f_is_some(f: &Fonts, i: usize) -> bool {
    f.faces[i].is_some()
}

fn quantize(size: f32) -> i32 {
    ((size.max(1.0) * 4.0).round() as i32).clamp(4, 4000)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn loads_fonts_and_measures() {
        let mut fonts = Fonts::load_default();
        if fonts.is_empty() {
            return; // 没有系统字体时跳过
        }
        let w = fonts.advance(Family::Sans, 16.0, 'A', false, false);
        assert!(w > 4.0 && w < 20.0, "advance A = {w}");
        let g = fonts.glyph(Family::Sans, 16.0, 'A', false, false).unwrap();
        assert!(g.w > 3 && g.h > 5, "A 位图尺寸 {}x{}", g.w, g.h);
        assert!(g.cov.iter().any(|&c| c > 200), "A 应该有实心像素");
        let m = fonts.glyph(Family::Sans, 16.0, '中', false, false).unwrap();
        assert!(m.w > 3 && m.h > 3, "中 应该有字形（CJK 回退）");
    }

    #[test]
    fn bold_is_wider_or_equal() {
        let mut fonts = Fonts::load_default();
        if fonts.is_empty() {
            return;
        }
        let a = fonts.advance(Family::Sans, 16.0, 'm', false, false);
        let b = fonts.advance(Family::Sans, 16.0, 'm', true, false);
        assert!(b >= a);
    }

    /// 人工目检用：把一段文字排成 PNG 写到 /tmp。
    #[test]
    fn render_sample_png() {
        let mut fonts = Fonts::load_default();
        if fonts.is_empty() {
            return;
        }
        let (w, h) = (720usize, 240usize);
        let mut img = crate::png::Bitmap::new(w, h, [255, 255, 255, 255]);
        let lines: &[(f32, &str, bool, bool)] = &[
            (20.0, "Prism / Onyx 0.1 — pure Rust web engine", false, false),
            (14.0, "The quick brown fox jumps over the lazy dog. 0123456789", false, false),
            (14.0, "Bold 粗体 中文渲染测试：浏览器自研内核 Onyx", true, false),
            (14.0, "Italic 斜体 serif: The quick brown fox", false, true),
        ];
        let mut y = 40.0f32;
        for (size, text, bold, italic) in lines {
            let mut pen = 20.0f32;
            for ch in text.chars() {
                if let Some(g) = fonts.glyph(Family::Sans, *size, ch, *bold, *italic) {
                    let gx = (pen + g.left).round() as i32;
                    let gy = (y - g.top).round() as i32;
                    for row in 0..g.h {
                        for col in 0..g.w {
                            let a = g.cov[row * g.w + col] as u32;
                            if a == 0 {
                                continue;
                            }
                            let (px, py) = (gx + col as i32, gy + row as i32);
                            if px < 0 || py < 0 || px >= w as i32 || py >= h as i32 {
                                continue;
                            }
                            let i = (py as usize * w + px as usize) * 4;
                            for c in 0..3 {
                                let bg = img.data[i + c] as u32;
                                img.data[i + c] = ((bg * (255 - a) + 20 * a) / 255) as u8;
                            }
                        }
                    }
                    pen += g.advance;
                }
            }
            y += size * 2.0;
        }
        let bytes = crate::png::encode(&img);
        std::fs::write("/tmp/onyx_font.png", bytes).unwrap();
    }
}
