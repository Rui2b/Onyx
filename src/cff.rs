//! 自研 CFF / OpenType (Type 2 charstring) 解析器。
//!
//! 支持：普通 CFF 与 CID-keyed CFF（Noto Sans/Serif CJK 这类），FDSelect 格式 0/3。
//! 输出的轮廓坐标是 charstring 单位（通常 1 em = 1000 单位），由 font.rs 统一缩放。

#[derive(Clone)]
pub struct CffFont {
    data: std::sync::Arc<Vec<u8>>,
    charstrings: Vec<(usize, usize)>,
    gsubrs: Vec<(usize, usize)>,
    /// 每个 Font DICT 的局部 Subrs 与宽度参数
    fds: Vec<Priv>,
    /// 字形 → FD 索引（CID 字体才有内容）
    fd_select: Vec<u8>,
    /// FontMatrix 的 a（0.001 表示 1000 单位/em）
    matrix_a: f32,
}

#[derive(Default, Clone)]
pub struct Priv {
    subrs: Vec<(usize, usize)>,
    nominal: f32,
    default_w: f32,
}

fn u8at(d: &[u8], i: usize) -> u8 {
    d.get(i).copied().unwrap_or(0)
}
fn u16at(d: &[u8], i: usize) -> u16 {
    ((u8at(d, i) as u16) << 8) | u8at(d, i + 1) as u16
}
fn u32at(d: &[u8], i: usize) -> u32 {
    ((u16at(d, i) as u32) << 16) | u16at(d, i + 2) as u32
}

/// 读一个 CFF INDEX，返回各项的绝对偏移区间与结束位置。
fn read_index(d: &[u8], pos: usize) -> Option<(Vec<(usize, usize)>, usize)> {
    let count = u16at(d, pos) as usize;
    if count == 0 {
        return Some((Vec::new(), pos + 2));
    }
    let off_size = u8at(d, pos + 2) as usize;
    if off_size == 0 || off_size > 4 {
        return None;
    }
    let off_base = pos + 3;
    let mut offsets = Vec::with_capacity(count + 1);
    for i in 0..=count {
        let p = off_base + i * off_size;
        let mut v = 0usize;
        for k in 0..off_size {
            v = (v << 8) | u8at(d, p + k) as usize;
        }
        offsets.push(v);
    }
    let data_base = off_base + (count + 1) * off_size - 1;
    let mut items = Vec::with_capacity(count);
    for i in 0..count {
        let a = data_base + offsets[i];
        let b = data_base + offsets[i + 1];
        items.push((a, b));
    }
    let end = data_base + *offsets.last().unwrap_or(&0);
    Some((items, end))
}

/// DICT 操作数/操作符解析结果
struct Dict {
    ops: Vec<(usize, Vec<f32>)>,
}

impl Dict {
    fn parse(d: &[u8]) -> Dict {
        let mut ops = Vec::new();
        let mut stack: Vec<f32> = Vec::new();
        let mut i = 0usize;
        while i < d.len() {
            let b = d[i];
            match b {
                0..=27 => {
                    i += 1;
                    let mut op = b as usize;
                    if b == 12 {
                        op = 1200 + u8at(d, i) as usize;
                        i += 1;
                    }
                    ops.push((op, std::mem::take(&mut stack)));
                }
                28 => {
                    stack.push(i16at(d, i + 1) as f32);
                    i += 3;
                }
                29 => {
                    stack.push(u32at(d, i + 1) as i32 as f32);
                    i += 5;
                }
                30 => {
                    // real：nibble 编码
                    i += 1;
                    let mut text = String::new();
                    let mut done = false;
                    while i < d.len() && !done {
                        let v = u8at(d, i);
                        i += 1;
                        for nib in [v >> 4, v & 15] {
                            match nib {
                                0..=9 => text.push((b'0' + nib) as char),
                                0xa => text.push('.'),
                                0xb => text.push('E'),
                                0xc => text.push_str("E-"),
                                0xe => text.push('-'),
                                0xf => {
                                    done = true;
                                    break;
                                }
                                _ => {}
                            }
                        }
                    }
                    stack.push(text.parse::<f32>().unwrap_or(0.0));
                }
                32..=246 => {
                    stack.push(b as f32 - 139.0);
                    i += 1;
                }
                247..=250 => {
                    stack.push((b as f32 - 247.0) * 256.0 + u8at(d, i + 1) as f32 + 108.0);
                    i += 2;
                }
                251..=254 => {
                    stack.push(-(b as f32 - 251.0) * 256.0 - u8at(d, i + 1) as f32 - 108.0);
                    i += 2;
                }
                _ => i += 1,
            }
        }
        Dict { ops }
    }

    fn get(&self, op: usize) -> Option<&[f32]> {
        self.ops.iter().rev().find(|(o, _)| *o == op).map(|(_, v)| v.as_slice())
    }
}

fn i16at(d: &[u8], i: usize) -> i16 {
    u16at(d, i) as i16
}

impl CffFont {
    pub fn parse(data: &[u8]) -> Option<CffFont> {
        let dbg = std::env::var("PRISM_CFF_DEBUG").or_else(|_| std::env::var("RUMA_CFF_DEBUG")).is_ok();
        let hdr_size = u8at(data, 2) as usize;
        let d = |m: &str, v: String| if dbg { eprintln!("[cff] {m}: {v}") };
        d("hdr", format!("major={} hdrSize={hdr_size} len={}", u8at(data, 0), data.len()));
        let (names, pos) = read_index(data, hdr_size)?;
        d("name index", format!("{} 项, 下一位置 {pos}", names.len()));
        let (top_items, pos) = read_index(data, pos)?;
        d("top index", format!("{} 项 [{:?}], 下一位置 {pos}", top_items.len(), top_items));
        let (strings, pos) = read_index(data, pos)?;
        d("string index", format!("{} 项, 下一位置 {pos}", strings.len()));
        let (gsubrs, _pos) = read_index(data, pos)?;
        d("gsubr index", format!("{} 项", gsubrs.len()));
        d("indexes", format!("top={} gsubrs={}", top_items.len(), gsubrs.len()));
        let top_range = *top_items.first()?;
        let top = Dict::parse(&data[top_range.0..top_range.1]);
        d("top ops", format!("{:?}", top.ops.iter().map(|(o, v)| (*o, v.len())).collect::<Vec<_>>()));
        let cs_off = top.get(17)?[0] as usize;
        d("charstrings off", format!("{cs_off}"));
        let (charstrings, _) = read_index(data, cs_off)?;
        d("glyphs", format!("{}", charstrings.len()));

        let matrix_a = top
            .get(1207)
            .and_then(|v| v.first().copied())
            .filter(|v| *v > 0.0)
            .unwrap_or(0.001);

        let mut cff = CffFont {
            data: std::sync::Arc::new(data.to_vec()),
            charstrings,
            gsubrs,
            fds: vec![Priv::default()],
            fd_select: Vec::new(),
            matrix_a,
        };

        // CID-keyed：FDArray + FDSelect
        if let Some(fda) = top.get(1236) {
            if let Some(&off) = fda.first() {
                let off = off as usize;
                if let Some((fds, _)) = read_index(data, off) {
                    let mut list = Vec::new();
                    for (a, b) in fds {
                        let d = Dict::parse(&data[a..b]);
                        list.push(cff.priv_from_dict(&d));
                    }
                    if !list.is_empty() {
                        cff.fds = list;
                    }
                }
            }
            if let Some(&off) = top.get(1237).and_then(|v| v.first()) {
                cff.fd_select = cff.parse_fd_select(off as usize);
            }
        } else {
            let p = cff.priv_from_dict(&top);
            cff.fds = vec![p];
        }
        Some(cff)
    }

    fn priv_from_dict(&self, d: &Dict) -> Priv {
        let mut p = Priv::default();
        if let Some(v) = d.get(18) {
            if v.len() >= 2 {
                let size = v[0] as usize;
                let off = v[1] as usize;
                if off + size <= self.data.len() {
                    let pd = Dict::parse(&self.data[off..off + size]);
                    if let Some(s) = pd.get(19).and_then(|v| v.first()) {
                        if let Some((subrs, _)) = read_index(&self.data, off + *s as usize) {
                            p.subrs = subrs;
                        }
                    }
                    if let Some(w) = pd.get(20).and_then(|v| v.first()) {
                        p.default_w = *w;
                    }
                    if let Some(w) = pd.get(21).and_then(|v| v.first()) {
                        p.nominal = *w;
                    }
                }
            }
        }
        p
    }

    fn parse_fd_select(&self, off: usize) -> Vec<u8> {
        let n = self.charstrings.len();
        let fmt = u8at(&self.data, off);
        let mut out = vec![0u8; n];
        match fmt {
            0 => {
                for (i, slot) in out.iter_mut().enumerate() {
                    *slot = u8at(&self.data, off + 1 + i);
                }
            }
            3 => {
                let nranges = u16at(&self.data, off + 1) as usize;
                for i in 0..nranges {
                    let p = off + 3 + i * 3;
                    let first = u16at(&self.data, p) as usize;
                    let fd = u8at(&self.data, p + 2);
                    let next = if i + 1 < nranges {
                        u16at(&self.data, off + 3 + (i + 1) * 3) as usize
                    } else {
                        n
                    };
                    for g in first..next.min(n) {
                        out[g] = fd;
                    }
                }
            }
            _ => {}
        }
        out
    }

    /// 字形轮廓（charstring 单位）。
    pub fn rings(&self, gid: u16) -> Vec<Vec<(f32, f32)>> {
        let gid = gid as usize;
        let Some(&(a, b)) = self.charstrings.get(gid) else {
            return Vec::new();
        };
        let fd = self.fd_select.get(gid).copied().unwrap_or(0) as usize;
        let privd = self.fds.get(fd).cloned().unwrap_or_default();
        let mut it = Interp {
            prog: &self.data[a..b],
            pos: 0,
            gsubrs: &self.gsubrs,
            lsubrs: &privd.subrs,
            data: &self.data,
            stack: Vec::new(),
            x: 0.0,
            y: 0.0,
            rings: Vec::new(),
            cur: Vec::new(),
            stems: 0,
            width_done: false,
            nominal: privd.nominal,
            default_w: privd.default_w,
            depth: 0,
            done: false,
            cff2: false,
            vsindex: 0,
            var: None,
        };
        it.run();
        it.finish_ring();
        it.rings
    }

    pub fn units_per_em(&self) -> f32 {
        if self.matrix_a > 0.0 {
            1.0 / self.matrix_a
        } else {
            1000.0
        }
    }

    pub fn num_glyphs(&self) -> usize {
        self.charstrings.len()
    }
}

/// 读 CFF2 的 INDEX（count 为 u32）。
fn read_index_cff2(d: &[u8], pos: usize) -> Option<(Vec<(usize, usize)>, usize)> {
    let count = u32at(d, pos) as usize;
    if count == 0 {
        return Some((Vec::new(), pos + 4));
    }
    if count > 100_000 {
        return None;
    }
    let off_size = u8at(d, pos + 4) as usize;
    if off_size == 0 || off_size > 4 {
        return None;
    }
    let off_base = pos + 5;
    let mut offsets = Vec::with_capacity(count + 1);
    for i in 0..=count {
        let p = off_base + i * off_size;
        let mut v = 0usize;
        for k in 0..off_size {
            v = (v << 8) | u8at(d, p + k) as usize;
        }
        offsets.push(v);
    }
    let data_base = off_base + (count + 1) * off_size - 1;
    let mut items = Vec::with_capacity(count);
    for i in 0..count {
        let a = data_base + offsets[i];
        let b = data_base + offsets[i + 1];
        if b < a || b > d.len() {
            return None;
        }
        items.push((a, b));
    }
    Some((items, data_base + offsets[count]))
}

/// CFF2（OpenType 变体轮廓）字体：结构同 CFF1 但 INDEX 用 u32 计数、没有宽度、
/// 字形轮廓可通过 `blend`/`vsindex` 随轴坐标变化。
#[derive(Clone)]
pub struct Cff2Font {
    data: std::sync::Arc<Vec<u8>>,
    charstrings: Vec<(usize, usize)>,
    gsubrs: Vec<(usize, usize)>,
    fds: Vec<Priv>,
    fd_select: Vec<u8>,
    /// CFF2 的 VariationStore（ItemVariationStore + 每 vsindex 的 region 列表已在 VarData 里）
    vstore: Option<crate::varfont::ItemVarStore>,
}

impl Cff2Font {
    pub fn parse(data: &[u8]) -> Option<Cff2Font> {
        if data.len() < 5 || u8at(data, 0) != 2 {
            return None;
        }
        let hdr_size = u8at(data, 2) as usize;
        let top_len = u16at(data, 3) as usize;
        if hdr_size + top_len > data.len() {
            return None;
        }
        let top = Dict::parse(&data[hdr_size..hdr_size + top_len]);
        let (gsubrs, _) = read_index_cff2(data, hdr_size + top_len)?;
        let cs_off = *top.get(17)?.first()? as usize;
        let (charstrings, _) = read_index_cff2(data, cs_off)?;

        let mut cff = Cff2Font {
            data: std::sync::Arc::new(data.to_vec()),
            charstrings,
            gsubrs,
            fds: vec![Priv::default()],
            fd_select: Vec::new(),
            vstore: None,
        };
        let mut fds = Vec::new();
        if let Some(&off) = top.get(1236).and_then(|v| v.first()) {
            if let Some((items, _)) = read_index_cff2(data, off as usize) {
                for (a, b) in items {
                    let d = Dict::parse(&data[a..b]);
                    fds.push(cff.priv_from_dict_cff2(&d));
                }
            }
        }
        if !fds.is_empty() {
            cff.fds = fds;
        }
        if let Some(&off) = top.get(1237).and_then(|v| v.first()) {
            cff.fd_select = cff.parse_fd_select(off as usize);
        }
        if let Some(&off) = top.get(24).and_then(|v| v.first()) {
            if off as usize + 2 < data.len() {
                cff.vstore = crate::varfont::ItemVarStore::parse(data, off as usize + 2);
            }
        }
        Some(cff)
    }

    fn priv_from_dict_cff2(&self, d: &Dict) -> Priv {
        let mut p = Priv::default();
        if let Some(v) = d.get(18) {
            if v.len() >= 2 {
                let size = v[0] as usize;
                let off = v[1] as usize;
                if off + size <= self.data.len() {
                    let pd = Dict::parse(&self.data[off..off + size]);
                    if let Some(s) = pd.get(19).and_then(|v| v.first()) {
                        if let Some((subrs, _)) = read_index_cff2(&self.data, off + *s as usize) {
                            p.subrs = subrs;
                        }
                    }
                }
            }
        }
        p
    }

    fn parse_fd_select(&self, off: usize) -> Vec<u8> {
        let n = self.charstrings.len();
        let fmt = u8at(&self.data, off);
        let mut out = vec![0u8; n];
        match fmt {
            0 => {
                for (i, slot) in out.iter_mut().enumerate() {
                    *slot = u8at(&self.data, off + 1 + i);
                }
            }
            3 => {
                let nranges = u16at(&self.data, off + 1) as usize;
                for i in 0..nranges {
                    let p = off + 3 + i * 3;
                    let first = u16at(&self.data, p) as usize;
                    let fd = u8at(&self.data, p + 2);
                    let next = if i + 1 < nranges {
                        u16at(&self.data, off + 3 + (i + 1) * 3) as usize
                    } else {
                        n
                    };
                    for g in first..next.min(n) {
                        out[g] = fd;
                    }
                }
            }
            _ => {}
        }
        out
    }

    /// 在给定归一化轴坐标下的字形轮廓（charstring 单位）。
    pub fn rings_at(&self, gid: u16, coords: &[f32]) -> Vec<Vec<(f32, f32)>> {
        let gid = gid as usize;
        let Some(&(a, b)) = self.charstrings.get(gid) else {
            return Vec::new();
        };
        let fd = self.fd_select.get(gid).copied().unwrap_or(0) as usize;
        let privd = self.fds.get(fd).cloned().unwrap_or_default();
        let var = self.vstore.as_ref().map(|st| crate::varfont::Cff2Var {
            store: st.clone(),
            coords: coords.to_vec(),
        });
        let mut it = Interp {
            prog: &self.data[a..b],
            pos: 0,
            gsubrs: &self.gsubrs,
            lsubrs: &privd.subrs,
            data: &self.data,
            stack: Vec::new(),
            x: 0.0,
            y: 0.0,
            rings: Vec::new(),
            cur: Vec::new(),
            stems: 0,
            width_done: true,
            nominal: 0.0,
            default_w: 0.0,
            depth: 0,
            done: false,
            cff2: true,
            vsindex: 0,
            var: var.as_ref(),
        };
        it.run();
        it.finish_ring();
        it.rings
    }

    pub fn num_glyphs(&self) -> usize {
        self.charstrings.len()
    }
}

struct Interp<'a> {
    prog: &'a [u8],
    pos: usize,
    gsubrs: &'a [(usize, usize)],
    lsubrs: &'a [(usize, usize)],
    data: &'a [u8],
    stack: Vec<f32>,
    x: f32,
    y: f32,
    rings: Vec<Vec<(f32, f32)>>,
    cur: Vec<(f32, f32)>,
    stems: usize,
    width_done: bool,
    nominal: f32,
    default_w: f32,
    depth: u32,
    done: bool,
    /// CFF2 模式：不处理宽度、endchar 可省略
    cff2: bool,
    vsindex: usize,
    var: Option<&'a crate::varfont::Cff2Var>,
}

impl<'a> Interp<'a> {
    fn finish_ring(&mut self) {
        if self.cur.len() >= 2 {
            self.rings.push(std::mem::take(&mut self.cur));
        } else {
            self.cur.clear();
        }
    }

    fn move_to(&mut self, x: f32, y: f32) {
        self.finish_ring();
        self.x = x;
        self.y = y;
        self.cur.push((x, y));
    }

    fn line_to(&mut self, x: f32, y: f32) {
        self.x = x;
        self.y = y;
        self.cur.push((x, y));
    }

    fn curve_to(&mut self, c1: (f32, f32), c2: (f32, f32), p: (f32, f32)) {
        let p0 = (self.x, self.y);
        let steps = 8;
        for i in 1..=steps {
            let t = i as f32 / steps as f32;
            let mt = 1.0 - t;
            let bx = mt * mt * mt * p0.0
                + 3.0 * mt * mt * t * c1.0
                + 3.0 * mt * t * t * c2.0
                + t * t * t * p.0;
            let by = mt * mt * mt * p0.1
                + 3.0 * mt * mt * t * c1.1
                + 3.0 * mt * t * t * c2.1
                + t * t * t * p.1;
            self.cur.push((bx, by));
        }
        self.x = p.0;
        self.y = p.1;
    }

    fn bias(n: usize) -> i32 {
        if n < 1240 {
            107
        } else if n < 33900 {
            1131
        } else {
            32768
        }
    }

    fn take_width(&mut self, expected_even: bool) {
        if self.width_done || self.cff2 {
            return;
        }
        self.width_done = true;
        let odd = self.stack.len() % 2 == 1;
        if expected_even && odd {
            let w = self.stack.remove(0) + self.nominal;
            let _ = w;
        }
    }

    fn take_width_count(&mut self, n: usize) {
        if self.width_done || self.cff2 {
            return;
        }
        self.width_done = true;
        if self.stack.len() > n {
            let w = self.stack.remove(0) + self.nominal;
            let _ = w;
        }
    }

    /// CFF2 `blend`：栈底→顶依次为 n 个默认值、n 组每组 k 个 delta、n。
    fn blend(&mut self) {
        let n = self.stack.pop().unwrap_or(0.0) as i32;
        if n <= 0 {
            return;
        }
        let n = n as usize;
        let Some(var) = self.var else {
            self.stack.clear();
            return;
        };
        let scalars = var.scalars_for(self.vsindex);
        let k = scalars.len();
        let need = n + n * k;
        if n > 256 || self.stack.len() < need {
            self.stack.clear();
            return;
        }
        let start = self.stack.len() - need;
        let mut out = Vec::with_capacity(n);
        for i in 0..n {
            let mut v = self.stack[start + i];
            for j in 0..k {
                v += self.stack[start + n + i * k + j] * scalars[j];
            }
            out.push(v);
        }
        self.stack.truncate(start);
        self.stack.extend(out);
    }

    fn run(&mut self) {
        while self.pos < self.prog.len() && !self.done {
            let b = self.prog[self.pos];
            self.pos += 1;
            match b {
                28 => {
                    let v = i16at(self.prog, self.pos) as f32;
                    self.pos += 2;
                    self.stack.push(v);
                }
                32..=246 => self.stack.push(b as f32 - 139.0),
                247..=250 => {
                    let v = (b as f32 - 247.0) * 256.0 + u8at(self.prog, self.pos) as f32 + 108.0;
                    self.pos += 1;
                    self.stack.push(v);
                }
                251..=254 => {
                    let v = -(b as f32 - 251.0) * 256.0 - u8at(self.prog, self.pos) as f32 - 108.0;
                    self.pos += 1;
                    self.stack.push(v);
                }
                255 => {
                    let v = u32at(self.prog, self.pos) as i32 as f32 / 65536.0;
                    self.pos += 4;
                    self.stack.push(v);
                }
                1 | 3 | 18 | 23 => {
                    // hstem / vstem / hstemhm / vstemhm
                    self.take_width(true);
                    self.stems += self.stack.len() / 2;
                    self.stack.clear();
                }
                19 | 20 => {
                    // hintmask / cntrmask
                    if !self.stack.is_empty() {
                        self.stems += self.stack.len() / 2;
                        self.stack.clear();
                    }
                    self.pos += (self.stems + 7) / 8;
                }
                21 => {
                    self.take_width_count(2);
                    let dy = self.stack.get(1).copied().unwrap_or(0.0);
                    let dx = self.stack.get(0).copied().unwrap_or(0.0);
                    self.stack.clear();
                    let (nx, ny) = (self.x + dx, self.y + dy);
                    self.move_to(nx, ny);
                }
                22 => {
                    self.take_width_count(1);
                    let dx = self.stack.get(0).copied().unwrap_or(0.0);
                    self.stack.clear();
                    let (nx, ny) = (self.x + dx, self.y);
                    self.move_to(nx, ny);
                }
                4 => {
                    self.take_width_count(1);
                    let dy = self.stack.get(0).copied().unwrap_or(0.0);
                    self.stack.clear();
                    let (nx, ny) = (self.x, self.y + dy);
                    self.move_to(nx, ny);
                }
                5 => {
                    let s = std::mem::take(&mut self.stack);
                    let mut i = 0;
                    while i + 1 < s.len() {
                        let (nx, ny) = (self.x + s[i], self.y + s[i + 1]);
                        self.line_to(nx, ny);
                        i += 2;
                    }
                }
                6 | 7 => {
                    let s = std::mem::take(&mut self.stack);
                    let mut horiz = b == 6;
                    for v in s {
                        let (nx, ny) = if horiz { (self.x + v, self.y) } else { (self.x, self.y + v) };
                        self.line_to(nx, ny);
                        horiz = !horiz;
                    }
                }
                8 => {
                    let s = std::mem::take(&mut self.stack);
                    let mut i = 0;
                    while i + 5 < s.len() {
                        let (x1, y1) = (self.x + s[i], self.y + s[i + 1]);
                        let (x2, y2) = (x1 + s[i + 2], y1 + s[i + 3]);
                        let (x3, y3) = (x2 + s[i + 4], y2 + s[i + 5]);
                        self.curve_to((x1, y1), (x2, y2), (x3, y3));
                        i += 6;
                    }
                }
                24 => {
                    // rcurveline
                    let s = std::mem::take(&mut self.stack);
                    let mut i = 0;
                    while i + 5 < s.len() && s.len() - i >= 8 {
                        let (x1, y1) = (self.x + s[i], self.y + s[i + 1]);
                        let (x2, y2) = (x1 + s[i + 2], y1 + s[i + 3]);
                        let (x3, y3) = (x2 + s[i + 4], y2 + s[i + 5]);
                        self.curve_to((x1, y1), (x2, y2), (x3, y3));
                        i += 6;
                    }
                    if i + 1 < s.len() {
                        let (nx, ny) = (self.x + s[i], self.y + s[i + 1]);
                        self.line_to(nx, ny);
                    }
                }
                25 => {
                    // rlinecurve
                    let s = std::mem::take(&mut self.stack);
                    let mut i = 0;
                    while s.len() - i >= 8 {
                        let (nx, ny) = (self.x + s[i], self.y + s[i + 1]);
                        self.line_to(nx, ny);
                        i += 2;
                    }
                    if i + 5 < s.len() {
                        let (x1, y1) = (self.x + s[i], self.y + s[i + 1]);
                        let (x2, y2) = (x1 + s[i + 2], y1 + s[i + 3]);
                        let (x3, y3) = (x2 + s[i + 4], y2 + s[i + 5]);
                        self.curve_to((x1, y1), (x2, y2), (x3, y3));
                    }
                }
                26 | 27 => {
                    // vvcurveto / hhcurveto
                    let s = std::mem::take(&mut self.stack);
                    let mut i = 0usize;
                    let mut extra = 0.0f32;
                    if s.len() % 4 == 1 {
                        extra = s[0];
                        i = 1;
                    }
                    while i + 3 < s.len() {
                        let (x1, y1, x2, y2, x3, y3);
                        if b == 26 {
                            // vv: [dx1] dy1 dx2 dy2 dx3 dy3
                            let dx1 = if i == 1 { extra } else { 0.0 };
                            x1 = self.x + dx1;
                            y1 = self.y + s[i];
                            x2 = x1 + s[i + 1];
                            y2 = y1 + s[i + 2];
                            x3 = x2;
                            y3 = y2 + s[i + 3];
                        } else {
                            let dy1 = if i == 1 { extra } else { 0.0 };
                            x1 = self.x + s[i];
                            y1 = self.y + dy1;
                            x2 = x1 + s[i + 1];
                            y2 = y1 + s[i + 2];
                            x3 = x2 + s[i + 3];
                            y3 = y2;
                        }
                        self.curve_to((x1, y1), (x2, y2), (x3, y3));
                        i += 4;
                    }
                }
                30 | 31 => {
                    // vhcurveto / hvcurveto
                    let s = std::mem::take(&mut self.stack);
                    let mut i = 0usize;
                    let mut horiz_first = b == 31;
                    while i + 3 < s.len() {
                        let last = s.len() - i == 5;
                        let (x1, y1, x2, y2, x3, y3);
                        if horiz_first {
                            x1 = self.x + s[i];
                            y1 = self.y;
                            x2 = x1 + s[i + 1];
                            y2 = y1 + s[i + 2];
                            y3 = y2 + s[i + 3];
                            x3 = if last { x2 + s[i + 4] } else { x2 };
                        } else {
                            x1 = self.x;
                            y1 = self.y + s[i];
                            x2 = x1 + s[i + 1];
                            y2 = y1 + s[i + 2];
                            x3 = x2 + s[i + 3];
                            y3 = if last { y2 + s[i + 4] } else { y2 };
                        }
                        self.curve_to((x1, y1), (x2, y2), (x3, y3));
                        i += 4;
                        horiz_first = !horiz_first;
                    }
                }
                15 => {
                    // vsindex
                    if let Some(v) = self.stack.pop() {
                        self.vsindex = v.max(0.0) as usize;
                    }
                }
                16 => {
                    // blend
                    self.blend();
                }
                10 | 29 => {
                    let (subrs, base) = if b == 10 {
                        (self.lsubrs, 10)
                    } else {
                        (self.gsubrs, 29)
                    };
                    let _ = base;
                    if let Some(idx) = self.stack.pop() {
                        let i = idx as i32 + Self::bias(subrs.len());
                        if i >= 0 && (i as usize) < subrs.len() && self.depth < 10 {
                            let (a, bb) = subrs[i as usize];
                            self.call(&a, &bb);
                        }
                    }
                }
                11 => return,
                14 => {
                    self.take_width_count(0);
                    self.finish_ring();
                    self.done = true;
                }
                12 => {
                    let op = u8at(self.prog, self.pos);
                    self.pos += 1;
                    self.escape(op);
                }
                _ => {}
            }
        }
    }

    fn call(&mut self, a: &usize, b: &usize) {
        let sub = self.prog.to_vec();
        let save_pos = self.pos;
        let saved: &[u8] = &self.data[*a..*b];
        // 递归：把子程序当作独立 program 运行
        let mut it = Interp {
            prog: saved,
            pos: 0,
            gsubrs: self.gsubrs,
            lsubrs: self.lsubrs,
            data: self.data,
            stack: std::mem::take(&mut self.stack),
            x: self.x,
            y: self.y,
            rings: std::mem::take(&mut self.rings),
            cur: std::mem::take(&mut self.cur),
            stems: self.stems,
            width_done: self.width_done,
            nominal: self.nominal,
            default_w: self.default_w,
            depth: self.depth + 1,
            done: false,
            cff2: self.cff2,
            vsindex: self.vsindex,
            var: self.var,
        };
        it.run();
        self.stack = it.stack;
        self.x = it.x;
        self.y = it.y;
        self.rings = it.rings;
        self.cur = it.cur;
        self.stems = it.stems;
        self.width_done = it.width_done;
        self.vsindex = it.vsindex;
        self.depth = it.depth - 1;
        self.pos = save_pos;
        let _ = sub;
    }

    fn escape(&mut self, op: u8) {
        match op {
            34 => {
                // hflex
                let s = std::mem::take(&mut self.stack);
                if s.len() >= 7 {
                    let (x1, y1) = (self.x + s[0], self.y);
                    let (x2, y2) = (x1 + s[1], y1 + s[2]);
                    let (x3, y3) = (x2 + s[3], y2);
                    self.curve_to((x1, y1), (x2, y2), (x3, y3));
                    let (x4, y4) = (x3 + s[4], y3);
                    let (x5, y5) = (x4 + s[5], y4 - s[2]);
                    let (x6, y6) = (x5 + s[6], y5);
                    self.curve_to((x4, y4), (x5, y5), (x6, y6));
                }
            }
            35 => {
                // flex
                let s = std::mem::take(&mut self.stack);
                if s.len() >= 13 {
                    let (x1, y1) = (self.x + s[0], self.y + s[1]);
                    let (x2, y2) = (x1 + s[2], y1 + s[3]);
                    let (x3, y3) = (x2 + s[4], y2 + s[5]);
                    self.curve_to((x1, y1), (x2, y2), (x3, y3));
                    let (x4, y4) = (x3 + s[6], y3 + s[7]);
                    let (x5, y5) = (x4 + s[8], y4 + s[9]);
                    let (x6, y6) = (x5 + s[10], y5 + s[11]);
                    self.curve_to((x4, y4), (x5, y5), (x6, y6));
                }
            }
            36 => {
                // hflex1
                let s = std::mem::take(&mut self.stack);
                if s.len() >= 9 {
                    let (x1, y1) = (self.x + s[0], self.y + s[1]);
                    let (x2, y2) = (x1 + s[2], y1 + s[3]);
                    let (x3, y3) = (x2 + s[4], y2);
                    self.curve_to((x1, y1), (x2, y2), (x3, y3));
                    let (x4, y4) = (x3 + s[5], y3);
                    let (x5, y5) = (x4 + s[6], y4 + s[7]);
                    let (x6, y6) = (x5 + s[8], y5);
                    self.curve_to((x4, y4), (x5, y5), (x6, y6));
                }
            }
            37 => {
                // flex1
                let s = std::mem::take(&mut self.stack);
                if s.len() >= 11 {
                    let (x1, y1) = (self.x + s[0], self.y + s[1]);
                    let (x2, y2) = (x1 + s[2], y1 + s[3]);
                    let (x3, y3) = (x2 + s[4], y2 + s[5]);
                    self.curve_to((x1, y1), (x2, y2), (x3, y3));
                    let (x4, y4) = (x3 + s[6], y3 + s[7]);
                    let (x5, y5) = (x4 + s[8], y4 + s[9]);
                    let dx = x5 - self.x;
                    let dy = y5 - self.y;
                    let (x6, y6) = if dx.abs() > dy.abs() { (x5 + s[10], y5) } else { (x5, y5 + s[10]) };
                    self.curve_to((x4, y4), (x5, y5), (x6, y6));
                }
            }
            0 => {}
            3 => {
                // and
                let b = self.stack.pop().unwrap_or(0.0);
                let a = self.stack.pop().unwrap_or(0.0);
                self.stack.push(if a != 0.0 && b != 0.0 { 1.0 } else { 0.0 });
            }
            4 => {
                let b = self.stack.pop().unwrap_or(0.0);
                let a = self.stack.pop().unwrap_or(0.0);
                self.stack.push(if a != 0.0 || b != 0.0 { 1.0 } else { 0.0 });
            }
            5 => {
                let a = self.stack.pop().unwrap_or(0.0);
                self.stack.push(if a == 0.0 { 1.0 } else { 0.0 });
            }
            9 => {
                let a = self.stack.pop().unwrap_or(0.0);
                self.stack.push(a.abs());
            }
            10 => {
                let b = self.stack.pop().unwrap_or(0.0);
                let a = self.stack.pop().unwrap_or(0.0);
                self.stack.push(a + b);
            }
            11 => {
                let b = self.stack.pop().unwrap_or(0.0);
                let a = self.stack.pop().unwrap_or(0.0);
                self.stack.push(a - b);
            }
            12 => {
                let b = self.stack.pop().unwrap_or(1.0);
                let a = self.stack.pop().unwrap_or(0.0);
                self.stack.push(if b != 0.0 { a / b } else { 0.0 });
            }
            14 => {
                let a = self.stack.pop().unwrap_or(0.0);
                self.stack.push(-a);
            }
            15 => {
                let b = self.stack.pop().unwrap_or(0.0);
                let a = self.stack.pop().unwrap_or(0.0);
                self.stack.push(if a == b { 1.0 } else { 0.0 });
            }
            18 => {
                self.stack.pop();
            }
            20 => {
                let idx = self.stack.pop().unwrap_or(0.0) as usize;
                let v = self.stack.pop().unwrap_or(0.0);
                if idx < 32 {
                    let _ = (idx, v);
                }
            }
            21 => {
                self.stack.push(0.0);
            }
            22 => {
                let v2 = self.stack.pop().unwrap_or(0.0);
                let v1 = self.stack.pop().unwrap_or(0.0);
                let s2 = self.stack.pop().unwrap_or(0.0);
                let s1 = self.stack.pop().unwrap_or(0.0);
                self.stack.push(if v1 <= v2 { s1 } else { s2 });
            }
            23 => self.stack.push(0.5),
            24 => {
                let b = self.stack.pop().unwrap_or(0.0);
                let a = self.stack.pop().unwrap_or(0.0);
                self.stack.push(a * b);
            }
            26 => {
                let a = self.stack.pop().unwrap_or(0.0);
                self.stack.push(a.max(0.0).sqrt());
            }
            27 => {
                if let Some(a) = self.stack.last().copied() {
                    self.stack.push(a);
                }
            }
            28 => {
                let n = self.stack.len();
                if n >= 2 {
                    self.stack.swap(n - 1, n - 2);
                }
            }
            29 => {
                let idx = self.stack.pop().unwrap_or(0.0) as i32;
                let n = self.stack.len() as i32;
                let i = if idx < 0 { n + idx } else { n - 1 - idx };
                if i >= 0 && i < n {
                    let v = self.stack[i as usize];
                    self.stack.push(v);
                }
            }
            _ => {}
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn index_roundtrip() {
        // INDEX: count=1, offSize=1, offsets=[1,4], data="abc"
        let data = [0u8, 1, 1, 1, 4, b'a', b'b', b'c'];
        let (items, end) = read_index(&data, 0).unwrap();
        assert_eq!(items.len(), 1);
        assert_eq!(&data[items[0].0..items[0].1], b"abc");
        assert_eq!(end, 8);
    }

    #[test]
    fn empty_index() {
        let data = [0u8, 0];
        let (items, end) = read_index(&data, 0).unwrap();
        assert!(items.is_empty());
        assert_eq!(end, 2);
    }
}
