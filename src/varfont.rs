//! 可变字体支持（P9）：`fvar` 轴、`avar` 映射、`gvar` TrueType 轮廓增量、
//! `HVAR` 水平宽度增量、`CFF2` 变体轮廓（与 `cff.rs` 配合）以及 OpenType
//! ItemVariationStore / DeltaSetIndexMap 公共解析。
//! 全部自己按 OpenType 规范实现，不依赖 FreeType / HarfBuzz / fonttools。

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
fn f2dot14(raw: u16) -> f32 {
    (raw as i16) as f32 / 16384.0
}

// ---------------------------------------------------------------- fvar

#[derive(Clone, Debug)]
pub struct Axis {
    pub tag: [u8; 4],
    pub min: f32,
    pub default: f32,
    pub max: f32,
}

#[derive(Clone, Debug)]
pub struct Fvar {
    pub axes: Vec<Axis>,
    /// 命名实例：坐标（按轴顺序）与名称 ID
    pub instances: Vec<(Vec<f32>, u16)>,
}

impl Fvar {
    pub fn parse(data: &[u8]) -> Option<Fvar> {
        if data.len() < 16 {
            return None;
        }
        let axes_off = u16at(data, 4) as usize;
        let axis_count = u16at(data, 8) as usize;
        let axis_size = u16at(data, 10) as usize;
        let instance_count = u16at(data, 12) as usize;
        let instance_size = u16at(data, 14) as usize;
        if axis_size < 20 {
            return None;
        }
        let mut axes = Vec::with_capacity(axis_count);
        for i in 0..axis_count {
            let p = axes_off + i * axis_size;
            if p + 20 > data.len() {
                return None;
            }
            axes.push(Axis {
                tag: [u8at(data, p), u8at(data, p + 1), u8at(data, p + 2), u8at(data, p + 3)],
                min: u32at(data, p + 4) as i32 as f32 / 65536.0,
                default: u32at(data, p + 8) as i32 as f32 / 65536.0,
                max: u32at(data, p + 12) as i32 as f32 / 65536.0,
            });
        }
        let mut instances = Vec::new();
        if instance_size >= 4 + axis_count * 4 {
            for i in 0..instance_count {
                let p = axes_off + axis_count * axis_size + i * instance_size;
                if p + 4 + axis_count * 4 > data.len() {
                    break;
                }
                let mut coords = Vec::with_capacity(axis_count);
                for a in 0..axis_count {
                    coords.push(u32at(data, p + 4 + a * 4) as i32 as f32 / 65536.0);
                }
                let name_id = u16at(data, p + 4 + axis_count * 4);
                instances.push((coords, name_id));
            }
        }
        Some(Fvar { axes, instances })
    }

    pub fn axis_index(&self, tag: &[u8; 4]) -> Option<usize> {
        self.axes.iter().position(|a| &a.tag == tag)
    }

    /// 某轴的默认值（找不到轴返回 None）
    pub fn axis(&self, tag: &[u8; 4]) -> Option<&Axis> {
        self.axes.iter().find(|a| &a.tag == tag)
    }

    /// 把设计坐标（按轴顺序）归一化到 [-1, 1]（未提供的轴取默认值 → 0）。
    pub fn normalize(&self, values: &[(usize, f32)]) -> Vec<f32> {
        let mut out = vec![0.0f32; self.axes.len()];
        for &(i, v) in values {
            if let Some(a) = self.axes.get(i) {
                let n = if v < a.default {
                    if a.default > a.min { (v - a.default) / (a.default - a.min) } else { 0.0 }
                } else if v > a.default {
                    if a.max > a.default { (v - a.default) / (a.max - a.default) } else { 0.0 }
                } else {
                    0.0
                };
                out[i] = n.clamp(-1.0, 1.0);
            }
        }
        out
    }
}

// ---------------------------------------------------------------- avar

/// `avar` 轴映射：把归一化坐标经分段线性映射再归一化。
#[derive(Clone, Debug, Default)]
pub struct Avar {
    /// 每轴一组 (from, to) 映射点
    maps: Vec<Vec<(f32, f32)>>,
}

impl Avar {
    pub fn parse(data: &[u8]) -> Option<Avar> {
        if data.len() < 8 {
            return None;
        }
        let axis_count = u16at(data, 6) as usize;
        let mut p = 8;
        let mut maps = Vec::with_capacity(axis_count);
        for _ in 0..axis_count {
            let n = u16at(data, p) as usize;
            p += 2;
            let mut m = Vec::with_capacity(n);
            for _ in 0..n {
                if p + 4 > data.len() {
                    return None;
                }
                let from = f2dot14(u16at(data, p));
                let to = f2dot14(u16at(data, p + 2));
                p += 4;
                m.push((from, to));
            }
            maps.push(m);
        }
        Some(Avar { maps })
    }

    pub fn apply(&self, coords: &mut [f32]) {
        for (i, c) in coords.iter_mut().enumerate() {
            let Some(m) = self.maps.get(i) else { continue };
            if m.is_empty() {
                continue;
            }
            let x = *c;
            let mut y = x;
            for w in m.windows(2) {
                let (x0, y0) = w[0];
                let (x1, y1) = w[1];
                if x >= x0 && x <= x1 {
                    y = if (x1 - x0).abs() < 1e-9 { y1 } else { y0 + (y1 - y0) * (x - x0) / (x1 - x0) };
                    break;
                }
            }
            if x < m[0].0 {
                y = x;
            } else if x > m[m.len() - 1].0 {
                y = x;
            }
            *c = y.clamp(-1.0, 1.0);
        }
    }
}

// ---------------------------------------------------------------- ItemVariationStore

/// 单个 variation region：每轴 (start, peak, end)
pub type Region = Vec<(f32, f32, f32)>;

#[derive(Clone, Debug, Default)]
pub struct VarData {
    pub region_indexes: Vec<u16>,
    /// rows[item][region] = delta
    pub rows: Vec<Vec<i32>>,
}

#[derive(Clone, Debug, Default)]
pub struct ItemVarStore {
    pub regions: Vec<Region>,
    pub datas: Vec<VarData>,
}

/// 规范里的 region scalar：坐标落在区域内时的权重 [0,1]。
pub fn region_scalar(region: &Region, coords: &[f32]) -> f32 {
    let mut s = 1.0f32;
    for (i, &(start, peak, end)) in region.iter().enumerate() {
        let c = coords.get(i).copied().unwrap_or(0.0);
        if peak == 0.0 {
            if start > 0.0 || end < 0.0 {
                return 0.0;
            }
            continue;
        }
        if start > peak || peak > end {
            continue;
        }
        if start < 0.0 && end > 0.0 && peak != 0.0 {
            // 跨越默认点的区域在 peak 处为 1
        }
        let f = if c == peak {
            1.0
        } else if c <= start || c >= end {
            0.0
        } else if c < peak {
            if peak - start == 0.0 { 1.0 } else { (c - start) / (peak - start) }
        } else if end - peak == 0.0 {
            1.0
        } else {
            (end - c) / (end - peak)
        };
        s *= f.max(0.0).min(1.0);
    }
    s
}

impl VarData {
    /// 第 `item` 行在给定归一化坐标下的总增量。
    pub fn delta(&self, store: &ItemVarStore, item: usize, coords: &[f32]) -> f32 {
        let mut sum = 0.0f32;
        let Some(row) = self.rows.get(item) else { return 0.0 };
        for (k, &ridx) in self.region_indexes.iter().enumerate() {
            let Some(region) = store.regions.get(ridx as usize) else { continue };
            let d = row.get(k).copied().unwrap_or(0) as f32;
            if d != 0.0 {
                sum += d * region_scalar(region, coords);
            }
        }
        sum
    }
}

impl ItemVarStore {
    /// 解析 ItemVariationStore（offset 指向结构起点，不含前面的包装长度字段）。
    pub fn parse(data: &[u8], off: usize) -> Option<ItemVarStore> {
        if off + 8 > data.len() {
            return None;
        }
        let format = u16at(data, off);
        if format != 1 {
            return None;
        }
        let region_off = off + u32at(data, off + 2) as usize;
        let data_count = u16at(data, off + 6) as usize;
        let mut regions = Vec::new();
        if region_off + 4 <= data.len() {
            let axis_count = u16at(data, region_off) as usize;
            let region_count = u16at(data, region_off + 2) as usize;
            let mut p = region_off + 4;
            for _ in 0..region_count {
                let mut r = Vec::with_capacity(axis_count);
                for _ in 0..axis_count {
                    let s = f2dot14(u16at(data, p));
                    let pk = f2dot14(u16at(data, p + 2));
                    let e = f2dot14(u16at(data, p + 4));
                    p += 6;
                    r.push((s, pk, e));
                }
                regions.push(r);
            }
        }
        let mut datas = Vec::with_capacity(data_count);
        for i in 0..data_count {
            let o = off + 8 + i * 4;
            if o + 4 > data.len() {
                break;
            }
            let d_off = off + u32at(data, o) as usize;
            let Some(vd) = parse_var_data(data, d_off) else { continue };
            datas.push(vd);
        }
        Some(ItemVarStore { regions, datas })
    }
}

fn parse_var_data(data: &[u8], off: usize) -> Option<VarData> {
    if off + 6 > data.len() {
        return None;
    }
    let item_count = u16at(data, off) as usize;
    let word_delta_count = u16at(data, off + 2);
    let region_index_count = u16at(data, off + 4) as usize;
    let long_words = word_delta_count & 0x8000 != 0;
    let word_count = (word_delta_count & 0x7FFF) as usize;
    let mut p = off + 6;
    let mut region_indexes = Vec::with_capacity(region_index_count);
    for _ in 0..region_index_count {
        region_indexes.push(u16at(data, p));
        p += 2;
    }
    let word_bytes = if long_words { 4usize } else { 2usize };
    let small_bytes = if long_words { 2usize } else { 1usize };
    let word_count = word_count.min(region_index_count);
    let small_count = region_index_count - word_count;
    let mut rows = Vec::with_capacity(item_count);
    for _ in 0..item_count {
        let mut row = Vec::with_capacity(region_index_count);
        for _ in 0..word_count {
            if long_words {
                row.push(u32at(data, p) as i32);
                p += 4;
            } else {
                row.push(i16at(data, p) as i32);
                p += 2;
            }
        }
        for _ in 0..small_count {
            if long_words {
                row.push(i16at(data, p) as i32);
                p += 2;
            } else {
                row.push(u8at(data, p) as i8 as i32);
                p += 1;
            }
        }
        rows.push(row);
    }
    Some(VarData { region_indexes, rows })
}

// ---------------------------------------------------------------- DeltaSetIndexMap

#[derive(Clone, Debug, Default)]
pub struct DeltaSetIndexMap {
    pub map: Vec<(u16, u16)>, // (outer, inner)
}

impl DeltaSetIndexMap {
    pub fn parse(data: &[u8], off: usize) -> Option<DeltaSetIndexMap> {
        if off + 4 > data.len() {
            return None;
        }
        let format = u8at(data, off);
        let entry_format = u8at(data, off + 1);
        let (map_count, mut p) = if format == 0 {
            (u16at(data, off + 2) as usize, off + 4)
        } else if format == 1 {
            (u32at(data, off + 2) as usize, off + 6)
        } else {
            return None;
        };
        let inner_bits = (entry_format & 0x0F) as u32 + 1;
        let entry_size = ((entry_format >> 4) & 0x03) as usize + 1;
        let mut map = Vec::with_capacity(map_count.min(65536));
        for _ in 0..map_count {
            let mut v: u32 = 0;
            for k in 0..entry_size {
                v = (v << 8) | u8at(data, p + k) as u32;
            }
            p += entry_size;
            let mask = if inner_bits >= 32 { u32::MAX } else { (1u32 << inner_bits) - 1 };
            map.push(((v >> inner_bits) as u16, (v & mask) as u16));
        }
        Some(DeltaSetIndexMap { map })
    }

    pub fn lookup(&self, index: usize) -> Option<(u16, u16)> {
        if self.map.is_empty() {
            return None;
        }
        self.map.get(index).copied().or_else(|| self.map.last().copied())
    }
}

// ---------------------------------------------------------------- HVAR

#[derive(Clone, Debug)]
pub struct Hvar {
    pub store: ItemVarStore,
    pub adv_map: Option<DeltaSetIndexMap>,
}

impl Hvar {
    pub fn parse(data: &[u8]) -> Option<Hvar> {
        if data.len() < 20 {
            return None;
        }
        let store_off = u32at(data, 4) as usize;
        let adv_map_off = u32at(data, 8) as usize;
        let store = ItemVarStore::parse(data, store_off)?;
        let adv_map = if adv_map_off != 0 { DeltaSetIndexMap::parse(data, adv_map_off) } else { None };
        Some(Hvar { store, adv_map })
    }

    /// 字形水平宽度增量（设计单位）。
    pub fn advance_delta(&self, gid: u16, coords: &[f32]) -> f32 {
        let (outer, inner) = match &self.adv_map {
            Some(m) => match m.lookup(gid as usize) {
                Some(v) => v,
                None => return 0.0,
            },
            None => (0, gid), // 无映射表时：outer=0, inner=gid
        };
        let Some(vd) = self.store.datas.get(outer as usize) else { return 0.0 };
        vd.delta(&self.store, inner as usize, coords)
    }
}

// ---------------------------------------------------------------- gvar

#[derive(Clone)]
pub struct Gvar {
    data: std::sync::Arc<Vec<u8>>,
    axis_count: usize,
    shared_tuples: Vec<Vec<f32>>,
    /// 每个字形数据在 gvar 表中的 [start, end)
    glyph_range: Vec<(usize, usize)>,
    long_offsets: bool,
}

impl Gvar {
    pub fn parse(data: &[u8], num_glyphs: usize) -> Option<Gvar> {
        if data.len() < 20 {
            return None;
        }
        let axis_count = u16at(data, 4) as usize;
        let shared_count = u16at(data, 6) as usize;
        let shared_off = u32at(data, 8) as usize;
        let glyph_count = u16at(data, 12) as usize;
        let flags = u16at(data, 14);
        let arr_off = u32at(data, 16) as usize;
        let long_offsets = flags & 1 != 0;
        let mut shared_tuples = Vec::with_capacity(shared_count);
        for i in 0..shared_count {
            let p = shared_off + i * axis_count * 2;
            let mut t = Vec::with_capacity(axis_count);
            for a in 0..axis_count {
                t.push(f2dot14(u16at(data, p + a * 2)));
            }
            shared_tuples.push(t);
        }
        let n = glyph_count.max(num_glyphs);
        let mut offs = Vec::with_capacity(n + 1);
        for i in 0..=n {
            let v = if long_offsets {
                u32at(data, 20 + i * 4) as usize
            } else {
                u16at(data, 20 + i * 2) as usize * 2
            };
            offs.push(v);
        }
        let mut glyph_range = Vec::with_capacity(num_glyphs);
        for g in 0..num_glyphs {
            let a = arr_off + offs.get(g).copied().unwrap_or(0);
            let b = arr_off + offs.get(g + 1).copied().unwrap_or(0);
            if a <= b && b <= data.len() {
                glyph_range.push((a, b));
            } else {
                glyph_range.push((0, 0));
            }
        }
        Some(Gvar { data: std::sync::Arc::new(data.to_vec()), axis_count, shared_tuples, glyph_range, long_offsets })
    }

    fn tuple_scalar(&self, peak: &[(f32, f32, f32)], coords: &[f32]) -> f32 {
        let mut s = 1.0f32;
        for i in 0..self.axis_count {
            let (start, pk, end) = peak.get(i).copied().unwrap_or((0.0, 0.0, 0.0));
            let c = coords.get(i).copied().unwrap_or(0.0);
            if pk == 0.0 {
                continue;
            }
            if start > pk || pk > end {
                continue;
            }
            if start < 0.0 && end > 0.0 && pk != 0.0 {
                continue;
            }
            let f = if c == pk {
                1.0
            } else if c <= start || c >= end {
                0.0
            } else if c < pk {
                if pk - start == 0.0 { 1.0 } else { (c - start) / (pk - start) }
            } else if end - pk == 0.0 {
                1.0
            } else {
                (end - c) / (end - pk)
            };
            s *= f.clamp(0.0, 1.0);
        }
        s
    }

    /// 计算某个字形在 coords 下的各点 (dx, dy) 增量（设计单位）；点数不含 4 个 phantom 点。
    /// 返回空 Vec 表示无变化。
    pub fn apply(&self, gid: usize, coords: &[f32], npoints: usize) -> Vec<(f32, f32)> {
        let data: &[u8] = &self.data;
        let mut out = vec![(0.0f32, 0.0f32); npoints];
        let Some(&(start, end)) = self.glyph_range.get(gid) else { return out };
        if end <= start || end > data.len() {
            return out;
        }
        let g = &data[start..end];
        if g.len() < 4 {
            return out;
        }
        let tuple_count_raw = u16at(g, 0);
        let shared_points = tuple_count_raw & 0x8000 != 0;
        let tuple_count = (tuple_count_raw & 0x0FFF) as usize;
        let data_off = u16at(g, 2) as usize;
        if tuple_count == 0 {
            return out;
        }
        // 先读所有 tuple headers
        struct Tup {
            size: usize,
            peak: Vec<(f32, f32, f32)>,
            private_points: bool,
        }
        let mut headers = Vec::with_capacity(tuple_count);
        let mut hp = 4usize;
        for _ in 0..tuple_count {
            if hp + 4 > g.len() {
                break;
            }
            let size = u16at(g, hp) as usize;
            let index = u16at(g, hp + 2);
            hp += 4;
            let mut peak: Vec<(f32, f32, f32)> = Vec::with_capacity(self.axis_count);
            if index & 0x8000 != 0 {
                // EMBEDDED_PEAK_TUPLE
                for a in 0..self.axis_count {
                    let v = f2dot14(u16at(g, hp + a * 2));
                    peak.push((v, v, v));
                }
                hp += self.axis_count * 2;
            } else {
                let si = (index & 0x0FFF) as usize;
                let st = self.shared_tuples.get(si).cloned().unwrap_or_default();
                for a in 0..self.axis_count {
                    let v = st.get(a).copied().unwrap_or(0.0);
                    peak.push((v, v, v));
                }
            }
            let intermediate = index & 0x4000 != 0;
            if intermediate {
                // 中间区域：先 axisCount 个 start，再 axisCount 个 end（peak 不变）
                for p in peak.iter_mut() {
                    p.0 = f2dot14(u16at(g, hp));
                    hp += 2;
                }
                for p in peak.iter_mut() {
                    p.2 = f2dot14(u16at(g, hp));
                    hp += 2;
                }
            }
            let private_points = index & 0x2000 != 0;
            headers.push(Tup { size, peak, private_points });
        }
        let mut dp = data_off; // 序列化数据区
        let mut shared_pts: Option<Vec<usize>> = None;
        if shared_points {
            let (pts, np) = read_packed_points(g, dp, npoints + 4);
            dp = np;
            shared_pts = Some(pts);
        }
        for h in &headers {
            let scalar = self.tuple_scalar(&h.peak, coords);
            let mut p = dp;
            let tuple_end = dp + h.size;
            if h.private_points {
                let (pts, np) = read_packed_points(g, p, npoints + 4);
                p = np;
                if scalar != 0.0 {
                    // 有私有 points：需要读取并应用
                    let (dx, dy) = read_deltas(g, p, npoints + 4, pts.len(), npoints);
                    for (k, &pi) in pts.iter().enumerate() {
                        if pi < npoints {
                            if let (Some(a), Some(b)) = (dx.get(k), dy.get(k)) {
                                out[pi].0 += *a as f32 * scalar;
                                out[pi].1 += *b as f32 * scalar;
                            }
                        }
                    }
                }
            } else if scalar != 0.0 {
                let pts: Vec<usize> = match &shared_pts {
                    Some(v) => v.clone(),
                    None => (0..(npoints + 4)).collect(), // 未给 points：应用到全部点
                };
                let (dx, dy) = read_deltas(g, p, npoints + 4, pts.len(), npoints);
                for (k, &pi) in pts.iter().enumerate() {
                    if pi < npoints {
                        if let (Some(a), Some(b)) = (dx.get(k), dy.get(k)) {
                            out[pi].0 += *a as f32 * scalar;
                            out[pi].1 += *b as f32 * scalar;
                        }
                    }
                }
            }
            dp = tuple_end;
        }
        let _ = self.long_offsets;
        out
    }
}

/// 读 packed point numbers。返回 (点号列表, 新位置)。count==0 表示全部点（含 phantom）。
/// total_points：全部点数（含 phantom），用于「全部点」展开。
fn read_packed_points(g: &[u8], mut p: usize, total_points: usize) -> (Vec<usize>, usize) {
    let mut pts = Vec::new();
    let first = u8at(g, p);
    p += 1;
    if first == 0 {
        return ((0..total_points).collect(), p);
    }
    let count = if first & 0x80 != 0 {
        (((first as usize & 0x7F) << 8) | u8at(g, p) as usize) as usize
    } else {
        first as usize
    };
    if first & 0x80 != 0 {
        p += 1;
    }
    let mut read = 0usize;
    while read < count && p < g.len() {
        let ctrl = u8at(g, p);
        p += 1;
        let words = ctrl & 0x80 != 0;
        let run = (ctrl & 0x7F) as usize + 1;
        for _ in 0..run {
            if read >= count {
                break;
            }
            let delta = if words {
                let mut v = 0usize;
                loop {
                    let w = u16at(g, p);
                    p += 2;
                    v = (v << 15) | (w & 0x7FFF) as usize;
                    if w & 0x8000 == 0 || p >= g.len() {
                        break;
                    }
                }
                v
            } else {
                let b = u8at(g, p);
                p += 1;
                if b & 0x80 != 0 {
                    let b2 = u8at(g, p);
                    p += 1;
                    (((b & 0x7F) as usize) << 8) | b2 as usize
                } else {
                    b as usize
                }
            };
            // 点号是差值编码：累计
            let last = pts.last().map(|&v| v as isize).unwrap_or(0) as isize;
            pts.push((last + delta as isize) as usize);
            read += 1;
        }
    }
    (pts, p)
}

/// 读 packed deltas 为两个数组：x 增量（npoints 个）与 y 增量。返回 (dx, dy)。
fn read_deltas(g: &[u8], mut p: usize, total_points: usize, count: usize, npoints: usize) -> (Vec<i32>, Vec<i32>) {
    let mut vals = Vec::with_capacity(count * 2);
    let need = count * 2;
    while vals.len() < need && p < g.len() {
        let ctrl = u8at(g, p);
        p += 1;
        let run = (ctrl & 0x3F) as usize + 1;
        if ctrl & 0x80 != 0 {
            for _ in 0..run {
                if vals.len() >= need {
                    break;
                }
                vals.push(0);
            }
        } else if ctrl & 0x40 != 0 {
            for _ in 0..run {
                if vals.len() >= need {
                    break;
                }
                vals.push(i16at(g, p) as i32);
                p += 2;
            }
        } else {
            for _ in 0..run {
                if vals.len() >= need {
                    break;
                }
                vals.push(u8at(g, p) as i8 as i32);
                p += 1;
            }
        }
    }
    let dx = vals.iter().take(count.min(vals.len())).copied().collect();
    let dy = vals.iter().skip(count.min(vals.len())).take(count.min(vals.len())).copied().collect();
    let _ = (total_points, npoints);
    (dx, dy)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn fvar_normalize_and_scalars() {
        let f = Fvar {
            axes: vec![Axis { tag: *b"wght", min: 400.0, default: 400.0, max: 700.0 }],
            instances: vec![],
        };
        assert!((f.normalize(&[(0, 400.0)])[0]).abs() < 1e-6);
        assert!((f.normalize(&[(0, 700.0)])[0] - 1.0).abs() < 1e-6);
        assert!((f.normalize(&[(0, 550.0)])[0] - 0.5).abs() < 1e-6);
        let region: Region = vec![(0.0, 1.0, 1.0)];
        assert!((region_scalar(&region, &[1.0]) - 1.0).abs() < 1e-6);
        assert!((region_scalar(&region, &[0.0])).abs() < 1e-6);
        assert!((region_scalar(&[vec![(0.0, 1.0, 1.0)]][0], &[0.5]) - 0.5).abs() < 1e-6);
    }

    #[test]
    fn var_data_delta_and_index_map() {
        // 一个 ItemVariationStore：1 个 region（wght 0..1..1），1 个 VarData 两个 item
        let mut d = Vec::new();
        d.extend_from_slice(&1u16.to_be_bytes()); // format
        d.extend_from_slice(&12u32.to_be_bytes()); // regionListOffset = 12（8 头部 + 4 偏移）
        d.extend_from_slice(&1u16.to_be_bytes()); // dataCount
        d.extend_from_slice(&28u32.to_be_bytes()); // data offset (12 + 4 + 6*1 = 22? 用 28 也行需补空)
        // region list at 12: axisCount=1 regionCount=1 region (0,1,1)
        d.extend_from_slice(&1u16.to_be_bytes());
        d.extend_from_slice(&1u16.to_be_bytes());
        for v in [0.0f32, 1.0, 1.0] {
            d.extend_from_slice(&((v * 16384.0) as i16).to_be_bytes());
        }
        while d.len() < 28 {
            d.push(0);
        }
        // VarData at 28: itemCount=2, wordDeltaCount=0, regionIndexCount=1, regionIndexes=[0], rows: [10, -20] bytes
        d.extend_from_slice(&2u16.to_be_bytes());
        d.extend_from_slice(&0u16.to_be_bytes());
        d.extend_from_slice(&1u16.to_be_bytes());
        d.extend_from_slice(&0u16.to_be_bytes());
        d.push(10);
        d.push((-20i8) as u8);
        let st = ItemVarStore::parse(&d, 0).expect("parse store");
        assert_eq!(st.datas[0].delta(&st, 0, &[1.0]), 10.0);
        assert_eq!(st.datas[0].delta(&st, 1, &[1.0]), -20.0);
        assert_eq!(st.datas[0].delta(&st, 1, &[0.0]), 0.0);
        // DeltaSetIndexMap format 0: 1 entry, entryFormat innerBits=8 (0x1F? inner bits-1=7), size 2? 测试 lookup
        let m = [0u8, 0x17, 0, 2, 0x00, 0x05, 0x01, 0x02];
        let dm = DeltaSetIndexMap::parse(&m, 0).unwrap();
        assert_eq!(dm.lookup(0), Some((0, 5)));
        assert_eq!(dm.lookup(1), Some((1, 2)));
        assert_eq!(dm.lookup(99), Some((1, 2)));
    }

    fn max_x_of_a(fixture: &str, weight: u16) -> f32 {
        let path = format!("{}/tests/fixtures/{}", env!("CARGO_MANIFEST_DIR"), fixture);
        let bytes = std::fs::read(&path).expect("read fixture");
        let sfnt = crate::fontweb::normalize_font(bytes).expect("normalize font");
        let face = crate::font::Face::from_bytes(sfnt).expect("parse face");
        assert!(face.varies_weight(), "{fixture}: 应识别 wght 轴并读出 fvar");
        let gid = face.glyph_id('A').expect("glyph A");
        let coords = face.weight_coords(weight);
        let rings = face.raw_rings_at(gid, 0, if coords.is_empty() { None } else { Some(&coords) });
        rings.iter().flatten().map(|p| p.0).fold(f32::MIN, f32::max)
    }

    #[test]
    fn variable_ttf_gvar_and_woff2() {
        for f in ["varbold.ttf", "varbold.woff2"] {
            let w400 = max_x_of_a(f, 400);
            let w700 = max_x_of_a(f, 700);
            assert!((w400 - 300.0).abs() < 1.0, "{f} @400 maxx={w400}");
            assert!((w700 - 500.0).abs() < 1.0, "{f} @700 maxx={w700}");
        }
    }

    #[test]
    fn cff2_blend_and_woff2() {
        for f in ["cff2.otf", "cff2.woff2"] {
            let w400 = max_x_of_a(f, 400);
            let w700 = max_x_of_a(f, 700);
            assert!((w400 - 300.0).abs() < 1.0, "{f} @400 maxx={w400}");
            assert!((w700 - 500.0).abs() < 1.0, "{f} @700 maxx={w700}");
        }
    }

    #[test]
    fn cff_inside_woff2_still_decodes() {
        for f in ["cff.otf", "cff.woff2"] {
            let path = format!("{}/tests/fixtures/{}", env!("CARGO_MANIFEST_DIR"), f);
            let bytes = std::fs::read(&path).unwrap();
            let sfnt = crate::fontweb::normalize_font(bytes).unwrap();
            let face = crate::font::Face::from_bytes(sfnt).unwrap();
            assert!(!face.varies_weight());
            let gid = face.glyph_id('A').unwrap();
            let rings = face.raw_rings_at(gid, 0, None);
            let maxx = rings.iter().flatten().map(|p| p.0).fold(f32::MIN, f32::max);
            assert!((maxx - 300.0).abs() < 1.0, "{f} maxx={maxx}");
        }
    }

}

// ---------------------------------------------------------------- CFF2 VariationStore

/// CFF2 顶层的 VariationStore：前 2 字节是后续 ItemVariationStore 的字节长度。
#[derive(Clone, Debug, Default)]
pub struct Cff2Var {
    pub store: ItemVarStore,
    /// 当前归一化坐标（已应用 avar）
    pub coords: Vec<f32>,
}

impl Cff2Var {
    pub fn parse(data: &[u8], off: usize, coords: Vec<f32>) -> Option<Cff2Var> {
        if off + 2 > data.len() {
            return None;
        }
        let store = ItemVarStore::parse(data, off + 2)?;
        Some(Cff2Var { store, coords })
    }

    /// 第 `vsindex` 个 ItemVariationData 对应的 region 标量列表（k 个）。
    pub fn scalars_for(&self, vsindex: usize) -> Vec<f32> {
        let Some(vd) = self.store.datas.get(vsindex) else { return Vec::new() };
        vd.region_indexes
            .iter()
            .map(|&ri| {
                self.store
                    .regions
                    .get(ri as usize)
                    .map(|r| region_scalar(r, &self.coords))
                    .unwrap_or(0.0)
            })
            .collect()
    }
}
