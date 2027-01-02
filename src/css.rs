//! 自研 CSS 子集：词法/规则解析、选择器解析与匹配、特异性、@media 求值、
//! 长度与颜色值解析。

use crate::dom::{Doc, NodeId};

#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Color {
    pub r: u8,
    pub g: u8,
    pub b: u8,
    pub a: u8,
}

impl Color {
    pub const BLACK: Color = Color { r: 0, g: 0, b: 0, a: 255 };
    pub const WHITE: Color = Color { r: 255, g: 255, b: 255, a: 255 };
    pub fn rgba(r: u8, g: u8, b: u8, a: u8) -> Self {
        Color { r, g, b, a }
    }
}

#[derive(Clone, Copy, Debug, PartialEq)]
pub enum Length {
    Px(f32),
    Percent(f32),
    Em(f32),
    Rem(f32),
    Auto,
    Number(f32),
    /// `calc()` 的线性组合：px + 百分比 + em + rem
    Calc(CalcSum),
    /// `clamp(min, preferred, max)`：三个 CalcSum
    Clamp(CalcSum, CalcSum, CalcSum),
    /// `width: max-content` 等内在尺寸关键字
    MaxContent,
}

/// calc() 求值结果：线性组合，解析时才代入基准
#[derive(Clone, Copy, Debug, PartialEq, Default)]
pub struct CalcSum {
    pub px: f32,
    pub pct: f32,
    pub em: f32,
    pub rem: f32,
}

impl CalcSum {
    fn is_plain_px(&self) -> bool {
        self.pct == 0.0 && self.em == 0.0 && self.rem == 0.0
    }
    fn scale(&mut self, k: f32) {
        self.px *= k;
        self.pct *= k;
        self.em *= k;
        self.rem *= k;
    }
}

impl Length {
    /// 相对包含块宽度/字号解析成像素。
    pub fn resolve_px(self, base: f32, font_size: f32, root_font: f32) -> Option<f32> {
        match self {
            Length::Px(v) | Length::Number(v) => Some(v),
            Length::Percent(p) => Some(base * p / 100.0),
            Length::Em(e) => Some(font_size * e),
            Length::Rem(r) => Some(root_font * r),
            Length::Auto | Length::MaxContent => None,
            Length::Calc(c) => Some(c.px + base * c.pct / 100.0 + font_size * c.em + root_font * c.rem),
            Length::Clamp(lo, mid, hi) => {
                let r = |c: CalcSum| c.px + base * c.pct / 100.0 + font_size * c.em + root_font * c.rem;
                Some(r(mid).max(r(lo)).min(r(hi)))
            }
        }
    }
}

fn to_calc_sum(l: Length) -> CalcSum {
    match l {
        Length::Px(v) | Length::Number(v) => CalcSum { px: v, ..Default::default() },
        Length::Percent(p) => CalcSum { pct: p, ..Default::default() },
        Length::Em(e) => CalcSum { em: e, ..Default::default() },
        Length::Rem(r) => CalcSum { rem: r, ..Default::default() },
        Length::Calc(c) | Length::Clamp(c, _, _) => c,
        Length::Auto | Length::MaxContent => CalcSum::default(),
    }
}

pub fn parse_length(s: &str) -> Option<Length> {
    let s = s.trim();
    if s.eq_ignore_ascii_case("auto") {
        return Some(Length::Auto);
    }
    if s.eq_ignore_ascii_case("normal") {
        return None;
    }
    let lower = s.to_ascii_lowercase();
    if matches!(lower.as_str(), "max-content" | "min-content" | "fit-content") {
        return Some(Length::MaxContent);
    }
    if lower.starts_with("calc(") && lower.ends_with(')') {
        let inner = &s[5..s.len() - 1];
        let sum = parse_calc(inner)?;
        return Some(if sum.is_plain_px() { Length::Px(sum.px) } else { Length::Calc(sum) });
    }
    if lower.starts_with("clamp(") && lower.ends_with(')') {
        let inner = &s[6..s.len() - 1];
        let parts = split_top_level(inner, ',');
        if parts.len() == 3 {
            let a = to_calc_sum(parse_length(&parts[0])?);
            let b = to_calc_sum(parse_length(&parts[1])?);
            let c = to_calc_sum(parse_length(&parts[2])?);
            return Some(Length::Clamp(a, b, c));
        }
        return None;
    }
    for (suffix, ctor) in [
        ("px", 0u8),
        ("rem", 2),
        ("em", 1),
        ("%", 3),
        ("pt", 4),
    ] {
        if lower.ends_with(suffix) {
            let num: f32 = s[..s.len() - suffix.len()].trim().parse().ok()?;
            return Some(match ctor {
                0 => Length::Px(num),
                1 => Length::Em(num),
                2 => Length::Rem(num),
                3 => Length::Percent(num),
                _ => Length::Px(num * 96.0 / 72.0),
            });
        }
    }
    // 无单位：只接受 0，其余当 px 处理（宽松模式）
    let num: f32 = s.parse().ok()?;
    Some(Length::Px(num))
}

pub fn parse_color(s: &str) -> Option<Color> {
    let s = s.trim().to_ascii_lowercase();
    if let Some(inner) = s.strip_prefix("color-mix(").and_then(|x| x.strip_suffix(')')) {
        // color-mix(in oklab, <color> <pct>%, transparent|<color> <pct>%)
        let mut parts: Vec<String> = Vec::new();
        let mut depth = 0i32;
        let mut cur = String::new();
        for ch in inner.chars() {
            match ch {
                '(' => { depth += 1; cur.push(ch); }
                ')' => { depth -= 1; cur.push(ch); }
                ',' if depth == 0 => { parts.push(cur.trim().to_string()); cur.clear(); }
                _ => cur.push(ch),
            }
        }
        parts.push(cur.trim().to_string());
        if parts.len() >= 3 {
            let parse_part = |p: &str| -> Option<(Color, f32)> {
                let toks: Vec<&str> = p.split_whitespace().collect();
                if toks.is_empty() { return None; }
                let mut pct = 50.0f32;
                let mut color_toks: Vec<&str> = Vec::new();
                for t in toks {
                    if let Some(v) = t.strip_suffix('%').and_then(|x| x.parse::<f32>().ok()) {
                        pct = v;
                    } else {
                        color_toks.push(t);
                    }
                }
                if color_toks.is_empty() {
                    if p.replace(' ', "") == "transparent" { return Some((Color::rgba(0, 0, 0, 0), pct)); }
                    return None;
                }
                let c = parse_color(&color_toks.join(" ")).unwrap_or(Color::rgba(0, 0, 0, 0));
                Some((c, pct))
            };
            let (c1, p1) = parse_part(&parts[1])?;
            let (c2, p2) = parse_part(&parts[2])?;
            let total = (p1 + p2).max(0.001);
            let w1 = p1 / total;
            let w2 = p2 / total;
            let a1 = c1.a as f32 / 255.0 * w1;
            let a2 = c2.a as f32 / 255.0 * w2;
            let a = a1 + a2;
            if a <= 0.0001 { return Some(Color::rgba(0, 0, 0, 0)); }
            let mix = |x: u8, y: u8| ((x as f32 * a1 + y as f32 * a2) / a).round().clamp(0.0, 255.0) as u8;
            return Some(Color::rgba(mix(c1.r, c2.r), mix(c1.g, c2.g), mix(c1.b, c2.b), (a * 255.0).round() as u8));
        }
        return None;
    }
    if let Some(hex) = s.strip_prefix('#') {
        let h: Vec<char> = hex.chars().collect();
        let d = |c: char| c.to_digit(16).map(|v| v as u8);
        return match h.len() {
            3 => Some(Color::rgba(d(h[0])? * 17, d(h[1])? * 17, d(h[2])? * 17, 255)),
            4 => Some(Color::rgba(d(h[0])? * 17, d(h[1])? * 17, d(h[2])? * 17, d(h[3])? * 17)),
            6 => Some(Color::rgba(
                d(h[0])? * 16 + d(h[1])?,
                d(h[2])? * 16 + d(h[3])?,
                d(h[4])? * 16 + d(h[5])?,
                255,
            )),
            8 => Some(Color::rgba(
                d(h[0])? * 16 + d(h[1])?,
                d(h[2])? * 16 + d(h[3])?,
                d(h[4])? * 16 + d(h[5])?,
                d(h[6])? * 16 + d(h[7])?,
            )),
            _ => None,
        };
    }
    if let Some(inner) = s.strip_prefix("rgb(").or_else(|| s.strip_prefix("rgba(")) {
        let inner = inner.trim_end_matches(')');
        let parts: Vec<&str> = inner.split(',').map(|p| p.trim()).collect();
        if parts.len() >= 3 {
            let r = parts[0].parse::<f32>().ok()?;
            let g = parts[1].parse::<f32>().ok()?;
            let b = parts[2].parse::<f32>().ok()?;
            let a = if parts.len() > 3 {
                let v = parts[3].trim_end_matches('%');
                let alpha: f32 = v.parse().ok()?;
                if parts[3].contains('%') { (alpha * 2.55) as u8 } else { (alpha * 255.0) as u8 }
            } else {
                255
            };
            return Some(Color::rgba(r as u8, g as u8, b as u8, a));
        }
        return None;
    }
    named_color(&s)
}

fn named_color(name: &str) -> Option<Color> {
    let (r, g, b) = match name {
        "black" => (0, 0, 0),
        "white" => (255, 255, 255),
        "red" => (255, 0, 0),
        "green" => (0, 128, 0),
        "blue" => (0, 0, 255),
        "yellow" => (255, 255, 0),
        "gray" | "grey" => (128, 128, 128),
        "silver" => (192, 192, 192),
        "maroon" => (128, 0, 0),
        "olive" => (128, 128, 0),
        "lime" => (0, 255, 0),
        "aqua" | "cyan" => (0, 255, 255),
        "teal" => (0, 128, 128),
        "navy" => (0, 0, 128),
        "fuchsia" | "magenta" => (255, 0, 255),
        "purple" => (128, 0, 128),
        "orange" => (255, 165, 0),
        "brown" => (165, 42, 42),
        "pink" => (255, 192, 203),
        "gold" => (255, 215, 0),
        "darkgray" | "darkgrey" => (169, 169, 169),
        "lightgray" | "lightgrey" => (211, 211, 211),
        "dimgray" | "dimgrey" => (105, 105, 105),
        "whitesmoke" => (245, 245, 245),
        "ghostwhite" => (248, 248, 255),
        "ivory" => (255, 255, 240),
        "beige" => (245, 245, 220),
        "crimson" => (220, 20, 60),
        "tomato" => (255, 99, 71),
        "coral" => (255, 127, 80),
        "salmon" => (250, 128, 114),
        "crimsonred" => (220, 20, 60),
        "steelblue" => (70, 130, 180),
        "royalblue" => (65, 105, 225),
        "dodgerblue" => (30, 144, 255),
        "skyblue" => (135, 206, 235),
        "lightblue" => (173, 216, 230),
        "slategray" | "slategrey" => (112, 128, 144),
        "transparent" => return Some(Color::rgba(0, 0, 0, 0)),
        _ => return None,
    };
    Some(Color::rgba(r, g, b, 255))
}

#[derive(Clone, Debug)]
pub struct Declaration {
    pub name: String,
    pub raw: String,
    pub important: bool,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Combinator {
    Descendant,
    Child,
    Adjacent,
    Sibling,
}

/// 伪元素（§ 选择器）
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum PseudoKind {
    Before,
    After,
}

#[derive(Clone, Debug, Default)]
pub struct CompoundSelector {
    pub tag: Option<String>,
    pub id: Option<String>,
    pub classes: Vec<String>,
    pub attrs: Vec<(String, Option<String>)>,
    pub pseudos: Vec<String>,
    pub pseudo: Option<PseudoKind>,
    /// P5：`::part(name)` —— 影子树里带 part 标记的元素（同一复合选择器里其余条件匹配宿主）
    pub part: Option<String>,
    /// P5：`::slotted(sel)` —— 分配给父 `<slot>` 的 light DOM 节点（父槽位需匹配其余条件）
    pub slotted: Option<Box<CompoundSelector>>,
}

#[derive(Clone, Debug)]
pub struct Selector {
    pub parts: Vec<CompoundSelector>,
    pub combinators: Vec<Combinator>,
    pub specificity: (u32, u32, u32),
}

thread_local! {
    /// 当前帧被鼠标悬停的元素（`:hover` 匹配用）
    static HOVERED: std::cell::RefCell<Vec<NodeId>> = const { std::cell::RefCell::new(Vec::new()) };
    /// 当前帧焦点元素（`:focus` 匹配用）
    static FOCUSED: std::cell::RefCell<Option<NodeId>> = const { std::cell::RefCell::new(None) };
}

pub fn set_hovered(v: Vec<NodeId>) {
    HOVERED.with(|h| *h.borrow_mut() = v);
}

pub fn set_focused(v: Option<NodeId>) {
    FOCUSED.with(|f| *f.borrow_mut() = v);
}

pub fn is_hovered(el: NodeId) -> bool {
    HOVERED.with(|h| h.borrow().contains(&el))
}

pub fn is_focused(el: NodeId) -> bool {
    FOCUSED.with(|f| *f.borrow() == Some(el))
}

impl Selector {
    /// 普通样式匹配：带伪元素的规则不参与（伪元素另有物化流程）。
    pub fn matches(&self, doc: &Doc, el: NodeId) -> bool {
        if self.parts.iter().any(|p| p.pseudo.is_some()) {
            return false;
        }
        self.matches_inner(doc, el)
    }

    /// 忽略伪元素标记的匹配，用于 `materialize_pseudo`。
    pub fn matches_base(&self, doc: &Doc, el: NodeId) -> bool {
        self.matches_inner(doc, el)
    }

    fn matches_inner(&self, doc: &Doc, el: NodeId) -> bool {
        if self.parts.is_empty() || !doc.is_element(el) {
            return false;
        }
        let last = self.parts.len() - 1;
        if !compound_matches(doc, el, &self.parts[last]) {
            return false;
        }
        let mut idx = last as i32 - 1;
        let mut current = el;
        while idx >= 0 {
            let comb = self.combinators[idx as usize];
            match comb {
                Combinator::Descendant => {
                    let mut found = None;
                    let mut p = doc.nodes[current].parent;
                    while let Some(pid) = p {
                        if compound_matches(doc, pid, &self.parts[idx as usize]) {
                            found = Some(pid);
                            break;
                        }
                        p = doc.nodes[pid].parent;
                    }
                    match found {
                        Some(f) => current = f,
                        None => return false,
                    }
                }
                Combinator::Child => {
                    let Some(pid) = doc.nodes[current].parent else { return false };
                    if !compound_matches(doc, pid, &self.parts[idx as usize]) {
                        return false;
                    }
                    current = pid;
                }
                Combinator::Adjacent | Combinator::Sibling => {
                    let Some(pid) = doc.nodes[current].parent else { return false };
                    let sibs = &doc.nodes[pid].children;
                    let pos = match sibs.iter().position(|&c| c == current) {
                        Some(p) => p,
                        None => return false,
                    };
                    let mut found = None;
                    let mut k = pos;
                    while k > 0 {
                        k -= 1;
                        if !doc.is_element(sibs[k]) {
                            continue;
                        }
                        if compound_matches(doc, sibs[k], &self.parts[idx as usize]) {
                            found = Some(sibs[k]);
                            break;
                        }
                        if comb == Combinator::Adjacent {
                            break;
                        }
                    }
                    match found {
                        Some(f) => current = f,
                        None => return false,
                    }
                }
            }
            idx -= 1;
        }
        true
    }
}

/// part 属性按空白分词后是否包含 name
pub fn has_part_token(doc: &Doc, el: NodeId, name: &str) -> bool {
    doc.attr(el, "part").map(|v| v.split_whitespace().any(|t| t == name)).unwrap_or(false)
}

/// P5：::slotted(inner) —— el 的父节点必须是 <slot> 且匹配选择器的其余部分，el 自身匹配 inner
fn slotted_matches(doc: &Doc, el: NodeId, c: &CompoundSelector) -> bool {
    let Some(inner) = &c.slotted else { return true };
    let Some(parent) = doc.parent(el) else { return false };
    if doc.tag(parent) != Some("slot") {
        return false;
    }
    // 父槽位匹配去掉 ::slotted 后的复合选择器（空选择器 = 任意 slot）
    let mut base = c.clone();
    base.slotted = None;
    if !compound_matches(doc, parent, &base) {
        return false;
    }
    compound_matches(doc, el, inner)
}

fn compound_matches(doc: &Doc, el: NodeId, c: &CompoundSelector) -> bool {
    if c.slotted.is_some() {
        return slotted_matches(doc, el, c);
    }
    if let Some(part) = &c.part {
        if !has_part_token(doc, el, part) {
            return false;
        }
        // 复合选择器里若还写了宿主条件（tag/id/class/attr/pseudo），要对影子宿主成立
        let has_host_cond = c.tag.is_some() || c.id.is_some() || !c.classes.is_empty() || !c.attrs.is_empty() || !c.pseudos.is_empty();
        if !has_host_cond {
            return true;
        }
        let mut cur = doc.parent(el);
        let mut depth = 0;
        while let Some(p) = cur {
            if doc.attr(p, "data-prism-shadow-host").is_some() {
                let mut hostc = c.clone();
                hostc.part = None;
                return compound_matches(doc, p, &hostc);
            }
            cur = doc.parent(p);
            depth += 1;
            if depth > 64 { break; }
        }
        return false;
    }
    if let Some(tag) = &c.tag {
        if doc.tag(el) != Some(tag.as_str()) {
            return false;
        }
    }
    if let Some(id) = &c.id {
        if doc.attr(el, "id") != Some(id.as_str()) {
            return false;
        }
    }
    for cls in &c.classes {
        if !doc.has_class(el, cls) {
            return false;
        }
    }
    for (name, val) in &c.attrs {
        match doc.attr(el, name) {
            None => return false,
            Some(v) => {
                if let Some(expected) = val {
                    if !v.eq_ignore_ascii_case(expected) {
                        return false;
                    }
                }
            }
        }
    }
    for p in &c.pseudos {
        let ok = match p.as_str() {
            "first-child" => doc.element_index(el) == 0,
            "last-child" => {
                let Some(par) = doc.nodes[el].parent else { return false };
                doc.children(par).iter().filter(|&&c| doc.is_element(c)).last() == Some(&el)
            }
            "root" => doc.tag(el) == Some("html"),
            "link" => doc.tag(el) == Some("a") && doc.attr(el, "href").is_some(),
            _ if p.starts_with("nth-child(") => {
                let inner = p.trim_start_matches("nth-child(").trim_end_matches(')').trim();
                match inner.parse::<usize>() {
                    Ok(n) => doc.element_index(el) + 1 == n,
                    Err(_) => false,
                }
            }
            "hover" => is_hovered(el),
            "focus" => is_focused(el),
            "active" => is_hovered(el),
            _ => false,
        };
        if !ok {
            return false;
        }
    }
    true
}

pub fn parse_selector_list(text: &str) -> Vec<Selector> {
    split_top_level(text, ',')
        .into_iter()
        .filter_map(|part| parse_selector(part.trim()))
        .collect()
}

pub fn parse_selector(text: &str) -> Option<Selector> {
    let mut comps: Vec<String> = Vec::new();
    let mut combs: Vec<Combinator> = Vec::new();
    let mut cur = String::new();
    let mut last_was_compound = false;
    let mut pending: Option<Combinator> = None;
    let chars: Vec<char> = text.chars().collect();
    let mut i = 0;
    while i < chars.len() {
        let c = chars[i];
        match c {
            '>' | '+' | '~' => {
                if !cur.is_empty() {
                    comps.push(std::mem::take(&mut cur));
                    last_was_compound = true;
                }
                pending = Some(match c {
                    '>' => Combinator::Child,
                    '+' => Combinator::Adjacent,
                    _ => Combinator::Sibling,
                });
                i += 1;
            }
            c if c.is_whitespace() => {
                if !cur.is_empty() {
                    comps.push(std::mem::take(&mut cur));
                    last_was_compound = true;
                }
                i += 1;
            }
            _ => {
                if cur.is_empty() && last_was_compound && !comps.is_empty() {
                    combs.push(pending.take().unwrap_or(Combinator::Descendant));
                    last_was_compound = false;
                }
                cur.push(c);
                i += 1;
            }
        }
    }
    if !cur.is_empty() {
        comps.push(cur);
    }
    if comps.is_empty() {
        return None;
    }
    let mut parts = Vec::new();
    let mut spec = (0u32, 0u32, 0u32);
    for c in &comps {
        let (compound, s) = parse_compound(c);
        spec.0 += s.0;
        spec.1 += s.1;
        spec.2 += s.2;
        parts.push(compound);
    }
    Some(Selector { parts, combinators: combs, specificity: spec })
}

fn parse_compound(text: &str) -> (CompoundSelector, (u32, u32, u32)) {
    let mut c = CompoundSelector::default();
    let mut spec = (0u32, 0u32, 0u32);
    let chars: Vec<char> = text.chars().collect();
    let mut i = 0;
    while i < chars.len() {
        match chars[i] {
            '*' => {
                i += 1;
            }
            '.' => {
                i += 1;
                let ident = read_ident(&chars, &mut i);
                if !ident.is_empty() {
                    c.classes.push(ident);
                    spec.1 += 1;
                }
            }
            '#' => {
                i += 1;
                let ident = read_ident(&chars, &mut i);
                if !ident.is_empty() {
                    c.id = Some(ident);
                    spec.0 += 1;
                }
            }
            '[' => {
                i += 1;
                let mut buf = String::new();
                while i < chars.len() && chars[i] != ']' {
                    buf.push(chars[i]);
                    i += 1;
                }
                i += 1;
                let (name, val) = match buf.find('=') {
                    Some(p) => (
                        buf[..p].trim().trim_end_matches('$').trim().to_string(),
                        Some(buf[p + 1..].trim().trim_matches(|ch| ch == '"' || ch == '\'').to_string()),
                    ),
                    None => (buf.trim().to_string(), None),
                };
                if !name.is_empty() {
                    c.attrs.push((name.to_ascii_lowercase(), val));
                    spec.1 += 1;
                }
            }
            ':' => {
                let mut count = 1;
                i += 1;
                if i < chars.len() && chars[i] == ':' {
                    count = 2;
                    i += 1;
                }
                let ident = read_ident(&chars, &mut i);
                let mut full = ident;
                if i < chars.len() && chars[i] == '(' {
                    let mut depth = 0;
                    while i < chars.len() {
                        let ch = chars[i];
                        full.push(ch);
                        i += 1;
                        if ch == '(' {
                            depth += 1;
                        } else if ch == ')' {
                            depth -= 1;
                            if depth == 0 {
                                break;
                            }
                        }
                    }
                }
                if !full.is_empty() {
                    let lower = full.to_ascii_lowercase();
                    if count == 2 && lower.starts_with("part(") && lower.ends_with(')') {
                        let name = full[5..full.len() - 1].trim().to_string();
                        if !name.is_empty() {
                            c.part = Some(name);
                            spec.1 += 1;
                        }
                    } else if count == 2 && lower.starts_with("slotted(") && lower.ends_with(')') {
                        let inner = full[8..full.len() - 1].trim();
                        let (inner_c, _) = parse_compound(inner);
                        c.slotted = Some(Box::new(inner_c));
                        spec.1 += 1;
                    } else if lower == "before" || lower == "after" {
                        c.pseudo = Some(if lower == "before" {
                            PseudoKind::Before
                        } else {
                            PseudoKind::After
                        });
                        spec.2 += 1;
                    } else {
                        if count == 1 {
                            spec.1 += 1;
                        }
                        c.pseudos.push(full);
                    }
                }
            }
            _ => {
                let ident = read_ident(&chars, &mut i);
                if !ident.is_empty() {
                    c.tag = Some(ident.to_ascii_lowercase());
                    spec.2 += 1;
                } else {
                    i += 1;
                }
            }
        }
    }
    (c, spec)
}

fn read_ident(chars: &[char], i: &mut usize) -> String {
    let mut s = String::new();
    while *i < chars.len() {
        let c = chars[*i];
        if c == '\\' {
            // CSS escape: Tailwind encodes `:`, `/`, `[`, `]`, `.`, `%` and
            // other punctuation in generated class selectors as `\\<char>`.
            *i += 1;
            if *i >= chars.len() {
                break;
            }
            if chars[*i].is_ascii_hexdigit() {
                let mut val = 0u32;
                let mut n = 0;
                while n < 6 && *i < chars.len() && chars[*i].is_ascii_hexdigit() {
                    val = val * 16 + chars[*i].to_digit(16).unwrap_or(0);
                    *i += 1;
                    n += 1;
                }
                if *i < chars.len() && chars[*i].is_whitespace() {
                    *i += 1;
                }
                if let Some(ch) = char::from_u32(val) {
                    s.push(ch);
                }
            } else {
                s.push(chars[*i]);
                *i += 1;
            }
        } else if c.is_alphanumeric() || c == '-' || c == '_' || (c as u32) > 127 {
            s.push(c);
            *i += 1;
        } else {
            break;
        }
    }
    s
}

fn split_top_level(text: &str, sep: char) -> Vec<String> {
    let mut out = Vec::new();
    let mut cur = String::new();
    let mut depth = 0;
    let mut quote: Option<char> = None;
    for c in text.chars() {
        if let Some(q) = quote {
            cur.push(c);
            if c == q {
                quote = None;
            }
            continue;
        }
        match c {
            '"' | '\'' => {
                quote = Some(c);
                cur.push(c);
            }
            '(' | '[' => {
                depth += 1;
                cur.push(c);
            }
            ')' | ']' => {
                depth -= 1;
                cur.push(c);
            }
            c if c == sep && depth <= 0 => {
                out.push(std::mem::take(&mut cur));
            }
            _ => cur.push(c),
        }
    }
    if !cur.trim().is_empty() {
        out.push(cur);
    }
    out
}

#[derive(Clone, Debug)]
pub struct Rule {
    pub selectors: Vec<Selector>,
    pub decls: Vec<Declaration>,
    pub media: Option<String>,
    pub order: usize,
    /// 选择器里带 :hover / :active（悬停增量重算只跑这些规则）
    pub has_hover: bool,
    /// true = 浏览器默认样式表（author 规则即使特异性低也应覆盖它）
    pub is_ua: bool,
}

#[derive(Clone, Debug)]
pub struct Keyframe {
    /// 0.0 ~ 1.0
    pub offset: f32,
    pub decls: Vec<Declaration>,
}

#[derive(Clone, Debug)]
pub struct Keyframes {
    pub name: String,
    pub frames: Vec<Keyframe>,
    pub media: Option<String>,
    pub order: usize,
}

#[derive(Clone, Debug)]
pub struct FontFace {
    pub family: String,
    pub src: String,
    pub weight: u32,
    pub style: String,
    pub media: Option<String>,
}

#[derive(Clone, Debug, Default)]
pub struct Stylesheet {
    pub rules: Vec<Rule>,
    pub keyframes: Vec<Keyframes>,
    pub fonts: Vec<FontFace>,
}

impl Stylesheet {
    pub fn parse(text: &str) -> Stylesheet {
        let mut sheet = Stylesheet::default();
        parse_into(text, None, &mut sheet, &mut 0);
        for (i, r) in sheet.rules.iter_mut().enumerate() {
            r.order = i;
        }
        sheet
    }

    /// Parse the user-agent stylesheet and mark its rules as UA-origin.
    pub fn parse_ua(text: &str) -> Stylesheet {
        let mut sheet = Self::parse(text);
        for r in &mut sheet.rules {
            r.is_ua = true;
        }
        sheet
    }

    /// 追加另一份样式表（`<link rel=stylesheet>`），保持层叠顺序。
    pub fn extend(&mut self, other: &Stylesheet) {
        for r in &other.rules {
            let mut r = r.clone();
            r.order = self.rules.len();
            self.rules.push(r);
        }
        for k in &other.keyframes {
            let mut k = k.clone();
            k.order = self.keyframes.len();
            self.keyframes.push(k);
        }
        self.fonts.extend(other.fonts.iter().cloned());
    }

    /// 按名字找一组关键帧（同名后定义者优先）。
    pub fn keyframes_for(&self, name: &str) -> Option<&Keyframes> {
        self.keyframes
            .iter()
            .rev()
            .find(|k| k.name.eq_ignore_ascii_case(name))
    }
}

fn parse_into(text: &str, media: Option<&str>, sheet: &mut Stylesheet, counter: &mut usize) {
    let chars: Vec<char> = text.chars().collect();
    let mut i = 0;
    loop {
        while i < chars.len() && (chars[i].is_whitespace() || chars[i] == '\u{feff}') {
            i += 1;
        }
        if i >= chars.len() {
            return;
        }
        // 注释
        if i + 1 < chars.len() && chars[i] == '/' && chars[i + 1] == '*' {
            i += 2;
            while i + 1 < chars.len() && !(chars[i] == '*' && chars[i + 1] == '/') {
                i += 1;
            }
            i = (i + 2).min(chars.len());
            continue;
        }
        if chars[i] == '@' {
            let start = i;
            while i < chars.len() && chars[i] != '{' && chars[i] != ';' {
                i += 1;
            }
            let prelude: String = chars[start..i].iter().collect();
            if i < chars.len() && chars[i] == '{' {
                let block = take_block(&chars, &mut i);
                let lower = prelude.to_ascii_lowercase();
                if lower.starts_with("@media") {
                    let cond = prelude[6..].trim().to_string();
                    let merged = match media {
                        Some(m) => format!("{m} and {cond}"),
                        None => cond,
                    };
                    parse_into(&block, Some(&merged), sheet, counter);
                } else if lower.starts_with("@supports") {
                    // 只展开正向 @supports；`@supports not (...)` 是给不支持该特性的浏览器兜底，
                    // 引擎自己支持这些特性时不能套用兜底规则（例如 -webkit-text-stroke 的实心字回退）。
                    let cond = prelude.trim().strip_prefix("@supports").unwrap_or("").trim();
                    if !cond.starts_with("not ") {
                        parse_into(&block, media, sheet, counter);
                    }
                } else if lower.starts_with("@layer") {
                    // CSS cascade layers: flatten in source order. Tailwind v4 wraps
                    // its base/theme/utilities rules in @layer blocks; ignoring
                    // those blocks left the entire stylesheet unapplied.
                    parse_into(&block, media, sheet, counter);
                } else if lower.starts_with("@keyframes") || lower.starts_with("@-webkit-keyframes") {
                    let name = prelude
                        .split_whitespace()
                        .last()
                        .unwrap_or("")
                        .trim()
                        .trim_matches(|c| c == '"' || c == '\'')
                        .to_string();
                    if !name.is_empty() {
                        let frames = parse_keyframe_block(&block);
                        if !frames.is_empty() {
                            let order = sheet.keyframes.len();
                            sheet.keyframes.push(Keyframes {
                                name,
                                frames,
                                media: media.map(|m| m.to_string()),
                                order,
                            });
                        }
                    }
                } else if lower.starts_with("@font-face") {
                    let decls = parse_declarations(&block);
                    let mut family = String::new();
                    let mut src = String::new();
                    let mut weight = 400u32;
                    let mut fstyle = "normal".to_string();
                    for d in decls {
                        match d.name.as_str() {
                            "font-family" => {
                                family = d
                                    .raw
                                    .trim()
                                    .trim_matches(|c| c == '"' || c == '\'' || c == ' ')
                                    .to_string();
                            }
                            "src" => {
                                if let Some(p) = d.raw.find("url(") {
                                    let rest = &d.raw[p + 4..];
                                    let end = rest.find(')').unwrap_or(rest.len());
                                    let mut u = rest[..end].trim().to_string();
                                    u = u.trim_matches(|c| c == '"' || c == '\'').to_string();
                                    if !u.is_empty() {
                                        src = u;
                                    }
                                }
                            }
                            "font-weight" => {
                                let v = d.raw.trim().to_ascii_lowercase();
                                weight = if v == "bold" { 700 } else { v.parse().unwrap_or(400) };
                            }
                            "font-style" => fstyle = d.raw.trim().to_ascii_lowercase(),
                            _ => {}
                        }
                    }
                    if !family.is_empty() && !src.is_empty() {
                        sheet.fonts.push(FontFace {
                            family,
                            src,
                            weight,
                            style: fstyle,
                            media: media.map(|m| m.to_string()),
                        });
                    }
                }
                // @import 等其余 at-rule 忽略
            } else {
                i += 1;
            }
            continue;
        }
        // 普通规则
        let start = i;
        while i < chars.len() && chars[i] != '{' {
            if chars[i] == '/' && i + 1 < chars.len() && chars[i + 1] == '*' {
                i += 2;
                while i + 1 < chars.len() && !(chars[i] == '*' && chars[i + 1] == '/') {
                    i += 1;
                }
                i = (i + 2).min(chars.len());
                continue;
            }
            i += 1;
        }
        if i >= chars.len() {
            return;
        }
        let sel_text: String = chars[start..i].iter().collect();
        let block = take_block(&chars, &mut i);
        let selectors = parse_selector_list(&sel_text);
        if selectors.is_empty() {
            continue;
        }
        let decls = parse_declarations(&block);
        if decls.is_empty() {
            continue;
        }
        let has_hover = selectors.iter().any(|s| {
            s.parts.iter().any(|p| p.pseudos.iter().any(|ps| ps == "hover" || ps == "active"))
        });
        sheet.rules.push(Rule {
            selectors,
            decls,
            media: media.map(|m| m.to_string()),
            order: *counter,
            has_hover,
            is_ua: false,
        });
        *counter += 1;
    }
}

fn take_block(chars: &[char], i: &mut usize) -> String {
    // chars[*i] == '{'
    let mut depth = 0;
    let mut out = String::new();
    let mut quote: Option<char> = None;
    while *i < chars.len() {
        let c = chars[*i];
        *i += 1;
        if let Some(q) = quote {
            out.push(c);
            if c == q {
                quote = None;
            }
            continue;
        }
        match c {
            '"' | '\'' => {
                quote = Some(c);
                out.push(c);
            }
            '{' => {
                depth += 1;
                if depth > 1 {
                    out.push(c);
                }
            }
            '}' => {
                depth -= 1;
                if depth == 0 {
                    break;
                }
                out.push(c);
            }
            _ => out.push(c),
        }
    }
    out
}

pub fn parse_declarations(block: &str) -> Vec<Declaration> {
    let mut out = Vec::new();
    for piece in split_top_level(block, ';') {
        let Some(colon) = piece.find(':') else { continue };
        let raw_name = piece[..colon].trim();
        // 自定义属性（--x）区分大小写，其余一律小写
        let name = if raw_name.starts_with("--") {
            raw_name.to_string()
        } else {
            raw_name.to_ascii_lowercase()
        };
        if name.is_empty() {
            continue;
        }
        let mut raw = piece[colon + 1..].trim().to_string();
        let mut important = false;
        let lower = raw.to_ascii_lowercase();
        if let Some(pos) = lower.rfind("!important") {
            important = true;
            raw = raw[..pos].trim().to_string();
        }
        out.push(Declaration { name, raw, important });
    }
    out
}

/// 求值 @media 条件：只关心宽度相关的 feature 和 print。
pub fn media_matches(cond: &str, viewport_width: f32) -> bool {
    media_matches_inner(cond, viewport_width, None)
}

/// 同时考虑视口宽高（`<picture><source media="(min-height: 776px)">` 会用到高度条件）
pub fn media_matches_viewport(cond: &str, viewport_width: f32, viewport_height: f32) -> bool {
    media_matches_inner(cond, viewport_width, Some(viewport_height))
}

fn media_matches_inner(cond: &str, viewport_width: f32, viewport_height: Option<f32>) -> bool {
    // 逗号分隔的媒体查询是「或」关系
    let parts = split_top_level(cond, ',');
    if parts.len() > 1 {
        return parts.iter().any(|p| media_matches_inner(p, viewport_width, viewport_height));
    }
    let c = cond.to_ascii_lowercase();
    if c.trim().is_empty() {
        return true;
    }
    if c.contains("print") && !c.contains("screen") {
        return false;
    }
    let mut ok = true;
    let mut rest = c.as_str();
    while let Some(pos) = rest.find('(') {
        let after = &rest[pos + 1..];
        let Some(end) = after.find(')') else { break };
        let feature = after[..end].trim();
        if let Some((name, value)) = feature.split_once(':') {
            let name = name.trim();
            let raw = value.trim();
            let r = raw.trim();
            // P3：偏好/设备媒体特性（Prism 为浅色、允许动画、桌面指针模型）
            let handled = match name {
                "prefers-color-scheme" => { ok &= r == "light"; true }
                "prefers-reduced-motion" => { ok &= r == "no-preference"; true }
                "prefers-contrast" => { ok &= r == "no-preference"; true }
                "hover" => { ok &= r == "hover"; true }
                "any-hover" => { ok &= r == "hover"; true }
                "pointer" | "any-pointer" => { ok &= r == "fine"; true }
                "orientation" => {
                    let landscape = match viewport_height {
                        Some(vh) if vh > 0.0 => viewport_width >= vh,
                        _ => true,
                    };
                    ok &= (r == "landscape" && landscape) || (r == "portrait" && !landscape);
                    true
                }
                "color-gamut" => { ok &= r == "srgb"; true }
                "scripting" => { ok &= r == "enabled"; true }
                "display-mode" => { ok &= r == "browser"; true }
                _ => false,
            };
            if handled {
                rest = &after[end + 1..];
                continue;
            }
            let val: f32 = if let Some(v) = r.strip_suffix("px") {
                v.trim().parse().unwrap_or(f32::NAN)
            } else if let Some(v) = r.strip_suffix("rem").or_else(|| r.strip_suffix("em")) {
                v.trim().parse::<f32>().map(|x| x * 16.0).unwrap_or(f32::NAN)
            } else {
                r.parse().unwrap_or(f32::NAN)
            };
            if !val.is_nan() {
                match name {
                    "max-width" => ok &= viewport_width <= val,
                    "min-width" => ok &= viewport_width >= val,
                    "max-device-width" => ok &= viewport_width <= val,
                    "min-device-width" => ok &= viewport_width >= val,
                    "max-height" => {
                        if let Some(vh) = viewport_height {
                            ok &= vh <= val;
                        }
                    }
                    "min-height" => {
                        if let Some(vh) = viewport_height {
                            ok &= vh >= val;
                        }
                    }
                    _ => {}
                }
            }
        }
        rest = &after[end + 1..];
    }
    ok
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::html;

    #[test]
    fn selectors_and_specificity() {
        let s = parse_selector("div.foo#bar > p").unwrap();
        assert_eq!(s.parts.len(), 2);
        assert_eq!(s.combinators, vec![Combinator::Child]);
        assert_eq!(s.specificity, (1, 1, 2));
        let d = parse_selector("div p span").unwrap();
        assert_eq!(d.combinators, vec![Combinator::Descendant, Combinator::Descendant]);
    }

    #[test]
    fn matching() {
        let doc = html::parse("<div class='a'><p id='x'>hi</p></div>");
        let p = doc.find_tag("p").unwrap();
        assert!(parse_selector("div.a p").unwrap().matches(&doc, p));
        assert!(parse_selector("#x").unwrap().matches(&doc, p));
        assert!(!parse_selector("div > span").unwrap().matches(&doc, p));
        assert!(parse_selector("div > p:first-child").unwrap().matches(&doc, p));
    }

    #[test]
    fn color_and_length() {
        assert_eq!(parse_color("#fff").unwrap(), Color::rgba(255, 255, 255, 255));
        assert_eq!(parse_color("rgb(1,2,3)").unwrap(), Color::rgba(1, 2, 3, 255));
        assert_eq!(parse_length("12px"), Some(Length::Px(12.0)));
        assert_eq!(parse_length("50%"), Some(Length::Percent(50.0)));
    }

    #[test]
    fn pseudo_element_materialized() {
        let mut doc = html::parse("<body><p class='tag' data-badge='3'>hi</p></body>");
        let sheet = Stylesheet::parse(
            ".tag::before { content: '\\2192 '; color: red } .tag::after { content: attr(data-badge) }",
        );
        materialize_pseudo(&mut doc, &[sheet], 1024.0);
        let p = doc.find_tag("p").unwrap();
        let kids = doc.children(p).to_vec();
        assert_eq!(kids.len(), 3, "before + 文本 + after");
        assert_eq!(doc.tag(kids[0]), Some("prism-before"));
        assert_eq!(doc.text(kids[1]), Some("hi"));
        assert_eq!(doc.tag(kids[2]), Some("prism-after"));
        let before_text = doc.children(kids[0])[0];
        // `\2192 ` 的尾随空格是 CSS 转义的终止符，会被吃掉
        assert_eq!(doc.text(before_text), Some("\u{2192}"));
        let after_text = doc.children(kids[2])[0];
        assert_eq!(doc.text(after_text), Some("3"));
        // 伪元素规则不能参与普通元素样式
        let style = crate::style::compute(&doc, p, None, &[Stylesheet::parse(".tag::before{color:blue}")], 1024.0, 768.0, 16.0);
        assert_ne!(style.color, Color::rgba(0, 0, 255, 255));
    }

    #[test]
    fn media_query_or_list() {
        assert!(media_matches("(max-width: 500px), (min-width: 900px)", 1000.0));
        assert!(!media_matches("(max-width: 500px), (min-width: 2000px)", 1000.0));
        assert!(media_matches("(max-width: 500px) and (min-width: 100px)", 300.0));
    }

    #[test]
    fn keyframes_parsed() {
        let sheet = Stylesheet::parse(
            "@keyframes fade { from { opacity: 0 } 50% { opacity: 0.5 } to { opacity: 1 } }",
        );
        let k = sheet.keyframes_for("fade").unwrap();
        assert_eq!(k.frames.len(), 3);
        assert_eq!(k.frames[0].offset, 0.0);
        assert_eq!(k.frames[1].offset, 0.5);
        assert_eq!(k.frames[2].offset, 1.0);
    }

    #[test]
    fn font_face_collected() {
        let sheet = Stylesheet::parse(
            "@font-face { font-family: 'Mono X'; src: url(x.woff2) format('woff2'); font-weight: bold }",
        );
        assert_eq!(sheet.fonts.len(), 1);
        assert_eq!(sheet.fonts[0].family, "Mono X");
        assert_eq!(sheet.fonts[0].src, "x.woff2");
        assert_eq!(sheet.fonts[0].weight, 700);
    }

    #[test]
    fn p3_media_preferences() {
        assert!(media_matches("(prefers-color-scheme: light)", 1280.0));
        assert!(!media_matches("(prefers-color-scheme: dark)", 1280.0));
        assert!(media_matches("(prefers-reduced-motion: no-preference)", 1280.0));
        assert!(!media_matches("(prefers-reduced-motion: reduce)", 1280.0));
        assert!(media_matches("(hover: hover) and (pointer: fine)", 1280.0));
        assert!(media_matches_viewport("(orientation: landscape)", 1280.0, 900.0));
        assert!(!media_matches_viewport("(orientation: portrait)", 1280.0, 900.0));
        assert!(media_matches_viewport("(orientation: portrait)", 390.0, 844.0));
        assert!(media_matches("(prefers-color-scheme: dark), (min-width: 1000px)", 1280.0));
        assert!(media_matches("(min-width: 600px) and (prefers-color-scheme: light)", 1280.0));
    }

    #[test]
    fn media_query() {
        assert!(media_matches("screen and (max-width: 800px)", 640.0));
        assert!(!media_matches("screen and (min-width: 800px)", 640.0));
        assert!(!media_matches("print", 640.0));
    }
    #[test]
    fn p5_part_and_slotted_selectors() {
        let doc = crate::html::parse(
            r##"<html><body>
            <my-el id="h" data-prism-shadow-host="7">
              <span id="light" slot="title" class="t">L</span>
              <div data-prism-shadow="7">
                <span id="p" part="btn label">B</span>
                <slot id="s" name="title"><b id="fb">fallback</b></slot>
              </div>
            </my-el>
            <span id="other" part="btn">O</span>
            </body></html>"##,
        );
        let by_id = |id: &str| doc.nodes.iter().enumerate().find_map(|(i, _)| if doc.attr(i, "id") == Some(id) { Some(i) } else { None }).unwrap();
        let (h, light, p, s, fb, other) = (by_id("h"), by_id("light"), by_id("p"), by_id("s"), by_id("fb"), by_id("other"));
        // ::part —— 带宿主条件的只匹配该宿主影子树里带 part 的元素
        let sel = parse_selector("my-el::part(btn)").unwrap();
        assert!(sel.matches(&doc, p));
        assert!(!sel.matches(&doc, other), "另一个宿主的 part 不应命中");
        assert!(!sel.matches(&doc, light));
        // 多值 part 属性按空白分词
        assert!(parse_selector("::part(label)").unwrap().matches(&doc, p));
        assert!(!parse_selector("::part(lab)").unwrap().matches(&doc, p));
        // id 宿主条件
        assert!(parse_selector("#h::part(btn)").unwrap().matches(&doc, p));
        assert!(!parse_selector("#h2::part(btn)").unwrap().matches(&doc, p));
        // ::slotted —— 只匹配被分配进 <slot> 的节点，且复合条件作用于槽位
        let sl = parse_selector("slot::slotted(.t)").unwrap();
        assert!(!sl.matches(&doc, light), "还没搬进 slot 之前不算 slotted");
        let mut d2 = crate::html::parse(r##"<html><body><slot id="s" name="title"><span id="light" class="t">L</span></slot></body></html>"##);
        let sid = d2.nodes.iter().enumerate().find_map(|(i, _)| if d2.attr(i, "id") == Some("s") { Some(i) } else { None }).unwrap();
        let lid = d2.nodes.iter().enumerate().find_map(|(i, _)| if d2.tag(i) == Some("span") { Some(i) } else { None }).unwrap();
        d2.remove_attr(lid, "id");
        d2.set_attr(sid, "data-prism-assigned-ids", &lid.to_string());
        assert!(sl.matches(&d2, lid));
        assert!(!parse_selector("slot::slotted(.nope)").unwrap().matches(&d2, lid));
        assert!(!parse_selector("div::slotted(.t)").unwrap().matches(&d2, lid), "槽位标签不匹配时不应命中");
        let _ = (h, s, fb);
    }
}


// ---------------------------------------------------------------- calc()

struct CalcParser<'a> {
    d: &'a [u8],
    i: usize,
}

impl<'a> CalcParser<'a> {
    fn new(s: &'a str) -> Self {
        CalcParser { d: s.as_bytes(), i: 0 }
    }
    fn ws(&mut self) {
        while self.i < self.d.len() && (self.d[self.i] as char).is_whitespace() {
            self.i += 1;
        }
    }
    fn peek(&mut self) -> Option<char> {
        self.ws();
        self.d.get(self.i).map(|&b| b as char)
    }
    fn number(&mut self) -> Option<CalcSum> {
        self.ws();
        let start = self.i;
        while self.i < self.d.len() {
            let c = self.d[self.i] as char;
            if c.is_ascii_digit() || c == '.' || c == '-' || c == '+' {
                self.i += 1;
            } else {
                break;
            }
        }
        let text = std::str::from_utf8(&self.d[start..self.i]).ok()?.trim().to_string();
        if text.is_empty() {
            return None;
        }
        // 单位
        let unit_start = self.i;
        while self.i < self.d.len() && (self.d[self.i] as char).is_ascii_alphabetic() {
            self.i += 1;
        }
        if self.i < self.d.len() && self.d[self.i] == b'%' {
            self.i += 1;
        }
        let unit = std::str::from_utf8(&self.d[unit_start..self.i]).ok()?.to_ascii_lowercase();
        let v: f32 = text.parse().ok()?;
        let mut sum = CalcSum::default();
        match unit.as_str() {
            "" => sum.px = v,
            "px" => sum.px = v,
            "%" => sum.pct = v,
            "em" => sum.em = v,
            "rem" => sum.rem = v,
            "pt" => sum.px = v * 96.0 / 72.0,
            _ => return None,
        }
        Some(sum)
    }
    fn add(&mut self, a: CalcSum, b: CalcSum, sub: bool) -> CalcSum {
        let k = if sub { -1.0 } else { 1.0 };
        CalcSum {
            px: a.px + b.px * k,
            pct: a.pct + b.pct * k,
            em: a.em + b.em * k,
            rem: a.rem + b.rem * k,
        }
    }
    fn expr(&mut self) -> Option<CalcSum> {
        let mut acc = self.term()?;
        loop {
            match self.peek() {
                Some('+') => {
                    self.i += 1;
                    let rhs = self.term()?;
                    acc = self.add(acc, rhs, false);
                }
                Some('-') => {
                    self.i += 1;
                    let rhs = self.term()?;
                    acc = self.add(acc, rhs, true);
                }
                _ => return Some(acc),
            }
        }
    }
    fn term(&mut self) -> Option<CalcSum> {
        let mut acc = self.factor()?;
        loop {
            match self.peek() {
                Some('*') => {
                    self.i += 1;
                    let rhs = self.factor()?;
                    // 只允许"量 × 纯数"
                    if rhs.is_plain_px() {
                        acc.scale(rhs.px);
                    } else if acc.is_plain_px() {
                        let mut r = rhs;
                        r.scale(acc.px);
                        acc = r;
                    } else {
                        return None;
                    }
                }
                Some('/') => {
                    self.i += 1;
                    let rhs = self.factor()?;
                    if !rhs.is_plain_px() || rhs.px == 0.0 {
                        return None;
                    }
                    acc.scale(1.0 / rhs.px);
                }
                _ => return Some(acc),
            }
        }
    }
    fn factor(&mut self) -> Option<CalcSum> {
        match self.peek()? {
            '(' => {
                self.i += 1;
                let v = self.expr()?;
                if self.peek()? != ')' {
                    return None;
                }
                self.i += 1;
                Some(v)
            }
            _ => self.number(),
        }
    }
}

/// 解析 calc() 内部表达式（不含 calc 与括号）
pub fn parse_calc(s: &str) -> Option<CalcSum> {
    let mut p = CalcParser::new(s);
    let v = p.expr()?;
    p.ws();
    if p.i != p.d.len() {
        return None;
    }
    Some(v)
}

// ---------------------------------------------------------------- 自定义属性

use std::collections::HashMap;

/// 把 `var(--x, 兜底)` 替换成实际值（可递归，深度上限 16 防环）
pub fn substitute_vars(raw: &str, vars: &HashMap<String, String>) -> String {
    substitute_vars_depth(raw, vars, 0)
}

fn substitute_vars_depth(raw: &str, vars: &HashMap<String, String>, depth: u32) -> String {
    if depth > 16 || !raw.contains("var(") {
        return raw.to_string();
    }
    let bytes = raw.as_bytes();
    let mut out = String::with_capacity(raw.len());
    let mut i = 0usize;
    while i < bytes.len() {
        if bytes[i..].starts_with(b"var(") {
            // 找配对的右括号
            let mut d = 1i32;
            let mut j = i + 4;
            let start = j;
            while j < bytes.len() && d > 0 {
                match bytes[j] {
                    b'(' => d += 1,
                    b')' => d -= 1,
                    _ => {}
                }
                j += 1;
            }
            if d != 0 {
                out.push_str(&raw[i..]);
                break;
            }
            let inner = &raw[start..j - 1];
            let mut name = inner;
            let mut fallback = "";
            if let Some(pos) = split_top_comma(inner) {
                name = &inner[..pos];
                fallback = inner[pos + 1..].trim();
            }
            let key = name.trim();
            let value = match vars.get(key) {
                Some(v) => v.clone(),
                None => {
                    if fallback.is_empty() {
                        // 未定义且无兜底：按 CSS 规范整条声明无效（不能当 0 用！之前 width:0 把页面压扁）
                        "\u{1}invalid-var".to_string()
                    } else {
                        substitute_vars_depth(fallback, vars, depth + 1)
                    }
                }
            };
            out.push_str(&substitute_vars_depth(&value, vars, depth + 1));
            i = j;
        } else {
            out.push(bytes[i] as char);
            i += 1;
        }
    }
    out
}

fn split_top_comma(s: &str) -> Option<usize> {
    let mut depth = 0i32;
    for (i, c) in s.char_indices() {
        match c {
            '(' => depth += 1,
            ')' => depth -= 1,
            ',' if depth == 0 => return Some(i),
            _ => {}
        }
    }
    None
}

// ---------------------------------------------------------------------------
// 伪元素物化 / @keyframes 解析 / content 解析
// ---------------------------------------------------------------------------

/// 把 `@keyframes` 的块体解析成帧列表。
fn parse_keyframe_block(block: &str) -> Vec<Keyframe> {
    let chars: Vec<char> = block.chars().collect();
    let mut i = 0;
    let mut out: Vec<Keyframe> = Vec::new();
    loop {
        while i < chars.len() && chars[i].is_whitespace() {
            i += 1;
        }
        if i >= chars.len() {
            break;
        }
        let start = i;
        while i < chars.len() && chars[i] != '{' {
            i += 1;
        }
        if i >= chars.len() {
            break;
        }
        let sel: String = chars[start..i].iter().collect();
        let body = take_block(&chars, &mut i);
        let decls = parse_declarations(&body);
        if decls.is_empty() {
            continue;
        }
        for part in split_top_level(&sel, ',') {
            if let Some(off) = parse_keyframe_selector(part.trim()) {
                out.push(Keyframe { offset: off, decls: decls.clone() });
            }
        }
    }
    out.sort_by(|a, b| {
        a.offset.partial_cmp(&b.offset).unwrap_or(std::cmp::Ordering::Equal)
    });
    out
}

fn parse_keyframe_selector(s: &str) -> Option<f32> {
    let t = s.trim().to_ascii_lowercase();
    if t == "from" {
        return Some(0.0);
    }
    if t == "to" {
        return Some(1.0);
    }
    let num = t.trim_end_matches('%').trim();
    num.parse::<f32>().ok().map(|v| (v / 100.0).clamp(0.0, 1.0))
}

/// `content` 的值：字符串字面量、`attr(...)`、`none/normal`。
fn parse_content(raw: &str, doc: &Doc, el: NodeId) -> Option<String> {
    let t = raw.trim();
    if t.is_empty() {
        return None;
    }
    let lower = t.to_ascii_lowercase();
    if lower == "none" || lower == "normal" {
        return Some(String::new());
    }
    if lower.starts_with("attr(") {
        let end = t.find(')').unwrap_or(t.len());
        let name = t[5..end].trim().trim_matches(|c| c == '"' || c == '\'' || c == ' ');
        return Some(doc.attr(el, name).unwrap_or("").to_string());
    }
    let first = t.chars().next().unwrap();
    if first == '"' || first == '\'' {
        let inner: String = t[1..].to_string();
        let inner = inner.trim_end_matches(first);
        return Some(unescape_css_string(inner));
    }
    // open-quote / counter() 等暂不支持
    None
}

fn unescape_css_string(s: &str) -> String {
    let chars: Vec<char> = s.chars().collect();
    let mut out = String::new();
    let mut i = 0;
    while i < chars.len() {
        if chars[i] == '\\' && i + 1 < chars.len() {
            let mut j = i + 1;
            let mut hex = String::new();
            while j < chars.len() && hex.len() < 6 && chars[j].is_ascii_hexdigit() {
                hex.push(chars[j]);
                j += 1;
            }
            if !hex.is_empty() {
                if let Ok(v) = u32::from_str_radix(&hex, 16) {
                    if let Some(c) = char::from_u32(v) {
                        out.push(c);
                    }
                }
                if j < chars.len() && chars[j] == ' ' {
                    j += 1;
                }
                i = j;
                continue;
            }
            out.push(chars[i + 1]);
            i += 2;
            continue;
        }
        out.push(chars[i]);
        i += 1;
    }
    out
}

/// 把 `::before` / `::after` 物化成真实 DOM 节点（`<prism-before>` / `<prism-after>`）。
///
/// 这样布局与绘制完全复用既有流水线，不需要在盒树里特判伪元素。
/// 必须在 `compute_tree` 之前调用。
pub fn materialize_pseudo(doc: &mut Doc, sheets: &[Stylesheet], viewport_width: f32) {
    use crate::dom::{Element, NodeKind};
    // 预分桶：只保留带 ::before / ::after 且在视口内生效的规则，按最右复合选择器分桶
    type Entry<'a> = (usize, usize, &'a Rule, &'a Selector);
    let mut buckets: [HashMap<String, Vec<Entry>>; 2] = [HashMap::new(), HashMap::new()];
    for (si, sheet) in sheets.iter().enumerate() {
        for rule in &sheet.rules {
            if let Some(m) = &rule.media {
                if !media_matches(m, viewport_width) {
                    continue;
                }
            }
            for sel in &rule.selectors {
                let Some(last) = sel.parts.last() else { continue };
                let Some(kind) = last.pseudo else { continue };
                let ki = if kind == PseudoKind::Before { 0 } else { 1 };
                let key = if let Some(id) = &last.id {
                    format!("i:{id}")
                } else if let Some(c) = last.classes.first() {
                    format!("c:{c}")
                } else if let Some(t) = &last.tag {
                    format!("t:{t}")
                } else {
                    "*".to_string()
                };
                buckets[ki].entry(key).or_default().push((si, rule.order, rule, sel));
            }
        }
    }
    if buckets[0].is_empty() && buckets[1].is_empty() {
        return;
    }
    let snapshot: Vec<NodeId> = (0..doc.nodes.len())
        .filter(|&i| {
            doc.is_element(i) && !doc.tag(i).map_or(false, |t| t.starts_with("prism-"))
        })
        .collect();
    for el in snapshot {
        for ki in 0..2 {
            let mut cands: Vec<Entry> = Vec::new();
            if let Some(v) = buckets[ki].get("*") {
                cands.extend(v.iter().copied());
            }
            if let Some(t) = doc.tag(el) {
                if let Some(v) = buckets[ki].get(&format!("t:{t}")) {
                    cands.extend(v.iter().copied());
                }
            }
            if let Some(id) = doc.attr(el, "id") {
                if let Some(v) = buckets[ki].get(&format!("i:{id}")) {
                    cands.extend(v.iter().copied());
                }
            }
            if let Some(cls) = doc.attr(el, "class") {
                for c in cls.split_whitespace() {
                    if let Some(v) = buckets[ki].get(&format!("c:{c}")) {
                        cands.extend(v.iter().copied());
                    }
                }
            }
            if cands.is_empty() {
                continue;
            }
            cands.sort_unstable_by_key(|(si, ord, _, _)| (*si, *ord));
            cands.dedup_by_key(|(si, ord, _, _)| (*si, *ord));
            let mut hit: Vec<(usize, usize, &Rule)> = Vec::new();
            for (si, ord, rule, sel) in cands {
                if sel.matches_base(doc, el) {
                    hit.push((si, ord, rule));
                }
            }
            if hit.is_empty() {
                continue;
            }
            hit.sort_by_key(|(si, ord, _)| (*si, *ord));
            hit.dedup_by_key(|(si, ord, _)| (*si, *ord));
            let mut decl_text = String::new();
            let mut content: Option<String> = None;
            for (_, _, rule) in &hit {
                for d in &rule.decls {
                    if d.name == "content" {
                        content = parse_content(&d.raw, doc, el);
                    } else {
                        decl_text.push_str(&d.name);
                        decl_text.push_str(": ");
                        decl_text.push_str(&d.raw);
                        decl_text.push_str("; ");
                    }
                }
            }
            let Some(text) = content else { continue };
            if text.is_empty() {
                continue;
            }
            let kind = if ki == 0 { PseudoKind::Before } else { PseudoKind::After };
            let name = if kind == PseudoKind::Before { "before" } else { "after" };
            let node = doc.create(NodeKind::Element(Element {
                name: format!("prism-{name}"),
                attrs: vec![
                    ("data-pseudo".to_string(), name.to_string()),
                    ("style".to_string(), format!("display: inline; {decl_text}")),
                ],
            }));
            doc.append_text(node, &text);
            // 伪元素是元素自己的子节点：before 插到最前，after 追加到最后
            let at = if kind == PseudoKind::Before { 0 } else { doc.nodes[el].children.len() };
            doc.nodes[el].children.insert(at, node);
            doc.nodes[node].parent = Some(el);
        }
    }
}
