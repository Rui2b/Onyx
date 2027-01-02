//! 布局引擎：盒树构建 → 块级格式化上下文（BFC）+ 行内格式化上下文（IFC）排版。

use std::collections::HashMap;
use std::rc::Rc;

use crate::css::Length;
use crate::dom::{Doc, NodeId};
use crate::font::Fonts;
use crate::png::Bitmap;
use crate::style::GridLine;
use crate::style::{
    AlignItems, ComputedStyle, Display, Edges, FlexDir, FontStyle, FloatSide, Justify, ListStyle,
    Position, TextAlign, Track, WhiteSpace,
};

#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub struct Rect {
    pub x: f32,
    pub y: f32,
    pub w: f32,
    pub h: f32,
}

impl Rect {
    pub fn right(&self) -> f32 {
        self.x + self.w
    }
    pub fn bottom(&self) -> f32 {
        self.y + self.h
    }
    pub fn intersects(&self, o: &Rect) -> bool {
        self.x < o.right() && o.x < self.right() && self.y < o.bottom() && o.y < self.bottom()
    }
}

#[derive(Clone, Debug)]
pub enum RunKind {
    Text(String),
    Image(Rc<Bitmap>, f32),
    /// inline-block：整体当成一个"原子"行内盒，参与行盒排版
    Atomic(Rc<std::cell::RefCell<LayoutBox>>),
}

#[derive(Clone, Debug)]
pub struct Run {
    /// 这个 run 属于哪个节点（点链接命中用）
    pub node: Option<crate::dom::NodeId>,
    pub x: f32,
    pub width: f32,
    pub kind: RunKind,
    pub style: Rc<ComputedStyle>,
}

#[derive(Clone, Debug, Default)]
pub struct LineBox {
    pub y: f32,
    pub height: f32,
    pub baseline: f32,
    /// 行首缩进（让开左侧浮动元素）
    pub indent: f32,
    pub runs: Vec<Run>,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Kind {
    Block,
    Inline,
    Text,
    Image,
    Break,
    Table,
    TableRow,
    TableCell,
    Flex,
    Grid,
}

#[derive(Clone, Debug)]
pub enum Flow {
    Box(LayoutBox),
    Line(LineBox),
}

#[derive(Clone, Debug)]
pub struct LayoutBox {
    pub node: Option<NodeId>,
    pub kind: Kind,
    pub style: Rc<ComputedStyle>,
    pub children: Vec<Flow>,
    pub text: String,
    pub image: Option<Rc<Bitmap>>,
    pub attr_w: Option<f32>,
    pub attr_h: Option<f32>,
    pub margin: Edges,
    pub padding: Edges,
    pub border: Edges,
    pub rect: Rect,
    pub marker: Option<String>,
    pub colspan: usize,
    pub rowspan: usize,
    /// 绝对/固定定位盒是否已经定位过
    pub placed: bool,
    /// 边框四条边是否绘制：[上, 右, 下, 左]；border-collapse 时只保留右/下，避免双线
    pub draw_edges: [bool; 4],
}

pub struct LayoutCtx<'a> {
    pub fonts: &'a mut Fonts,
    pub root_font: f32,
    /// 当前格式化上下文里正在生效的浮动块（供后续行盒避让）
    pub floats: Vec<Rect>,
    /// 定位父级的定高（绝对定位 div 里 `img { height:100% }` 需要它）；
    /// 普通流里高度不确定时为 None，百分比高度按 auto 处理。
    pub cb_h: Option<f32>,
}

fn resolve(l: Length, base: f32, font: f32, root: f32) -> Option<f32> {
    l.resolve_px(base, font, root)
}

fn empty_box(kind: Kind, style: Rc<ComputedStyle>, node: Option<NodeId>) -> LayoutBox {
    LayoutBox {
        node,
        kind,
        style,
        children: Vec::new(),
        text: String::new(),
        image: None,
        attr_w: None,
        attr_h: None,
        margin: Edges::default(),
        padding: Edges::default(),
        border: Edges::default(),
        rect: Rect::default(),
        marker: None,
        colspan: 1,
        rowspan: 1,
        placed: false,
        draw_edges: [true; 4],
    }
}

/// P5：display: contents 的元素不生成盒子，把子节点摊平进父级（<slot> 的投影节点走这里）
fn push_contents_children(
    doc: &Doc,
    id: NodeId,
    styles: &[Option<Rc<ComputedStyle>>],
    images: &HashMap<NodeId, Rc<Bitmap>>,
    out: &mut Vec<Flow>,
) {
    for &c in doc.children(id) {
        let cs = styles.get(c).and_then(|s| s.clone());
        if doc.is_element(c) && cs.as_ref().map(|s| s.display == Display::Contents).unwrap_or(false) {
            push_contents_children(doc, c, styles, images, out);
            continue;
        }
        if let Some(b) = LayoutBox::build(doc, c, styles, images, None) {
            out.push(Flow::Box(b));
        }
    }
}

impl LayoutBox {
    fn is_block_level(&self) -> bool {
        matches!(self.kind, Kind::Block | Kind::Table | Kind::Flex | Kind::Grid)
    }

    fn is_out_of_flow(&self) -> bool {
        // 文本盒直接复用父元素的样式（包括 position），不能参与定位判定
        if matches!(self.kind, Kind::Text | Kind::Break) {
            return false;
        }
        matches!(self.style.position, Position::Absolute | Position::Fixed)
    }

    pub fn build(
        doc: &Doc,
        id: NodeId,
        styles: &[Option<Rc<ComputedStyle>>],
        images: &HashMap<NodeId, Rc<Bitmap>>,
        marker: Option<String>,
    ) -> Option<LayoutBox> {
        if let Some(text) = doc.text(id) {
            let parent = doc.nodes[id].parent?;
            let style = styles[parent].clone()?;
            if style.display == Display::None {
                return None;
            }
            // 文本盒不能直接复用父块样式：块底色/内边距会被当成"行内背景"每行刷一遍
            let parent_inline = style.display == Display::Inline;
            let style = Rc::new(style.for_text(parent_inline));
            let mut b = empty_box(Kind::Text, style, Some(id));
            b.text = text.to_string();
            return Some(b);
        }
        if !doc.is_element(id) {
            return None;
        }
        let style = styles[id].clone()?;
        if style.display == Display::None {
            return None;
        }
        let tag = doc.tag(id).unwrap_or("");

        if tag == "br" {
            return Some(empty_box(Kind::Break, style, Some(id)));
        }
        if tag == "canvas" {
            // canvas 的位图由脚本画好放在全局表里；没有脚本时就是一块空白画布
            let attr = |name: &str| {
                doc.attr(id, name)
                    .and_then(|v| v.trim().trim_end_matches("px").parse::<f32>().ok())
            };
            let mut b = empty_box(Kind::Image, style, Some(id));
            if let Some((cw, ch, data)) = crate::js::canvas_snapshot(id) {
                b.image = Some(std::rc::Rc::new(crate::png::Bitmap { w: cw, h: ch, data }));
            }
            b.attr_w = Some(attr("width").unwrap_or(300.0));
            b.attr_h = Some(attr("height").unwrap_or(150.0));
            return Some(b);
        }
        if tag == "svg" {
            let col = style.color;
            let hex = format!("#{:02x}{:02x}{:02x}", col.r, col.g, col.b);
            if let Some(src) = serialize_svg(doc, id, &hex) {
                let css_w = style.width.resolve_px(0.0, style.font_size, 16.0);
                let css_h = style.height.resolve_px(0.0, style.font_size, 16.0);
                let aw = css_w
                    .or_else(|| doc.attr(id, "width").and_then(|v| v.trim().parse::<f32>().ok()))
                    .unwrap_or(24.0);
                if let Ok(bmp) = crate::svg::rasterize(&src, Some((aw * 3.0).max(48.0))) {
                    let mut b = empty_box(Kind::Image, style.clone(), Some(id));
                    let bh = css_h.unwrap_or(bmp.h as f32);
                    b.attr_w = Some(aw);
                    b.attr_h = Some(bh);
                    b.image = Some(std::rc::Rc::new(bmp));
                    return Some(b);
                }
            }
        }
        if tag == "audio" || tag == "video" {
            // P2：媒体元素由引擎绘制原生控制条（video 可叠加 poster 封面），点击由会话层切换播放
            let uid = doc.attr(id, "data-prism-media-uid").unwrap_or("");
            let poster = images.get(&id).cloned();
            let frame = crate::media::render_frame(uid, poster.as_deref());
            let attr = |name: &str| {
                doc.attr(id, name)
                    .and_then(|v| v.trim().trim_end_matches("px").parse::<f32>().ok())
            };
            let mut b = empty_box(Kind::Image, style, Some(id));
            b.image = Some(std::rc::Rc::new(frame));
            b.attr_w = attr("width").or_else(|| if tag == "audio" { Some(300.0) } else { Some(320.0) });
            b.attr_h = attr("height").or_else(|| if tag == "audio" { Some(36.0) } else { Some(180.0) });
            return Some(b);
        }
        if tag == "img" || tag == "iframe" {
            let bmp = images.get(&id).cloned();
            let attr = |name: &str| {
                doc.attr(id, name)
                    .and_then(|v| v.trim().trim_end_matches("px").parse::<f32>().ok())
            };
            let mut b = empty_box(Kind::Image, style, Some(id));
            b.image = bmp;
            b.attr_w = attr("width");
            b.attr_h = attr("height");
            return Some(b);
        }

        let mut kind = match style.display {
            Display::Block | Display::ListItem | Display::InlineBlock => Kind::Block,
            Display::Inline => Kind::Inline,
            Display::Flex => Kind::Flex,
            Display::Grid => Kind::Grid,
            Display::Table => Kind::Table,
            Display::TableRow => Kind::TableRow,
            Display::TableCell => Kind::TableCell,
            Display::Contents => Kind::Block,
            Display::None => return None,
        };

        // 表单控件用合成文本显示当前 value / 选中项，方便布局、绘制与光标定位
        let mut synth_text: Option<String> = None;
        if tag == "input" {
            let ty = doc.attr(id, "type").unwrap_or("text").to_ascii_lowercase();
            synth_text = Some(match ty.as_str() {
                "checkbox" => if doc.attr(id, "checked").is_some() { "✓".into() } else { String::new() },
                "radio" => if doc.attr(id, "checked").is_some() { "●".into() } else { String::new() },
                "submit" => doc.attr(id, "value").unwrap_or("Submit").to_string(),
                "reset" => doc.attr(id, "value").unwrap_or("Reset").to_string(),
                "button" => doc.attr(id, "value").unwrap_or("Button").to_string(),
                "file" => "Choose File".into(),
                "hidden" => String::new(),
                "password" => "•".repeat(doc.attr(id, "value").unwrap_or("").chars().count()),
                _ => {
                    let v = doc.attr(id, "value").unwrap_or("");
                    if v.is_empty() { doc.attr(id, "placeholder").unwrap_or("").to_string() } else { v.to_string() }
                }
            });
        } else if tag == "textarea" {
            synth_text = Some(match doc.attr(id, "value") {
                Some(v) => v.to_string(),
                None => doc.text_content(id),
            });
        } else if tag == "select" {
            let mut chosen: Option<String> = None;
            let mut first: Option<String> = None;
            for &o in doc.children(id) {
                if doc.tag(o) == Some("option") {
                    let label = doc.text_content(o);
                    let label = if label.trim().is_empty() {
                        doc.attr(o, "value").unwrap_or("").to_string()
                    } else { label };
                    if doc.attr(o, "selected").is_some() && chosen.is_none() {
                        chosen = Some(label.clone());
                    }
                    if first.is_none() { first = Some(label); }
                }
            }
            synth_text = Some(chosen.or(first).unwrap_or_default());
        }
        // P5：<slot> 被分配了节点时只渲染被分配的节点；否则渲染自己的 fallback 内容
        let slot_assigned: Vec<NodeId> = if tag == "slot" {
            match doc.attr(id, "data-prism-assigned-ids") {
                Some(ids) => ids
                    .split(',')
                    .filter_map(|x| x.trim().parse::<usize>().ok())
                    .filter(|&n| n < doc.nodes.len() && doc.parent(n) == Some(id))
                    .collect(),
                None => Vec::new(),
            }
        } else {
            Vec::new()
        };
        let has_slot_assignment = tag == "slot" && doc.attr(id, "data-prism-assigned-ids").is_some();
        let child_ids: &[NodeId] = if synth_text.is_some() {
            &[]
        } else if has_slot_assignment {
            &slot_assigned
        } else {
            doc.children(id)
        };

        let mut children: Vec<Flow> = Vec::new();
        let mut li_index = 0usize;
        for &c in child_ids {
            let child_style = styles[c].clone();
            // 行内元素里出现块级子元素 → 提升为块
            if kind == Kind::Inline {
                if let Some(cs) = &child_style {
                    if matches!(
                        cs.display,
                        Display::Block
                            | Display::ListItem
                            | Display::InlineBlock
                            | Display::Table
                            | Display::Flex
                            | Display::Grid
                    ) {
                        kind = Kind::Block;
                    }
                }
            }
            let mut child_marker = None;
            if doc.tag(c) == Some("li") {
                if let Some(cs) = &child_style {
                    li_index += 1;
                    child_marker = match cs.list_style {
                        ListStyle::Disc => Some("•".to_string()),
                        ListStyle::Decimal => Some(format!("{}.", li_index)),
                        ListStyle::None => None,
                    };
                }
            }
            if doc.is_element(c)
                && child_style.as_ref().map(|s| s.display == Display::Contents).unwrap_or(false)
            {
                push_contents_children(doc, c, styles, images, &mut children);
                continue;
            }
            if let Some(b) = LayoutBox::build(doc, c, styles, images, child_marker) {
                children.push(Flow::Box(b));
            }
        }
        if let Some(txt) = synth_text {
            if !txt.is_empty() || tag == "textarea" {
                let ts = Rc::new(style.for_text(false));
                let mut tb = empty_box(Kind::Text, ts, Some(id));
                tb.text = txt;
                children.push(Flow::Box(tb));
            }
        }

        let mut b = empty_box(kind, style, Some(id));
        if let Some(v) = doc.attr(id, "colspan").and_then(|v| v.trim().parse::<usize>().ok()) {
            b.colspan = v.clamp(1, 64);
        }
        if let Some(v) = doc.attr(id, "rowspan").and_then(|v| v.trim().parse::<usize>().ok()) {
            b.rowspan = v.clamp(1, 256);
        }
        b.children = children;
        b.marker = marker;
        Some(b)
    }

    // ------------------------------------------------------------ 布局

    /// 布局一个盒，返回其 margin box 高度。相对定位在这一层统一处理。
    pub fn layout(&mut self, cb_x: f32, cb_y: f32, cb_width: f32, ctx: &mut LayoutCtx) -> f32 {
        let h = self.layout_inner(cb_x, cb_y, cb_width, ctx);
        if self.style.position == Position::Relative {
            let font = self.style.font_size;
            let root = ctx.root_font;
            let dx = match self.style.offset[0] {
                Length::Auto => match self.style.offset[2] {
                    Length::Auto => 0.0,
                    l => -resolve(l, self.rect.w, font, root).unwrap_or(0.0),
                },
                l => resolve(l, self.rect.w, font, root).unwrap_or(0.0),
            };
            let dy = match self.style.offset[1] {
                Length::Auto => match self.style.offset[3] {
                    Length::Auto => 0.0,
                    l => -resolve(l, self.rect.h, font, root).unwrap_or(0.0),
                },
                l => resolve(l, self.rect.h, font, root).unwrap_or(0.0),
            };
            if dx.abs() > 0.01 || dy.abs() > 0.01 {
                shift_box(self, dx, dy);
            }
        }
        h
    }

    fn layout_inner(&mut self, cb_x: f32, cb_y: f32, cb_width: f32, ctx: &mut LayoutCtx) -> f32 {
        self.margin = self.style.margin;
        self.padding = self.style.padding;
        self.border = self.style.border;

        let bb_w_extra =
            self.border.left + self.padding.left + self.padding.right + self.border.right;
        let m_w = self.margin.left + self.margin.right;

        let font = self.style.font_size;
        let root = ctx.root_font;

        // ---- 替换元素（<img>/<canvas>）：按 CSS 宽高 + 固有宽高比定尺寸
        if self.kind == Kind::Image {
            let cb_use = if cb_width > 0.0 { cb_width } else { cb_width };
            let (w, h) = replaced_size(self, cb_use, ctx.cb_h);
            let x = cb_x + self.margin.left + self.border.left + self.padding.left;
            let y = cb_y + self.margin.top + self.border.top + self.padding.top;
            self.rect = Rect { x, y, w, h };
            return self.margin.top
                + self.border.top
                + self.padding.top
                + h
                + self.padding.bottom
                + self.border.bottom
                + self.margin.bottom;
        }

        // ---- 宽度
        let specified_w = if self.style.width == Length::MaxContent {
            Some(max_content_width(self, ctx))
        } else {
            resolve(self.style.width, cb_width, font, root)
        };
        let bb = self.style.border_box_sizing;
        let to_content_w = |v: f32| if bb { (v - bb_w_extra).max(0.0) } else { v };
        let mut width = match specified_w {
            Some(w) => to_content_w(w.max(0.0)),
            None => (cb_width - m_w - bb_w_extra).max(0.0),
        };
        if let Some(maxw) = resolve(self.style.max_width, cb_width, font, root) {
            width = width.min(to_content_w(maxw.max(0.0)));
        }
        if let Some(minw) = resolve(self.style.min_width, cb_width, font, root) {
            let mw = to_content_w(minw.max(0.0)).min(cb_width);
            width = width.max(mw.max(0.0));
        }
        if self.kind == Kind::Table && specified_w.is_none() && !self.style.table_fixed {
            let natural = table_natural_width(self, ctx);
            width = width.min(natural.max(0.0));
        }
        let border_box_w = width + bb_w_extra;

        // ---- 水平定位（auto margin 居中，含 max-width 收敛后的居中）
        let mut x = cb_x + self.margin.left;
        let free = (cb_width - border_box_w - m_w).max(0.0);
        let (auto_l, auto_r) = (self.style.margin_auto[0], self.style.margin_auto[1]);
        if free > 0.5 && (specified_w.is_some() || auto_l || auto_r) {
            if auto_l && auto_r {
                x = cb_x + free / 2.0;
            } else if auto_l {
                x = cb_x + free;
            }
        }
        let content_x = x + self.border.left + self.padding.left;
        let content_y = cb_y + self.margin.top + self.border.top + self.padding.top;

        if self.kind == Kind::Flex {
            let kids = std::mem::take(&mut self.children);
            let (kids, abs_kids) = split_abs(kids);
            let content_h = self.layout_flex(kids, content_x, content_y, width, ctx);
            self.children.extend(abs_kids);
            let content_h = clamp_height(&self.style, content_h, width, ctx.cb_h, font, root, self.padding.top + self.padding.bottom + self.border.top + self.border.bottom);
            self.rect = Rect { x: content_x, y: content_y, w: width, h: content_h };
            return self.margin.top + self.border.top + self.padding.top
                + content_h
                + self.padding.bottom
                + self.border.bottom
                + self.margin.bottom;
        }

        if self.kind == Kind::Grid {
            let kids = std::mem::take(&mut self.children);
            let (kids, abs_kids) = split_abs(kids);
            let content_h = self.layout_grid(kids, content_x, content_y, width, ctx);
            self.children.extend(abs_kids);
            let content_h = clamp_height(&self.style, content_h, width, ctx.cb_h, font, root, self.padding.top + self.padding.bottom + self.border.top + self.border.bottom);
            self.rect = Rect { x: content_x, y: content_y, w: width, h: content_h };
            return self.margin.top + self.border.top + self.padding.top
                + content_h
                + self.padding.bottom
                + self.border.bottom
                + self.margin.bottom;
        }

        if self.kind == Kind::Table {
            let kids = std::mem::take(&mut self.children);
            let (kids, abs_kids) = split_abs(kids);
            let content_h = self.layout_table(kids, content_x, content_y, width, ctx);
            self.children.extend(abs_kids);
            let content_h = clamp_height(&self.style, content_h, width, ctx.cb_h, font, root, self.padding.top + self.padding.bottom + self.border.top + self.border.bottom);
            self.rect = Rect { x: content_x, y: content_y, w: width, h: content_h };
            return self.margin.top + self.border.top + self.padding.top
                + content_h
                + self.padding.bottom
                + self.border.bottom
                + self.margin.bottom;
        }

        let kids = std::mem::take(&mut self.children);
        let (kids, abs_kids) = split_abs(kids);
        if self.style.column_count > 1 {
            // 多列布局（column-count / columns）：先把块级子项按列宽排好，再按高度分栏
            let mut content_h = self.layout_multicol(kids, content_x, content_y, width, ctx);
            self.children.extend(abs_kids);
            let vx = self.padding.top + self.padding.bottom + self.border.top + self.border.bottom;
            if let Some(h) = resolve(self.style.height, cb_width, font, root) {
                content_h = if self.style.border_box_sizing { (h - vx).max(0.0) } else { h.max(0.0) };
            }
            let content_h = clamp_height(&self.style, content_h, width, ctx.cb_h, font, root, vx);
            self.rect = Rect { x: content_x, y: content_y, w: width, h: content_h };
            return self.margin.top + self.border.top + self.padding.top
                + content_h
                + self.padding.bottom
                + self.border.bottom
                + self.margin.bottom;
        }
        let mut out: Vec<Flow> = Vec::with_capacity(kids.len());
        let mut inline_items: Vec<InlineItem> = Vec::new();
        let mut flow_y = content_y;
        let mut prev_margin_bottom = 0.0f32;
        let mut floats: Vec<Rect> = Vec::new();
        let base_floats = ctx.floats.len();

        for item in kids {
            match item {
                Flow::Box(mut b) if b.style.float_side != FloatSide::None => {
                    let fl = ctx.floats.clone();
                    flush_inline(&mut inline_items, &mut out, &mut flow_y, content_x, width, &fl, ctx);
                    let font = b.style.font_size;
                    let root = ctx.root_font;
                    let avail = match &b.style.float_side {
                        FloatSide::None => width,
                        _ => width,
                    };
                    let w = resolve(b.style.width, avail, font, root)
                        .unwrap_or_else(|| max_content_width(&b, ctx).min(avail));
                    let _ = b.layout(0.0, 0.0, w.max(1.0), ctx);
                    let bw = b.border_box();
                    let dx = match b.style.float_side {
                        FloatSide::Right => content_x + width - bw.w,
                        _ => content_x,
                    };
                    shift_box(&mut b, dx - bw.x, flow_y - bw.y);
                    floats.push(b.border_box());
                    ctx.floats.push(b.border_box());
                    out.push(Flow::Box(b));
                }
                Flow::Box(b) if b.style.display == Display::InlineBlock => {
                    inline_items.push(InlineItem {
                        node: b.node,
                        text: String::new(),
                        style: b.style.clone(),
                        image: None,
                        atomic: Some(b),
                        br: false,
                        space: 0.0,
                    });
                }
                Flow::Box(mut b) if b.is_block_level() => {
                    let fl = ctx.floats.clone();
                    flush_inline(&mut inline_items, &mut out, &mut flow_y, content_x, width, &fl, ctx);
                    // 相邻块之间的外边距折叠（取较大值）
                    if prev_margin_bottom > 0.0 && b.margin.top > 0.0 {
                        flow_y += (b.margin.top - prev_margin_bottom).max(0.0);
                    }
                    // inline-block：没写宽度时收缩到内容宽，不撑满整行
                    let avail = if fl.is_empty() {
                        width
                    } else {
                        let (left, w2) = float_insets(&fl, content_x, flow_y, 1.0, width);
                        let _ = left;
                        w2
                    };
                    let disp = b.style.display;
                    let width_fixed = resolve(b.style.width, avail, b.style.font_size, root).is_some();
                    let lay_w = if disp == Display::InlineBlock && !width_fixed {
                        max_content_width(&b, ctx).min(avail).max(1.0)
                    } else {
                        width
                    };
                    let h = b.layout(content_x, flow_y, lay_w, ctx);
                    prev_margin_bottom = b.margin.bottom;
                    flow_y += h;
                    out.push(Flow::Box(b));
                }
                Flow::Box(b) => collect_inline(&b, &mut inline_items),
                Flow::Line(_) => {}
            }
        }
        let fl = ctx.floats.clone();
        flush_inline(&mut inline_items, &mut out, &mut flow_y, content_x, width, &fl, ctx);
        // 浮动元素的底部也要计入高度
        for f in &floats {
            flow_y = flow_y.max(f.bottom());
        }
        for a in abs_kids {
            out.push(a);
        }
        self.children = out;
        ctx.floats.truncate(base_floats);

        let mut content_h = (flow_y - content_y).max(0.0);
        let vx = self.padding.top + self.padding.bottom + self.border.top + self.border.bottom;
        if let Some(h) = resolve(self.style.height, cb_width, font, root) {
            content_h = if self.style.border_box_sizing { (h - vx).max(0.0) } else { h.max(0.0) };
        }
        let content_h = clamp_height(&self.style, content_h, width, ctx.cb_h, font, root, vx);
        self.rect = Rect { x: content_x, y: content_y, w: width, h: content_h };

        self.margin.top + self.border.top + self.padding.top + content_h
            + self.padding.bottom + self.border.bottom + self.margin.bottom
    }

    pub fn border_box(&self) -> Rect {
        Rect {
            x: self.rect.x - self.padding.left - self.border.left,
            y: self.rect.y - self.padding.top - self.border.top,
            w: self.rect.w
                + self.padding.left
                + self.padding.right
                + self.border.left
                + self.border.right,
            h: self.rect.h
                + self.padding.top
                + self.padding.bottom
                + self.border.top
                + self.border.bottom,
        }
    }

    /// 单行 flex 布局：主轴按内容宽/指定宽 + flex-grow 分配，交叉轴按 align-items。
    fn layout_flex(
        &mut self,
        kids: Vec<Flow>,
        x: f32,
        y: f32,
        width: f32,
        ctx: &mut LayoutCtx,
    ) -> f32 {
        // 行内内容（裸文本、<a>、<img>）打包成匿名块，作为一个 flex 项
        let make_anon = |children: Vec<Flow>, style: &Rc<ComputedStyle>| -> LayoutBox {
            let mut st = (**style).clone();
            st.margin = Edges::default();
            st.margin_auto = [false; 2];
            // Anonymous flex items wrap text runs only: the parent's padding,
            // border and background stay on the flex container, not on the wrapper.
            st.padding = Edges::default();
            st.border = Edges::default();
            st.background = crate::css::Color::rgba(0, 0, 0, 0);
            st.width = Length::Auto;
            let mut wrapper = empty_box(Kind::Block, Rc::new(st), None);
            wrapper.children = children;
            wrapper
        };
        // 纯空白的行内内容不产生 flex 项（HTML 里的换行缩进就是这种）
        fn blank_group(g: &[Flow]) -> bool {
            g.iter().all(|f| match f {
                Flow::Box(b) => {
                    matches!(b.kind, Kind::Text) && b.text.trim().is_empty()
                }
                _ => true,
            })
        }
        // flex 项是被"块化"的：每个 <a>/<img> 都是独立项，裸文本合并成一个匿名项
        let mut items: Vec<LayoutBox> = Vec::new();
        let mut anon: Vec<Flow> = Vec::new();
        for k in kids {
            let kind = match &k {
                Flow::Box(b) => Some(b.kind),
                Flow::Line(_) => None,
            };
            let separate = matches!(kind, Some(Kind::Inline) | Some(Kind::Image));
            if separate {
                if !anon.is_empty() {
                    let group = std::mem::take(&mut anon);
                    if !blank_group(&group) {
                        items.push(make_anon(group, &self.style));
                    }
                }
                items.push(make_anon(vec![k], &self.style));
            } else if matches!(kind, Some(Kind::Text) | Some(Kind::Break) | None) {
                anon.push(k);
            } else {
                if !anon.is_empty() {
                    let group = std::mem::take(&mut anon);
                    if !blank_group(&group) {
                        items.push(make_anon(group, &self.style));
                    }
                }
                if let Flow::Box(b) = k {
                    items.push(b);
                }
            }
        }
        if !anon.is_empty() && !blank_group(&anon) {
            items.push(make_anon(anon, &self.style));
        }
        // flex `order`：按 order 升序稳定排序（没写 order 的默认 0，保持文档顺序）
        if items.iter().any(|b| b.style.order != 0) {
            items.sort_by_key(|b| b.style.order);
        }
        if items.is_empty() {
            self.children.clear();
            return 0.0;
        }
        let root = ctx.root_font;

        if self.style.flex_dir == FlexDir::Column {
            let n = items.len();
            let gap = self.style.gap;
            let cb_h = ctx.cb_h.unwrap_or(0.0);
            let avail_h = resolve(self.style.height, cb_h, self.style.font_size, ctx.root_font)
                .or_else(|| resolve(self.style.min_height, cb_h, self.style.font_size, ctx.root_font));
            // Measure natural heights first (at y=0) so flex-grow / justify-content can use the free space.
            let mut laid: Vec<(LayoutBox, f32)> = Vec::with_capacity(n);
            for mut b in items {
                let h = b.layout(x, 0.0, width, ctx);
                laid.push((b, h));
            }
            let mut total = gap * (n as f32 - 1.0).max(0.0);
            for (_, h) in &laid {
                total += *h;
            }
            let target_h = avail_h.unwrap_or(total).max(total);
            let free = (target_h - total).max(0.0);
            let grow_sum: f32 = laid.iter().map(|(b, _)| b.style.flex_grow).sum();
            let mut grow_extra = vec![0.0f32; n];
            if free > 0.5 && grow_sum > 0.0 {
                for (i, (b, _)) in laid.iter().enumerate() {
                    if b.style.flex_grow > 0.0 {
                        grow_extra[i] = free * b.style.flex_grow / grow_sum;
                    }
                }
            }
            let leftover = if grow_sum > 0.0 { 0.0 } else { free };
            let (start_off, extra_gap) = match self.style.justify {
                Justify::Center => (leftover / 2.0, 0.0),
                Justify::End => (leftover, 0.0),
                Justify::SpaceBetween if n > 1 => (0.0, leftover / (n as f32 - 1.0)),
                Justify::SpaceAround => (leftover / (2.0 * n as f32), leftover / n as f32),
                _ => (0.0, 0.0),
            };
            let mut cy = y + start_off;
            let mut out = Vec::with_capacity(n);
            for (mut b, h) in laid {
                let idx = out.len();
                let extra = grow_extra[idx];
                if extra > 0.0 {
                    // 不重新布局（会破坏已生成的子树），只把盒体拉高，并按 justify 平移其内部子项
                    b.rect.h += extra;
                    if b.kind == Kind::Flex && b.style.flex_dir == FlexDir::Column {
                        let dy = match b.style.justify {
                            Justify::Center => extra / 2.0,
                            Justify::End => extra,
                            _ => 0.0,
                        };
                        if dy.abs() > 0.01 {
                            for f in b.children.iter_mut() {
                                match f {
                                    Flow::Box(c) => shift_box(c, 0.0, dy),
                                    Flow::Line(l) => {
                                        l.y += dy;
                                        l.baseline += dy;
                                    }
                                }
                            }
                        }
                    }
                }
                let cur_y = b.border_box().y;
                shift_box(&mut b, 0.0, cy - cur_y);
                cy += h + extra + gap + extra_gap;
                out.push(Flow::Box(b));
            }
            self.children = out;
            return (target_h).max(0.0);
        }

        let gap = self.style.gap;
        let root_font = ctx.root_font;
        // 1. 每项的基础宽度：显式 width > flex-basis > 内容的 shrink-to-fit
        let basis: Vec<f32> = items
            .iter()
            .map(|b| {
                let font = b.style.font_size;
                let extra = b.style.padding.left
                    + b.style.padding.right
                    + b.style.border.left
                    + b.style.border.right;
                let definite = |v: Option<f32>| -> Option<f32> {
                    v.map(|w| {
                        let w = w.max(0.0);
                        if b.style.border_box_sizing { w } else { w + extra }
                    })
                };
                definite(resolve(b.style.width, width, font, root_font))
                    .or_else(|| definite(resolve(b.style.flex_basis, width, font, root_font)))
                    .unwrap_or_else(|| {
                        let mw = max_content_width(b, ctx) + 4.0;
                        if b.style.flex_shrink == 0.0 { mw } else { mw.min(width) }
                    })
                    .max(0.0)
            })
            .collect();
        // 外边距要算进"外边距盒"宽度里：layout() 的 cb_width 是包含块宽度，
        // 内容宽 = cb_width - margin - padding - border，漏掉 margin 会把它从内容里扣走。
        let m_w: Vec<f32> = items
            .iter()
            .map(|b| b.style.margin.left + b.style.margin.right)
            .collect();
        let basis: Vec<f32> = basis.iter().enumerate().map(|(i, w)| w + m_w[i]).collect();
        let shrink_w: Vec<f32> = items.iter().map(|b| b.style.flex_shrink).collect();
        let grow_w: Vec<f32> = items.iter().map(|b| b.style.flex_grow).collect();
        let mut slots: Vec<Option<LayoutBox>> = items.into_iter().map(Some).collect();

        // 2. 换行：按可用宽度把项切成若干行
        let mut lines: Vec<(usize, usize)> = Vec::new();
        if self.style.flex_wrap {
            let mut start = 0usize;
            let mut acc = 0.0f32;
            for i in 0..slots.len() {
                let add = if start == i { basis[i] } else { basis[i] + gap };
                if start < i && acc + add > width + 0.5 {
                    lines.push((start, i));
                    start = i;
                    acc = basis[i];
                } else {
                    acc += add;
                }
            }
            if start < slots.len() {
                lines.push((start, slots.len()));
            }
        } else {
            lines.push((0, slots.len()));
        }

        let mut placed: Vec<(LayoutBox, usize, f32)> = Vec::new(); // 盒、行号、行内高
        let mut line_heights: Vec<f32> = Vec::new();
        let mut cy = y;
        for (li, &(a, b)) in lines.iter().enumerate() {
            let n = b - a;
            let mut widths: Vec<f32> = basis[a..b].to_vec();
            let mut total: f32 = widths.iter().sum::<f32>() + gap * (n as f32 - 1.0).max(0.0);
            let free = width - total;
            if free > 0.5 {
                let grow_sum: f32 = grow_w[a..b].iter().sum();
                if grow_sum > 0.0 {
                    for i in 0..n {
                        widths[i] += free * grow_w[a + i] / grow_sum;
                    }
                    total = width;
                }
            } else if total > width + 0.5 {
                // flex-shrink：按 (shrink × basis) 加权收缩
                let weight: f32 = (0..n).map(|i| shrink_w[a + i] * basis[a + i]).sum();
                let over = total - width;
                if weight > 0.0 {
                    for i in 0..n {
                        let w = shrink_w[a + i] * basis[a + i];
                        widths[i] = (widths[i] - over * w / weight).max(0.0);
                    }
                }
                total = widths.iter().sum::<f32>() + gap * (n as f32 - 1.0).max(0.0);
            }
            if std::env::var("PRISM_FLEX_DEBUG").is_ok() {
                eprintln!("[flex] avail={width} n={n} basis={:?} final={:?} total={total}", &basis[a..b], widths);
            }
            let slack = (width - total).max(0.0);
            let (start_x, extra) = match self.style.justify {
                Justify::Center => (x + slack / 2.0, 0.0),
                Justify::End => (x + slack, 0.0),
                Justify::SpaceBetween if n > 1 => (x, slack / (n as f32 - 1.0)),
                Justify::SpaceAround => (x + slack / (2.0 * n as f32), slack / n as f32),
                _ => (x, 0.0),
            };
            let mut cx = start_x;
            let mut max_h = 0.0f32;
            for i in 0..n {
                let mut it = slots[a + i].take().unwrap();
                let h = it.layout(cx, cy, widths[i], ctx);
                max_h = max_h.max(h);
                cx += widths[i] + gap + extra;
                placed.push((it, li, h));
            }
            line_heights.push(max_h);
            cy += max_h;
            if li + 1 < lines.len() {
                cy += gap;
            }
        }

        // 3. 交叉轴对齐：把每项移到它所在行的顶部，再按 align-items 处理
        let align = self.style.align_items;
        let mut out: Vec<Flow> = Vec::with_capacity(placed.len());
        for (mut b, li, h) in placed {
            let row_top: f32 = y
                + line_heights[..li].iter().sum::<f32>()
                + gap * li as f32;
            let max_h = line_heights[li];
            let cur_top = b.border_box().y;
            if (row_top - cur_top).abs() > 0.01 {
                shift_box(&mut b, 0.0, row_top - cur_top);
            }
            let target = (max_h - b.margin.top - b.margin.bottom)
                - b.border.top
                - b.padding.top
                - b.border.bottom
                - b.padding.bottom;
            match align {
                AlignItems::Stretch => {
                    if target > b.rect.h {
                        b.rect.h = target;
                    }
                }
                AlignItems::Center => shift_box(&mut b, 0.0, (max_h - h) / 2.0),
                AlignItems::End => shift_box(&mut b, 0.0, max_h - h),
                AlignItems::Start => {}
            }
            out.push(Flow::Box(b));
        }
        self.children = out;
        (cy - y).max(0.0)
    }

    /// 表格布局：列宽 = 各列最大内容宽，行高 = 该行最高单元格，单元格撑满行高。
    fn layout_table(
        &mut self,
        kids: Vec<Flow>,
        x: f32,
        y: f32,
        width: f32,
        ctx: &mut LayoutCtx,
    ) -> f32 {
        // 收集行（table > tbody > tr 这种套两层的要摊平）
        let mut rows: Vec<LayoutBox> = Vec::new();
        fn collect_rows(flow: Flow, rows: &mut Vec<LayoutBox>) {
            if let Flow::Box(b) = flow {
                if b.kind == Kind::TableRow {
                    rows.push(b);
                } else if b.kind == Kind::Block {
                    for c in b.children {
                        collect_rows(c, rows);
                    }
                }
            }
        }
        for k in kids {
            collect_rows(k, &mut rows);
        }
        let nrows = rows.len();
        if nrows == 0 {
            self.children.clear();
            return 0.0;
        }

        // 1. 网格占位：按 colspan / rowspan 把每个单元格钉到 (行, 列)
        let ncols_guess = 48usize;
        let mut occupied = vec![vec![false; ncols_guess]; nrows];
        // (行, 列, 跨列, 跨行, 单元格)
        let mut grid: Vec<(usize, usize, usize, usize, LayoutBox)> = Vec::new();
        let mut ncols = 1usize;
        for (r, row) in rows.iter().enumerate() {
            let mut c = 0usize;
            for cell in row.children.iter() {
                let mut cell = match cell {
                    Flow::Box(b) if b.kind == Kind::TableCell => b.clone(),
                    _ => continue,
                };
                while c < ncols_guess && occupied[r][c] {
                    c += 1;
                }
                let cs = cell.colspan.clamp(1, ncols_guess - c);
                let rs = cell.rowspan.clamp(1, nrows - r);
                for rr in r..(r + rs) {
                    for cc in c..(c + cs) {
                        occupied[rr][cc] = true;
                    }
                }
                ncols = ncols.max(c + cs);
                cell.colspan = cs;
                cell.rowspan = rs;
                grid.push((r, c, cs, rs, cell));
                c += cs;
            }
        }
        let mut col_w = vec![0.0f32; ncols];

        // 2. 列宽：单列单元格直接取内容宽，跨列单元格只补差额
        let insets_x = |b: &LayoutBox| {
            b.style.padding.left + b.style.padding.right + b.style.border.left + b.style.border.right
        };
        if self.style.table_fixed {
            // table-layout: fixed —— 列宽不看内容，只认首行单元格声明的宽度；
            // 没写宽度的列平分剩余空间（与浏览器一致：表格总宽先定，再分给列）
            let mut declared_w = vec![None::<f32>; ncols];
            for (r, c, cs, _, cell) in &grid {
                if *r != 0 || *cs != 1 || *c >= ncols {
                    continue;
                }
                if let Some(w) =
                    resolve(cell.style.width, width, cell.style.font_size, ctx.root_font)
                {
                    declared_w[*c] = Some(w.max(0.0) + insets_x(cell));
                }
            }
            let fixed_sum: f32 = declared_w.iter().flatten().sum();
            let n_auto = declared_w.iter().filter(|w| w.is_none()).count();
            let each = if n_auto > 0 {
                ((width - fixed_sum).max(0.0)) / n_auto as f32
            } else {
                0.0
            };
            for c in 0..ncols {
                col_w[c] = declared_w[c].unwrap_or(each);
            }
        } else {
            for (_, c, cs, _, cell) in &grid {
                if *cs != 1 {
                    continue;
                }
                let w = max_content_width(cell, ctx) + insets_x(cell);
                if c < &ncols {
                    col_w[*c] = col_w[*c].max(w);
                }
            }
            for (_, c, cs, _, cell) in &grid {
                if *cs == 1 {
                    continue;
                }
                let need = max_content_width(cell, ctx) + insets_x(cell);
                let have: f32 = col_w[*c..(*c + *cs).min(ncols)].iter().sum();
                if need > have + 0.5 {
                    let add = (need - have) / (*cs as f32);
                    for k in *c..(*c + *cs).min(ncols) {
                        col_w[k] += add;
                    }
                }
            }
            let natural: f32 = col_w.iter().sum();
            if natural > 0.0 && width > natural + 0.5 {
                let k = width / natural;
                for w in col_w.iter_mut() {
                    *w *= k;
                }
            } else if natural <= 0.0 {
                let n = ncols as f32;
                for w in col_w.iter_mut() {
                    *w = width / n;
                }
            }
        }
        let total_w: f32 = col_w.iter().sum();
        let col_x = |c: usize, base: f32| -> f32 {
            base + col_w[..c.min(ncols)].iter().sum::<f32>()
        };

        // 3. 行高：先用第一遍布局量出自然高，再给跨行单元格补差额
        let mut row_h = vec![0.0f32; nrows];
        let mut cells: Vec<(usize, usize, usize, usize, LayoutBox)> = Vec::new();
        for (r, c, cs, rs, mut cell) in grid {
            let w: f32 = col_w[c..(c + cs).min(ncols)].iter().sum();
            let inner_w = (w - insets_x(&cell)).max(0.0);
            let h = cell.layout(col_x(c, x), 0.0, inner_w, ctx);
            if rs == 1 {
                row_h[r] = row_h[r].max(h + cell.border.top + cell.padding.top
                    + cell.border.bottom + cell.padding.bottom
                    + cell.margin.top + cell.margin.bottom);
            }
            cells.push((r, c, cs, rs, cell));
        }
        for (r, _, _, rs, cell) in &cells {
            if *rs == 1 {
                continue;
            }
            let h = cell.rect.h
                + cell.border.top
                + cell.padding.top
                + cell.border.bottom
                + cell.padding.bottom
                + cell.margin.top
                + cell.margin.bottom;
            let have: f32 = row_h[*r..(*r + *rs).min(nrows)].iter().sum();
            if h > have + 0.5 {
                let add = (h - have) / (*rs as f32);
                for k in *r..(*r + *rs).min(nrows) {
                    row_h[k] += add;
                }
            }
        }

        // 4. 第二遍：按最终列宽/行高重新布局并摆位，子盒坐标自然跟着走
        let rows_top = |r: usize, base: f32| -> f32 {
            base + row_h[..r.min(nrows)].iter().sum::<f32>()
        };
        let mut per_row: Vec<Vec<Flow>> = vec![Vec::new(); nrows];
        for (r, c, cs, rs, mut cell) in cells {
            let w: f32 = col_w[c..(c + cs).min(ncols)].iter().sum();
            let h: f32 = row_h[r..(r + rs).min(nrows)].iter().sum();
            let py = rows_top(r, y);
            let inner_w = (w - insets_x(&cell)).max(0.0);
            let dy = py - cell.border_box().y;
            if dy.abs() > 0.01 {
                shift_box(&mut cell, 0.0, dy);
            }
            cell.rect.w = inner_w;
            cell.rect.h = (h
                - cell.border.top
                - cell.padding.top
                - cell.border.bottom
                - cell.padding.bottom)
                .max(0.0);
            if self.style.border_collapse {
                // 相邻单元格共线：内部线只由左/上方格子画，避免 2px 双线
                cell.draw_edges = [r == 0, true, true, c == 0];
            }
            per_row[r].push(Flow::Box(cell));
        }

        let mut cy = y;
        let mut kept: Vec<Flow> = Vec::with_capacity(nrows);
        for (r, mut row) in rows.into_iter().enumerate() {
            row.children = std::mem::take(&mut per_row[r]);
            row.rect = Rect { x, y: cy, w: total_w, h: row_h[r] };
            cy += row_h[r];
            kept.push(Flow::Box(row));
        }
        self.children = kept;
        (cy - y).max(0.0)
    }


    /// 多列布局：`column-count: N`，把块级子项按自然高度尽量均匀地分到 N 栏，
    /// 每栏宽度 = (容器宽 - (N-1)*gap) / N；不做跨栏拆行（不把单个块劈开）。
    fn layout_multicol(
        &mut self,
        kids: Vec<Flow>,
        x: f32,
        y: f32,
        width: f32,
        ctx: &mut LayoutCtx,
    ) -> f32 {
        let n = self.style.column_count.clamp(1, 16);
        let gap = self
            .style
            .column_gap
            .or(if self.style.gap > 0.0 { Some(self.style.gap) } else { None })
            .unwrap_or(16.0);
        let col_w = ((width - gap * (n as f32 - 1.0)) / n as f32).max(1.0);
        // 顶层块 + 连续行内内容包成匿名块（和 grid 一样）
        let mut items: Vec<LayoutBox> = Vec::new();
        let mut anon: Vec<Flow> = Vec::new();
        let flush_anon = |anon: &mut Vec<Flow>, items: &mut Vec<LayoutBox>, style: &Rc<ComputedStyle>| {
            if anon.is_empty() || is_blank_group(anon) {
                anon.clear();
                return;
            }
            let mut st = (**style).clone();
            st.margin = Edges::default();
            st.margin_auto = [false; 2];
            st.width = Length::Auto;
            let mut w = empty_box(Kind::Block, Rc::new(st), None);
            w.children = std::mem::take(anon);
            items.push(w);
        };
        for k in kids {
            match k {
                Flow::Box(b) if b.is_block_level() => {
                    flush_anon(&mut anon, &mut items, &self.style);
                    items.push(b);
                }
                other => anon.push(other),
            }
        }
        flush_anon(&mut anon, &mut items, &self.style);
        if items.is_empty() {
            self.children.clear();
            return 0.0;
        }
        // P13：column-span: all —— 跨栏元素把多列内容切成若干段：每段独立分栏（按本段总高 / 栏数定目标高度），
        // 跨栏元素本身按整幅宽度排在两段之间。没有跨栏元素时就是原来的单一整段。
        let mut queue: std::collections::VecDeque<LayoutBox> = items.into();
        let mut out: Vec<Flow> = Vec::new();
        let mut cursor = 0.0f32; // 已排内容的总高
        loop {
            let mut seg: Vec<LayoutBox> = Vec::new();
            let mut span: Option<LayoutBox> = None;
            while let Some(it) = queue.pop_front() {
                if it.style.column_span_all {
                    span = Some(it);
                    break;
                }
                seg.push(it);
            }
            if seg.is_empty() && span.is_none() {
                break;
            }
            if !seg.is_empty() {
                // 先按栏宽量高
                let mut heights: Vec<f32> = Vec::with_capacity(seg.len());
                for it in seg.iter_mut() {
                    heights.push(it.layout(x, 0.0, col_w, ctx).max(0.0));
                }
                let total: f32 = heights.iter().sum();
                let target = (total / n as f32).ceil().max(1.0);
                // 贪心装栏：装不下就换下一栏（最后一栏不限高）；P5：break-before/after: column 强制换栏
                let mut col = 0usize;
                let mut cy = 0.0f32;
                let mut force_break = false;
                let base_y = y + cursor;
                let mut seg_bottom = 0.0f32;
                for (mut it, h) in seg.into_iter().zip(heights.into_iter()) {
                    let before = it.style.break_before_col;
                    let after = it.style.break_after_col;
                    if col < n - 1 && cy > 0.0 && (before || force_break || cy + h > target + 0.5) {
                        col += 1;
                        cy = 0.0;
                    }
                    force_break = after;
                    let fx = x + col as f32 * (col_w + gap);
                    let bb = it.border_box();
                    shift_box(&mut it, fx - bb.x, (base_y + cy) - bb.y);
                    cy += h;
                    seg_bottom = seg_bottom.max(cy);
                    out.push(Flow::Box(it));
                }
                cursor += seg_bottom;
            }
            if let Some(mut sp) = span {
                let h = sp.layout(x, 0.0, width, ctx).max(0.0);
                let bb = sp.border_box();
                shift_box(&mut sp, x - bb.x, (y + cursor) - bb.y);
                out.push(Flow::Box(sp));
                cursor += h;
            }
        }
        self.children = out;
        cursor
    }

    /// 网格布局（子集）：grid-template-columns 的 px / fr / auto 三种轨道，
    /// 子项按行优先顺序填格，行高取该行最高项，其余项拉伸到行高。
    fn layout_grid(&mut self, kids: Vec<Flow>, x: f32, y: f32, width: f32, ctx: &mut LayoutCtx) -> f32 {
        let mut items: Vec<LayoutBox> = Vec::new();
        let mut anon: Vec<Flow> = Vec::new();
        let flush_anon = |anon: &mut Vec<Flow>, items: &mut Vec<LayoutBox>, style: &Rc<ComputedStyle>| {
            if anon.is_empty() || is_blank_group(anon) {
                anon.clear();
                return;
            }
            let mut st = (**style).clone();
            st.margin = Edges::default();
            st.margin_auto = [false; 2];
            st.width = Length::Auto;
            let mut w = empty_box(Kind::Block, Rc::new(st), None);
            w.children = std::mem::take(anon);
            items.push(w);
        };
        for k in kids {
            match k {
                Flow::Box(b) if b.is_block_level() => {
                    flush_anon(&mut anon, &mut items, &self.style);
                    items.push(b);
                }
                other => anon.push(other),
            }
        }
        flush_anon(&mut anon, &mut items, &self.style);
        if items.is_empty() {
            self.children.clear();
            return 0.0;
        }

        let gap = self.style.grid_gap;
        // 先按容器宽度展开 `repeat(auto-fit, minmax(min, 1fr))`：能塞几列就几列
        let declared: Vec<Track> = if self.style.grid_cols.is_empty() {
            vec![Track::Fr(1.0)]
        } else {
            self.style.grid_cols.clone()
        };
        let mut cols: Vec<Track> = Vec::with_capacity(declared.len());
        // 哪些轨道来自 auto-fit（空轨道要塌陷），与 cols 一一对应
        let mut collapsible: Vec<bool> = Vec::with_capacity(declared.len());
        for t in declared {
            match t {
                Track::AutoFit { min, max_fr, collapse } => {
                    let unit = (min + gap).max(1.0);
                    let n = (((width + gap) / unit).floor() as usize).clamp(1, 64);
                    for _ in 0..n {
                        cols.push(Track::Fr(max_fr.max(0.01)));
                        collapsible.push(collapse);
                    }
                }
                Track::AutoFixed { w, collapse } => {
                    let unit = (w + gap).max(1.0);
                    let n = (((width + gap) / unit).floor() as usize).clamp(1, 64);
                    for _ in 0..n {
                        cols.push(Track::Fixed(w));
                        collapsible.push(collapse);
                    }
                }
                other => {
                    cols.push(other);
                    collapsible.push(false);
                }
            }
        }
        let ncol = cols.len();
        let gaps_w = gap * (ncol as f32 - 1.0).max(0.0);
        let fixed_total: f32 = cols
            .iter()
            .map(|t| match t {
                Track::Fixed(v) | Track::AutoFixed { w: v, .. } => *v,
                _ => 0.0,
            })
            .sum();
        let fr_total: f32 = cols
            .iter()
            .map(|t| if let Track::Fr(v) = t { *v } else { 0.0 })
            .sum();
        // ---- 每个子项的格位：命名区域 / 显式 grid-column / 自动放置 ----
        #[derive(Clone, Copy, Debug)]
        struct Cell {
            r0: usize,
            c0: usize,
            span_c: usize,
            span_r: usize,
        }
        let areas = self.style.grid_areas.clone();
        let resolve_line = |l: GridLine, total: usize| -> Option<usize> {
            match l {
                GridLine::Line(k) => {
                    let k = if k < 0 {
                        total as i32 + 1 + k
                    } else {
                        k
                    };
                    if k >= 1 {
                        Some((k as usize).saturating_sub(1))
                    } else {
                        None
                    }
                }
                _ => None,
            }
        };
        let mut req: Vec<Option<Cell>> = Vec::with_capacity(items.len());
        for it in &items {
            let st = &it.style;
            let mut cell = None;
            if let Some(name) = st.grid_area.as_ref().filter(|n| !n.is_empty()) {
                let (mut r0, mut c0, mut r1, mut c1) =
                    (usize::MAX, usize::MAX, 0usize, 0usize);
                for (r, row) in areas.iter().enumerate() {
                    for (c, v) in row.iter().enumerate() {
                        if v == name {
                            r0 = r0.min(r);
                            c0 = c0.min(c);
                            r1 = r1.max(r + 1);
                            c1 = c1.max(c + 1);
                        }
                    }
                }
                if r0 != usize::MAX {
                    cell = Some(Cell {
                        r0,
                        c0,
                        span_c: (c1 - c0).max(1),
                        span_r: (r1 - r0).max(1),
                    });
                }
            }
            if cell.is_none() {
                let cs = resolve_line(st.grid_col.0, ncol);
                let rs = resolve_line(st.grid_row.0, 0);
                if cs.is_some() || rs.is_some() {
                    let c0 = cs.unwrap_or(0).min(ncol - 1);
                    let span_c = match st.grid_col.1 {
                        GridLine::Line(k) => resolve_line(GridLine::Line(k), ncol)
                            .map(|e| e.saturating_sub(c0).max(1))
                            .unwrap_or(1),
                        GridLine::Span(k) => k.max(1) as usize,
                        GridLine::Auto => 1,
                    }
                    .min(ncol - c0);
                    let r0 = rs.unwrap_or(0);
                    let span_r = match st.grid_row.1 {
                        GridLine::Line(k) => resolve_line(GridLine::Line(k), 0)
                            .map(|e| e.saturating_sub(r0).max(1))
                            .unwrap_or(1),
                        GridLine::Span(k) => k.max(1) as usize,
                        GridLine::Auto => 1,
                    };
                    cell = Some(Cell { r0, c0, span_c, span_r });
                }
            }
            req.push(cell);
        }

        let mut occupied: Vec<Vec<bool>> = Vec::new();
        let mut cells: Vec<Cell> = vec![
            Cell {
                r0: 0,
                c0: 0,
                span_c: 1,
                span_r: 1
            };
            items.len()
        ];
        // 显式格位先占坑
        for (i, maybe) in req.iter().enumerate() {
            if let Some(c) = maybe {
                while occupied.len() < c.r0 + c.span_r {
                    occupied.push(vec![false; ncol]);
                }
                for r in c.r0..(c.r0 + c.span_r).min(occupied.len()) {
                    for cc in c.c0..(c.c0 + c.span_c).min(ncol) {
                        occupied[r][cc] = true;
                    }
                }
                cells[i] = *c;
            }
        }
        // 其余按行优先自动放置，跳过已占格
        let mut scan_r = 0usize;
        let mut scan_c = 0usize;
        for i in 0..items.len() {
            if req[i].is_some() {
                continue;
            }
            let st = &items[i].style;
            let span_c = match st.grid_col.1 {
                GridLine::Span(k) => (k.max(1) as usize).min(ncol),
                GridLine::Line(k) => resolve_line(GridLine::Line(k), ncol).unwrap_or(1).max(1).min(ncol),
                GridLine::Auto => 1,
            };
            let span_r = match st.grid_row.1 {
                GridLine::Span(k) => k.max(1) as usize,
                _ => 1,
            };
            loop {
                while occupied.len() < scan_r + span_r {
                    occupied.push(vec![false; ncol]);
                }
                if scan_c + span_c > ncol {
                    scan_c = 0;
                    scan_r += 1;
                    continue;
                }
                let free = (scan_r..scan_r + span_r).all(|r| {
                    (scan_c..scan_c + span_c).all(|c| !occupied[r][c])
                });
                if free {
                    for r in scan_r..scan_r + span_r {
                        for c in scan_c..scan_c + span_c {
                            occupied[r][c] = true;
                        }
                    }
                    cells[i] = Cell {
                        r0: scan_r,
                        c0: scan_c,
                        span_c,
                        span_r,
                    };
                    scan_c += span_c;
                    break;
                }
                scan_c += 1;
            }
        }

        // auto / min-content / max-content 轨道按内容测宽（只统计不跨列的项）
        let mut auto_w = vec![0.0f32; ncol];
        let mut min_w = vec![0.0f32; ncol];
        let mut max_w = vec![0.0f32; ncol];
        for (i, it) in items.iter().enumerate() {
            let cell = cells[i];
            if cell.span_c != 1 || cell.c0 >= ncol {
                continue;
            }
            match cols[cell.c0] {
                Track::Auto => {
                    auto_w[cell.c0] = auto_w[cell.c0].max(max_content_width(it, ctx).min(width));
                }
                Track::MinContent => {
                    min_w[cell.c0] = min_w[cell.c0].max(min_content_width(it, ctx).min(width));
                }
                Track::MaxContent => {
                    max_w[cell.c0] = max_w[cell.c0].max(max_content_width(it, ctx).min(width));
                }
                _ => {}
            }
        }
        let auto_total: f32 = auto_w.iter().sum::<f32>() + min_w.iter().sum::<f32>() + max_w.iter().sum::<f32>();
        let remain = (width - fixed_total - auto_total - gaps_w).max(0.0);
        let mut widths = vec![0.0f32; ncol];
        for (i, t) in cols.iter().enumerate() {
            widths[i] = match *t {
                Track::Fixed(v) | Track::AutoFixed { w: v, .. } => v,
                Track::Fr(v) => if fr_total > 0.0 { remain * v / fr_total } else { 0.0 },
                Track::Auto => auto_w[i],
                Track::MinContent => min_w[i],
                Track::MaxContent => max_w[i],
                Track::AutoFit { max_fr, .. } => {
                    if fr_total > 0.0 { remain * max_fr / fr_total } else { 0.0 }
                }
            };
        }
        // auto-fit：没有任何项占用的轨道塌陷为 0 宽，空间让给有内容的轨道
        let mut deadcol = vec![false; ncol];
        if collapsible.iter().any(|c| *c) {
            for c in 0..ncol {
                deadcol[c] = collapsible[c];
            }
            for i in 0..items.len() {
                let cell = cells[i];
                let c0 = cell.c0.min(ncol - 1);
                let c1 = (cell.c0 + cell.span_c).min(ncol);
                for c in c0..c1 {
                    deadcol[c] = false;
                }
            }
            let live = (0..ncol).filter(|c| !deadcol[*c]).count().max(1);
            if live < ncol {
                // 塌陷列的宽度与它两侧的间隙都释放，重新按 fr 分给有内容的轨道
                let live_gaps = gap * (live as f32 - 1.0);
                let used: f32 = (0..ncol)
                    .filter(|c| !deadcol[*c])
                    .map(|c| match cols[c] {
                        Track::Fixed(v) | Track::AutoFixed { w: v, .. } => v,
                        Track::Auto => auto_w[c],
                        Track::MinContent => min_w[c],
                        Track::MaxContent => max_w[c],
                        _ => 0.0,
                    })
                    .sum();
                let remain2 = (width - used - live_gaps).max(0.0);
                let mut wsum = 0.0f32;
                for c in 0..ncol {
                    if !deadcol[c] {
                        if let Track::Fr(v) = cols[c] {
                            wsum += v;
                        }
                    }
                }
                for c in 0..ncol {
                    if deadcol[c] {
                        widths[c] = 0.0;
                    } else if wsum > 0.0 {
                        if let Track::Fr(v) = cols[c] {
                            widths[c] = remain2 * v / wsum;
                        }
                    }
                }
                // auto-fit + 固定长度（repeat(auto-fit, 110px)）：剩余空间均分给有内容的轨道
                if wsum == 0.0 {
                    let live_fixed: Vec<usize> = (0..ncol)
                        .filter(|c| !deadcol[*c] && matches!(cols[*c], Track::AutoFixed { .. }))
                        .collect();
                    if !live_fixed.is_empty() {
                        let add = remain2 / live_fixed.len() as f32;
                        for c in live_fixed {
                            widths[c] += add;
                        }
                    }
                }
            }
        }
        // 列边界（含塌陷列两侧的 0 间隙），跨列项的宽度直接由边界相减得到
        let mut off = vec![0.0f32; ncol];
        let mut gapped = vec![0.0f32; ncol];
        let mut cursor = 0.0f32;
        let mut total_w = 0.0f32;
        for c in 0..ncol {
            off[c] = cursor;
            cursor += widths[c];
            total_w = cursor;
            if c + 1 < ncol {
                let g = if widths[c] <= 0.01 || widths[c + 1] <= 0.01 { 0.0 } else { gap };
                gapped[c] = g;
                cursor += g;
            }
        }

        let nrow = occupied.len().max(1);
        let mut row_h = vec![0.0f32; nrow];
        let mut heights = vec![0.0f32; items.len()];
        let mut placed: Vec<(usize, Cell, LayoutBox)> = Vec::with_capacity(items.len());
        for (i, mut it) in items.into_iter().enumerate() {
            let cell = cells[i];
            let c0 = cell.c0.min(ncol - 1);
            let span_c = cell.span_c.min(ncol - c0).max(1);
            let cx = x + off[c0];
            let gsum: f32 = (c0..c0 + span_c - 1)
                .map(|c| gapped.get(c).copied().unwrap_or(0.0))
                .sum();
            let w = (widths[c0..c0 + span_c].iter().sum::<f32>() + gsum).max(0.0);
            // P5：列方向 subgrid —— 把父网格这跨度的列轨道（固定宽度）注入子网格
            if it.style.grid_subgrid_cols {
                let mut st = (*it.style).clone();
                st.grid_cols = (c0..c0 + span_c).map(|c| Track::Fixed(widths[c])).collect();
                st.grid_gap = gap;
                st.grid_subgrid_cols = false;
                it.style = Rc::new(st);
            }
            let h = it.layout(cx, y, w, ctx);
            heights[i] = h;
            if cell.span_r == 1 && cell.r0 < nrow {
                row_h[cell.r0] = row_h[cell.r0].max(h);
            }
            placed.push((i, cell, it));
        }
        // 跨行项若比它覆盖的行加起来还高，把差额均摊进这些行
        for (i, cell, _) in &placed {
            if cell.span_r > 1 {
                let r0 = cell.r0.min(nrow.saturating_sub(1));
                let r1 = (cell.r0 + cell.span_r).min(nrow);
                if r1 > r0 {
                    let have: f32 = row_h[r0..r1].iter().sum::<f32>()
                        + gap * (r1 - r0 - 1) as f32;
                    if heights[*i] > have {
                        let extra = (heights[*i] - have) / (r1 - r0) as f32;
                        for r in r0..r1 {
                            row_h[r] += extra;
                        }
                    }
                }
            }
        }
        let mut tops = vec![0.0f32; nrow];
        let mut acc = y;
        for r in 0..nrow {
            tops[r] = acc;
            acc += row_h[r] + gap;
        }
        let align = self.style.align_items;
        let mut out: Vec<Flow> = Vec::with_capacity(placed.len());
        for (i, cell, mut it) in placed.into_iter() {
            let r0 = cell.r0.min(nrow - 1);
            let r1 = (cell.r0 + cell.span_r).min(nrow).max(r0 + 1);
            let cell_h = row_h[r0..r1].iter().sum::<f32>()
                + gap * (r1 - r0 - 1) as f32;
            let dy = tops[r0] - it.rect.y;
            if dy.abs() > 0.01 {
                shift_box(&mut it, 0.0, dy);
            }
            if align == AlignItems::Stretch {
                let target = cell_h
                    - it.margin.top
                    - it.margin.bottom
                    - it.border.top
                    - it.padding.top
                    - it.border.bottom
                    - it.padding.bottom;
                if target > it.rect.h {
                    it.rect.h = target;
                }
            } else if align == AlignItems::Center {
                shift_box(&mut it, 0.0, (cell_h - heights[i]) / 2.0);
            } else if align == AlignItems::End {
                shift_box(&mut it, 0.0, cell_h - heights[i]);
            }
            out.push(Flow::Box(it));
        }
        self.children = out;
        (acc - y - gap).max(0.0)
    }

    pub fn padding_box(&self) -> Rect {
        Rect {
            x: self.rect.x - self.padding.left,
            y: self.rect.y - self.padding.top,
            w: self.rect.w + self.padding.left + self.padding.right,
            h: self.rect.h + self.padding.top + self.padding.bottom,
        }
    }
}

#[derive(Clone, Debug)]
struct InlineItem {
    node: Option<crate::dom::NodeId>,
    text: String,
    style: Rc<ComputedStyle>,
    image: Option<(Rc<Bitmap>, f32, f32)>,
    atomic: Option<LayoutBox>,
    br: bool,
    space: f32,
}

/// 把绝对/固定定位的子元素从正常流里摘出来（它们稍后单独定位）
fn split_abs(kids: Vec<Flow>) -> (Vec<Flow>, Vec<Flow>) {
    let mut flow = Vec::with_capacity(kids.len());
    let mut abs = Vec::new();
    for k in kids {
        match &k {
            Flow::Box(b) if b.is_out_of_flow() => abs.push(k),
            _ => flow.push(k),
        }
    }
    (flow, abs)
}

/// 只含空白文本的分组不产生盒（HTML 里的缩进换行）
fn is_blank_group(g: &[Flow]) -> bool {
    g.iter().all(|f| match f {
        Flow::Box(b) => matches!(b.kind, Kind::Text) && b.text.trim().is_empty(),
        _ => true,
    })
}

fn collect_inline(b: &LayoutBox, out: &mut Vec<InlineItem>) {
    match b.kind {
        Kind::Text => out.push(InlineItem {
            node: b.node,
            text: b.text.clone(),
            style: b.style.clone(),
            image: None,
            atomic: None,
            br: false,
            space: 0.0,
        }),
        Kind::Break => out.push(InlineItem {
            node: b.node,
            text: String::new(),
            style: b.style.clone(),
            image: None,
            atomic: None,
            br: true,
            space: 0.0,
        }),
        Kind::Image => out.push(InlineItem {
            node: b.node,
            text: String::new(),
            style: b.style.clone(),
            image: None,
            atomic: Some(b.clone()),
            br: false,
            space: 0.0,
        }),
        _ if b.style.display == Display::InlineBlock => out.push(InlineItem {
            node: b.node,
            text: String::new(),
            style: b.style.clone(),
            image: None,
            atomic: Some(b.clone()),
            br: false,
            space: 0.0,
        }),
        _ => {
            // 行内盒的左右 margin 用占位间距近似
            if b.style.margin.left > 0.0 {
                out.push(InlineItem {
                    node: b.node,
                    text: String::new(),
                    style: b.style.clone(),
                    image: None,
                    atomic: None,
                    br: false,
                    space: b.style.margin.left,
                });
            }
            for f in &b.children {
                if let Flow::Box(c) = f {
                    collect_inline(c, out);
                }
            }
            if b.style.margin.right > 0.0 {
                out.push(InlineItem {
                    node: b.node,
                    text: String::new(),
                    style: b.style.clone(),
                    image: None,
                    atomic: None,
                    br: false,
                    space: b.style.margin.right,
                });
            }
        }
    }
}

/// 替换元素（<img>/<canvas>）尺寸：CSS width/height + HTML 宽高属性 + 固有宽高比。
/// 修复两个老问题：百分比宽高被按 0 基准解析成 0，以及只给一边尺寸时没有按图片
/// 宽高比推另一边（apple.com 的 hero 图 `width:auto; height:100%` 因此被拉成方块）。
/// 按 height / min-height / max-height 收口内容高度
fn clamp_height(style: &ComputedStyle, mut h: f32, cb_w: f32, cb_h: Option<f32>, font: f32, root: f32, v_extra: f32) -> f32 {
    let hbase = cb_h.unwrap_or(cb_w);
    let bb = style.border_box_sizing;
    let conv = |v: f32| if bb { (v - v_extra).max(0.0) } else { v };
    if let Some(exp) = resolve(style.height, hbase, font, root) {
        h = conv(exp).max(0.0);
    } else if let Some(r) = style.aspect_ratio {
        // height:auto 时由 aspect-ratio 和宽度反推高度
        let bw = if bb { cb_w + v_extra } else { cb_w };
        let bh = bw / r.max(0.01);
        h = if bb { (bh - v_extra).max(0.0) } else { bh.max(0.0) };
    }
    if let Some(maxh) = resolve(style.max_height, hbase, font, root) {
        h = h.min(conv(maxh).max(0.0));
    }
    if let Some(minh) = resolve(style.min_height, hbase, font, root) {
        h = h.max(conv(minh).max(0.0));
    }
    h.max(0.0)
}

fn replaced_size(b: &LayoutBox, cb_w: f32, cb_h: Option<f32>) -> (f32, f32) {
    let (iw, ih) = b
        .image
        .as_ref()
        .map(|i| (i.w as f32, i.h as f32))
        .unwrap_or((0.0, 0.0));
    let ratio = if ih > 0.0 && iw > 0.0 { iw / ih } else { 0.0 };
    let font = b.style.font_size;
    let root = 16.0;
    let w_spec = resolve(b.style.width, cb_w, font, root).or(b.attr_w);
    let h_pct = matches!(b.style.height, Length::Percent(_))
        || matches!(b.style.height, Length::Calc(c) if c.pct.abs() > 1e-6);
    let h_spec = match b.style.height {
        Length::Auto => b.attr_h,
        _ if h_pct && cb_h.is_none() => b.attr_h,
        l => resolve(l, cb_h.unwrap_or(cb_w), font, root).or(b.attr_h),
    };
    let (mut w, mut h) = match (w_spec, h_spec) {
        (Some(w), Some(h)) => (w, h),
        (Some(w), None) => (w, if ratio > 0.0 { w / ratio } else { w }),
        (None, Some(h)) => (if ratio > 0.0 { h * ratio } else { h }, h),
        (None, None) => (iw.max(b.attr_w.unwrap_or(0.0)), ih.max(b.attr_h.unwrap_or(0.0))),
    };
    // max-width 约束：高度还是 auto 时按比例一起缩，避免压扁
    if let Some(mw) = resolve(b.style.max_width, cb_w, font, root) {
        let mw = mw.max(0.0);
        if w > mw && mw > 0.0 {
            let k = mw / w;
            w = mw;
            if h_spec.is_none() {
                h *= k;
            }
        }
    }
    if let Some(minw) = resolve(b.style.min_width, cb_w, font, root) {
        let minw = minw.max(0.0);
        if w < minw {
            let k = if w > 0.0 { minw / w } else { 1.0 };
            w = minw;
            if h_spec.is_none() && ratio > 0.0 {
                h *= k;
            }
        }
    }
    (w.max(0.0), h.max(0.0))
}

fn image_size(b: &LayoutBox) -> (f32, f32) {
    replaced_size(b, 0.0, None)
}

fn image_size_old(b: &LayoutBox) -> (f32, f32) {
    let font = b.style.font_size;
    let w_spec = resolve(b.style.width, 0.0, font, 16.0).or(b.attr_w);
    let h_spec = resolve(b.style.height, 0.0, font, 16.0).or(b.attr_h);
    let (iw, ih) = b
        .image
        .as_ref()
        .map(|i| (i.w as f32, i.h as f32))
        .unwrap_or((0.0, 0.0));
    match (w_spec, h_spec) {
        (Some(w), Some(h)) => (w, h),
        (Some(w), None) => {
            let h = if iw > 0.0 { ih * w / iw } else { w };
            (w, h)
        }
        (None, Some(h)) => {
            let w = if ih > 0.0 { iw * h / ih } else { h };
            (w, h)
        }
        (None, None) => (iw, ih),
    }
}

fn is_cjk(c: char) -> bool {
    matches!(c as u32,
        0x1100..=0x11FF | 0x2E80..=0x303F | 0x3040..=0x30FF | 0x3400..=0x4DBF
        | 0x4E00..=0x9FFF | 0xAC00..=0xD7AF | 0xF900..=0xFAFF | 0xFE30..=0xFE4F
        | 0xFF00..=0xFFEF)
}

/// 切成可断行的词块：空白折叠、CJK 逐字、pre 保留换行。
fn split_words(text: &str, ws: WhiteSpace) -> Vec<String> {
    let mut words: Vec<String> = Vec::new();
    if ws == WhiteSpace::Pre {
        let mut cur = String::new();
        for c in text.chars() {
            if c == '\n' {
                if !cur.is_empty() {
                    words.push(std::mem::take(&mut cur));
                }
                words.push("\n".to_string());
            } else {
                cur.push(c);
            }
        }
        if !cur.is_empty() {
            words.push(cur);
        }
        return words;
    }
    let mut cur = String::new();
    let mut prev_space = false;
    for c in text.chars() {
        if c.is_whitespace() {
            if !cur.is_empty() {
                words.push(std::mem::take(&mut cur));
            }
            if !prev_space {
                words.push(" ".to_string());
            }
            prev_space = true;
            continue;
        }
        prev_space = false;
        if is_cjk(c) {
            if !cur.is_empty() {
                words.push(std::mem::take(&mut cur));
            }
            words.push(c.to_string());
        } else {
            cur.push(c);
        }
    }
    if !cur.is_empty() {
        words.push(cur);
    }
    words
}

fn flush_inline(
    items: &mut Vec<InlineItem>,
    out: &mut Vec<Flow>,
    y: &mut f32,
    content_x: f32,
    avail: f32,
    floats: &[Rect],
    ctx: &mut LayoutCtx,
) {
    if items.is_empty() {
        return;
    }
    let (lines, h) = layout_lines(items, content_x, *y, avail, floats, ctx);
    *y += h;
    for l in lines {
        out.push(Flow::Line(l));
    }
    items.clear();
}

fn finish_line(
    cur: &mut Vec<Run>,
    y: &mut f32,
    lines: &mut Vec<LineBox>,
    align: TextAlign,
    avail_w: f32,
    indent: f32,
    fonts: &mut Fonts,
) {
    if cur.is_empty() {
        return;
    }
    while let Some(last) = cur.last() {
        let is_space = match &last.kind {
            RunKind::Text(t) => t.ends_with(' '),
            _ => false,
        };
        if is_space {
            if let Some(last) = cur.last_mut() {
                if let RunKind::Text(t) = &mut last.kind {
                    let new_len = t.trim_end_matches(' ').len();
                    if new_len == 0 {
                        cur.pop();
                    } else {
                        let adv = fonts.text_width_w(
                            last.style.family,
                            last.style.font_size,
                            &t.clone()[new_len..],
                            last.style.font_weight,
                            last.style.font_style == FontStyle::Italic,
                        );
                        last.width -= adv;
                        t.truncate(new_len);
                        break;
                    }
                }
            }
        } else {
            break;
        }
    }
    if cur.is_empty() {
        return;
    }
    let mut max_ascent = 0.0f32;
    let mut max_descent = 0.0f32;
    let mut max_lh = 0.0f32;
    let mut max_img = 0.0f32;
    for r in cur.iter() {
        let s = &r.style;
        max_ascent = max_ascent.max(fonts.ascent(s.family, s.font_size, s.is_bold()));
        max_descent = max_descent.max(fonts.descent(s.family, s.font_size, s.is_bold()));
        max_lh = max_lh.max(s.line_height);
        if let RunKind::Image(_, h) = &r.kind {
            max_img = max_img.max(*h);
            // 替换元素按"整体坐在基线上"处理
            max_ascent = max_ascent.max(*h);
        }
        if let RunKind::Atomic(b) = &r.kind {
            let h = {
                let bx = b.borrow();
                let bb = bx.border_box();
                bx.margin.top + bb.h + bx.margin.bottom
            };
            max_img = max_img.max(h);
            max_ascent = max_ascent.max(h);
        }
    }
    let height = max_lh.max(max_ascent + max_descent).max(max_img);
    let leading = (height - max_ascent - max_descent).max(0.0);
    let baseline = *y + leading / 2.0 + max_ascent;
    let line_w: f32 = cur.last().map(|r| r.x + r.width).unwrap_or(0.0);
    let free = (avail_w - line_w).max(0.0);
    let offset = match align {
        TextAlign::Center => free / 2.0,
        TextAlign::Right => free,
        TextAlign::Left => 0.0,
    };
    // 原子盒的垂直对齐（默认按基线：外边距盒底边贴基线）
    for r in cur.iter_mut() {
        if let RunKind::Atomic(b) = &r.kind {
            let (va, dy) = {
                let bx = b.borrow();
                let mb_bottom = bx.border_box().bottom() + bx.margin.bottom;
                let mb_top = bx.border_box().y - bx.margin.top;
                let mb_h = mb_bottom - mb_top;
                let deltas = match bx.style.vertical_align {
                    crate::style::VerticalAlign::Top => *y - mb_top,
                    crate::style::VerticalAlign::Bottom => (*y + height) - mb_bottom,
                    crate::style::VerticalAlign::Middle => (*y + height / 2.0) - (mb_top + mb_h / 2.0),
                    crate::style::VerticalAlign::Baseline => baseline - mb_bottom,
                };
                (bx.style.vertical_align, deltas)
            };
            let _ = va;
            if dy.abs() > 0.01 {
                shift_box(&mut b.borrow_mut(), 0.0, dy);
            }
        }
    }
    if offset > 0.0 {
        for r in cur.iter_mut() {
            r.x += offset;
            if let RunKind::Atomic(b) = &r.kind {
                shift_box(&mut b.borrow_mut(), offset, 0.0);
            }
        }
    }
    lines.push(LineBox { y: *y, height, baseline, indent, runs: std::mem::take(cur) });
    *y += height;
}

/// 某条横带里被浮动元素让出来的左右间距（坐标相对内容盒左边）
fn float_insets(floats: &[Rect], x0: f32, y: f32, h: f32, avail: f32) -> (f32, f32) {
    let mut left = 0.0f32;
    let mut right = avail;
    for f in floats {
        if f.bottom() <= y + 0.5 || f.y >= y + h - 0.5 {
            continue;
        }
        // 按"浮动块中心在左半区还是右半区"判断浮动方向，避免 1px 边框误差
        if f.x + f.w / 2.0 <= x0 + avail / 2.0 {
            left = left.max(f.right() - x0);
        } else {
            right = right.min(f.x - x0);
        }
    }
    (left, (right - left).max(1.0))
}

fn layout_lines(
    items: &mut Vec<InlineItem>,
    content_x: f32,
    start_y: f32,
    avail: f32,
    floats: &[Rect],
    ctx: &mut LayoutCtx,
) -> (Vec<LineBox>, f32) {
    let mut lines: Vec<LineBox> = Vec::new();
    let mut cur: Vec<Run> = Vec::new();
    let mut cur_w = 0.0f32;
    let mut y = start_y;
    let avail_w = avail.max(1.0);
    let mut align = TextAlign::Left;
    // 当前行的浮动避让量
    let (i0, a0) = float_insets(
        floats,
        content_x,
        start_y,
        items.first().map(|i| i.style.line_height).unwrap_or(19.0),
        avail_w,
    );
    let mut indent = i0;
    let mut line_avail = a0;
    cur_w = indent;

    for item in items.iter() {
        align = item.style.text_align;
        if item.space > 0.0 {
            if !cur.is_empty() {
                cur_w += item.space;
            }
            continue;
        }
        if item.br {
            finish_line(&mut cur, &mut y, &mut lines, align, indent + line_avail, indent, ctx.fonts);
            y += item.style.line_height;
            let (i2, a2) = float_insets(floats, content_x, y, item.style.line_height, avail_w);
            indent = i2;
            line_avail = a2;
            cur_w = indent;
            continue;
        }
        if let Some(bx) = item.atomic.as_ref() {
            let mut bx = bx.clone();
            let avail_item = (line_avail).max(1.0);
            let lay_w = if bx.kind == Kind::Image {
                avail_item
            } else {
                resolve(bx.style.width, avail_item, bx.style.font_size, ctx.root_font)
                    .unwrap_or_else(|| max_content_width(&bx, ctx).min(avail_item).max(1.0))
            };
            let _ = bx.layout(content_x + cur_w + bx.margin.left, y, lay_w, ctx);
            let bb = bx.border_box();
            let mw = bx.margin.left + bb.w + bx.margin.right;
            if cur_w + mw > indent + line_avail + 0.5 && !cur.is_empty() {
                finish_line(&mut cur, &mut y, &mut lines, align, indent + line_avail, indent, ctx.fonts);
                let (i2, a2) = float_insets(floats, content_x, y, item.style.line_height, avail_w);
                indent = i2;
                line_avail = a2;
                cur_w = indent;
                let _ = bx.layout(content_x + cur_w + bx.margin.left, y, lay_w, ctx);
            }
            cur.push(Run {
                node: item.node,
                x: cur_w,
                width: mw,
                kind: RunKind::Atomic(std::rc::Rc::new(std::cell::RefCell::new(bx))),
                style: item.style.clone(),
            });
            cur_w += mw;
            continue;
        }
        if let Some((bmp, w, h)) = &item.image {
            let (w, h) = (*w, *h);
            if cur_w + w > indent + line_avail + 0.5 && !cur.is_empty() {
                finish_line(&mut cur, &mut y, &mut lines, align, indent + line_avail, indent, ctx.fonts);
                let (i2, a2) = float_insets(floats, content_x, y, item.style.line_height, avail_w);
                indent = i2;
                line_avail = a2;
                cur_w = indent;
            }
            cur.push(Run {
                node: item.node,
                x: cur_w,
                width: w,
                kind: RunKind::Image(bmp.clone(), h),
                style: item.style.clone(),
            });
            cur_w += w;
            continue;
        }
        for w in split_words(&item.text, item.style.white_space) {
            if w == "\n" {
                finish_line(&mut cur, &mut y, &mut lines, align, indent + line_avail, indent, ctx.fonts);
                let (i2, a2) = float_insets(floats, content_x, y, item.style.line_height, avail_w);
                indent = i2;
                line_avail = a2;
                cur_w = indent;
                continue;
            }
            let width = ctx.fonts.text_width_w(
                item.style.family,
                item.style.font_size,
                &w,
                item.style.font_weight,
                item.style.font_style == FontStyle::Italic,
            );
            if cur_w + width > indent + line_avail + 0.5 && !cur.is_empty() && w != " " {
                finish_line(&mut cur, &mut y, &mut lines, align, indent + line_avail, indent, ctx.fonts);
                let (i2, a2) = float_insets(floats, content_x, y, item.style.line_height, avail_w);
                indent = i2;
                line_avail = a2;
                cur_w = indent;
            }
            if w == " " && cur.is_empty() {
                continue;
            }
            let mut merged = false;
            if let Some(last) = cur.last_mut() {
                if Rc::ptr_eq(&last.style, &item.style) && matches!(last.kind, RunKind::Text(_)) {
                    if let RunKind::Text(t) = &mut last.kind {
                        t.push_str(&w);
                    }
                    last.width += width;
                    cur_w += width;
                    merged = true;
                }
            }
            if merged {
                continue;
            }
            cur.push(Run { node: item.node, x: cur_w, width, kind: RunKind::Text(w), style: item.style.clone() });
            cur_w += width;
        }
    }
    finish_line(&mut cur, &mut y, &mut lines, align, indent + line_avail, indent, ctx.fonts);
    ((lines), (y - start_y).max(0.0))
}

/// 绝对/固定定位的第二遍摆放：从最近的定位祖先（没有就用视口）算坐标。
pub fn place_absolutes(root: &mut LayoutBox, vw: f32, vh: f32, ctx: &mut LayoutCtx) {
    let vp = Rect { x: 0.0, y: 0.0, w: vw, h: vh };
    let mut stack: Vec<Rect> = Vec::new();
    walk_abs(root, &mut stack, vp, ctx);
}

fn walk_abs(b: &mut LayoutBox, stack: &mut Vec<Rect>, vp: Rect, ctx: &mut LayoutCtx) {
    let positioned = !matches!(b.style.position, Position::Static);
    if positioned {
        // 定位元素的 padding box 是其后代绝对定位的包含块
        stack.push(b.padding_box());
    }
    // 先收集本层的绝对定位子盒，再递归普通子盒
    let mut todo: Vec<LayoutBox> = Vec::new();
    let mut i = 0;
    while i < b.children.len() {
        let is_abs = matches!(&b.children[i], Flow::Box(c) if c.is_out_of_flow());
        if is_abs {
            if let Flow::Box(c) = b.children.remove(i) {
                todo.push(c);
            }
        } else {
            i += 1;
        }
    }
    for f in b.children.iter_mut() {
        if let Flow::Box(c) = f {
            walk_abs(c, stack, vp, ctx);
        }
    }
    for mut c in todo {
        let cb = if matches!(c.style.position, Position::Fixed) || stack.is_empty() {
            vp
        } else {
            *stack.last().unwrap()
        };
        let font = c.style.font_size;
        let root = ctx.root_font;
        let m = c.style.margin;
        let specified = resolve(c.style.width, cb.w, font, root);
        let left = resolve(c.style.offset[0], cb.w, font, root);
        let right = resolve(c.style.offset[2], cb.w, font, root);
        let top = resolve(c.style.offset[1], cb.h, font, root);
        let bottom = resolve(c.style.offset[3], cb.h, font, root);
        let cb_w = if specified.is_none() {
            match (left, right) {
                // left + right + width:auto stretches the border box across the containing block
                (Some(l), Some(r)) => (cb.w - l - r).max(1.0),
                _ => {
                    let shrink = (max_content_width(&c, ctx) + m.left + m.right).min(cb.w);
                    (shrink + m.left + m.right).max(1.0)
                }
            }
        } else {
            let w = specified.unwrap();
            (w + m.left + m.right + c.style.padding.left + c.style.padding.right + c.style.border.left + c.style.border.right).max(1.0)
        };
        let prev_cb_h = ctx.cb_h;
        ctx.cb_h = Some(cb.h);
        let _ = c.layout(0.0, 0.0, cb_w, ctx);
        ctx.cb_h = prev_cb_h;
        let bb = c.border_box();
        let tx = match (left, right) {
            (Some(l), _) => cb.x + l,
            (None, Some(r)) => cb.x + cb.w - r - bb.w,
            _ => cb.x,
        };
        let ty = match (top, bottom) {
            (Some(t), _) => cb.y + t,
            (None, Some(bo)) => cb.y + cb.h - bo - bb.h,
            _ => cb.y,
        };
        shift_box(&mut c, tx - bb.x, ty - bb.y);
        c.placed = true;
        // 它自己也可能有绝对定位后代，递归处理
        let mut inner: Vec<Rect> = Vec::new();
        walk_abs(&mut c, &mut inner, vp, ctx);
        b.children.push(Flow::Box(c));
    }
    if positioned {
        stack.pop();
    }
}

pub fn count_boxes(b: &LayoutBox) -> (usize, usize) {
    let mut boxes = 1;
    let mut lines = 0;
    for f in &b.children {
        match f {
            Flow::Box(c) => {
                let (cb, cl) = count_boxes(c);
                boxes += cb;
                lines += cl;
            }
            Flow::Line(_) => lines += 1,
        }
    }
    (boxes, lines)
}

pub fn tree_depth(b: &LayoutBox) -> usize {
    let mut d = 0;
    for f in &b.children {
        if let Flow::Box(c) = f {
            d = d.max(tree_depth(c));
        }
    }
    d + 1
}

pub fn dump(b: &LayoutBox, doc: &Doc, indent: usize, out: &mut String) {
    let pad = "  ".repeat(indent);
    let tag = b
        .node
        .and_then(|n| doc.tag(n).map(|t| t.to_string()))
        .unwrap_or_else(|| match b.kind {
            Kind::Text => "#text".to_string(),
            _ => "#box".to_string(),
        });
    let extra = match &b.kind {
        Kind::Text => format!(" \"{}\"", b.text.chars().take(40).collect::<String>()),
        _ => String::new(),
    };
    out.push_str(&format!(
        "{}{} [{:.0},{:.0} {:.0}x{:.0}] m{:.0}/{:.0}/{:.0}/{:.0} p{:.0}/{:.0}/{:.0}/{:.0}{}\n",
        pad,
        tag,
        b.rect.x,
        b.rect.y,
        b.rect.w,
        b.rect.h,
        b.margin.top,
        b.margin.right,
        b.margin.bottom,
        b.margin.left,
        b.padding.top,
        b.padding.right,
        b.padding.bottom,
        b.padding.left,
        extra
    ));
    for f in &b.children {
        match f {
            Flow::Box(c) => dump(c, doc, indent + 1, out),
            Flow::Line(l) => {
                let text: String = l
                    .runs
                    .iter()
                    .map(|r| match &r.kind {
                        RunKind::Text(t) => t.clone(),
                        RunKind::Image(_, _) => "[img]".to_string(),
                        RunKind::Atomic(_) => "[inline-block]".to_string(),
                    })
                    .collect();
                for r in &l.runs {
                    if let RunKind::Atomic(bx) = &r.kind {
                        dump(&bx.borrow(), doc, indent + 2, out);
                    }
                }
                out.push_str(&format!(
                    "{}  line [{:.0},{:.0} h{:.0} base{:.0}] \"{}\"\n",
                    pad,
                    l.runs.first().map(|r| r.x).unwrap_or(0.0),
                    l.y,
                    l.height,
                    l.baseline,
                    text.chars().take(60).collect::<String>()
                ));
            }
        }
    }
}

/// 一个盒子的"最大内容宽度"（不换行、不折行时的最小可能宽度之上的理想宽度）。

fn serialize_svg(doc: &Doc, id: NodeId, cur: &str) -> Option<String> {
    let mut out = String::new();
    fn walk(doc: &Doc, id: NodeId, cur: &str, out: &mut String) {
        match &doc.nodes[id].kind {
            crate::dom::NodeKind::Text(t) => out.push_str(t),
            crate::dom::NodeKind::Element(e) => {
                out.push('<');
                out.push_str(&e.name);
                for (k, v) in &e.attrs {
                    let val = v.replace("currentColor", cur).replace("currentcolor", cur);
                    let key = if k.eq_ignore_ascii_case("viewbox") { "viewBox" } else { k.as_str() };
                    out.push_str(&format!(" {}=\"{}\"", key, val.replace('"', "&quot;")));
                }
                out.push('>');
                for &c in &doc.nodes[id].children {
                    walk(doc, c, cur, out);
                }
                out.push_str("</");
                out.push_str(&e.name);
                out.push('>');
            }
            _ => {}
        }
    }
    if doc.tag(id) != Some("svg") {
        return None;
    }
    walk(doc, id, cur, &mut out);
    Some(out)
}

fn max_content_width(b: &LayoutBox, ctx: &mut LayoutCtx) -> f32 {
    // 测量发生在 layout() 之前，盒上的 padding/border 字段还是空的，必须查样式
    let extra = b.style.padding.left
        + b.style.padding.right
        + b.style.border.left
        + b.style.border.right;
    if b.kind != Kind::Text {
        if let Some(w) = b.style.width.resolve_px(0.0, b.style.font_size, ctx.root_font) {
            if w > 0.0 {
                return if b.style.border_box_sizing { w } else { w + extra };
            }
        }
    }
    match b.kind {
        Kind::Text => {
            let s = &b.style;
            ctx.fonts
                .text_width_w(s.family, s.font_size, &b.text, s.font_weight, s.font_style == FontStyle::Italic)
                + extra
        }
        Kind::Image => b
            .attr_w
            .or_else(|| b.image.as_ref().map(|i| i.w as f32))
            .unwrap_or(0.0)
            + extra,
        Kind::Block | Kind::TableCell => {
            let all_inline = b.children.iter().all(|c| match c {
                Flow::Box(child) => {
                    matches!(child.kind, Kind::Text | Kind::Inline | Kind::Image | Kind::Break)
                }
                Flow::Line(_) => true,
            });
            if all_inline {
                let mut w = 0.0f32;
                for c in &b.children {
                    if let Flow::Box(child) = c {
                        w += max_content_width(child, ctx);
                    }
                }
                return w + extra;
            }
            let mut w = 0.0f32;
            for c in &b.children {
                match c {
                    Flow::Box(child) => {
                        w = w.max(
                            max_content_width(child, ctx)
                                + child.style.margin.left
                                + child.style.margin.right,
                        )
                    }
                    Flow::Line(_) => {}
                }
            }
            w + extra
        }
        Kind::Inline => {
            let mut w = 0.0f32;
            for c in &b.children {
                if let Flow::Box(child) = c {
                    w += max_content_width(child, ctx);
                }
            }
            w + extra
        }
        Kind::Table => table_natural_width(b, ctx) + extra,
        Kind::Flex => {
            let mut w = 0.0f32;
            let mut gap = 0.0f32;
            for c in &b.children {
                if let Flow::Box(child) = c {
                    w += max_content_width(child, ctx);
                    gap = b.style.gap;
                }
            }
            w + gap * (b.children.len() as f32 - 1.0).max(0.0) + extra
        }
        _ => 0.0,
    }
}

/// 最小内容宽（min-content）：行内内容取最长不可断词宽（CJK 逐字），块内容取子块最大值。
/// 用于 grid 的 `min-content` 轨道。
fn min_content_width(b: &LayoutBox, ctx: &mut LayoutCtx) -> f32 {
    let extra = b.style.padding.left
        + b.style.padding.right
        + b.style.border.left
        + b.style.border.right;
    match b.kind {
        Kind::Text => {
            let s = &b.style;
            let mut w = 0.0f32;
            for word in b.text.split_whitespace() {
                w = w.max(ctx.fonts.text_width_w(
                    s.family,
                    s.font_size,
                    word,
                    s.font_weight,
                    s.font_style == FontStyle::Italic,
                ));
            }
            if w <= 0.0 {
                w = ctx.fonts.text_width_w(
                    s.family,
                    s.font_size,
                    &b.text,
                    s.font_weight,
                    s.font_style == FontStyle::Italic,
                );
            }
            w + extra
        }
        Kind::Image => b
            .attr_w
            .or_else(|| b.image.as_ref().map(|i| i.w as f32))
            .unwrap_or(0.0)
            + extra,
        Kind::Block | Kind::TableCell => {
            let mut w = 0.0f32;
            let mut inline_w = 0.0f32;
            let mut has_inline = false;
            for c in &b.children {
                if let Flow::Box(child) = c {
                    match child.kind {
                        Kind::Text => {
                            has_inline = true;
                            inline_w = inline_w.max(min_content_width(child, ctx));
                        }
                        Kind::Inline | Kind::Image | Kind::Break => {
                            has_inline = true;
                            inline_w += min_content_width(child, ctx);
                        }
                        _ => {
                            w = w.max(
                                min_content_width(child, ctx)
                                    + child.style.margin.left
                                    + child.style.margin.right,
                            );
                        }
                    }
                }
            }
            if has_inline {
                w = w.max(inline_w);
            }
            w + extra
        }
        Kind::Inline => {
            let mut w = 0.0f32;
            for c in &b.children {
                if let Flow::Box(child) = c {
                    w = w.max(min_content_width(child, ctx));
                }
            }
            w + extra
        }
        Kind::Flex => {
            let mut w = 0.0f32;
            for c in &b.children {
                if let Flow::Box(child) = c {
                    w += min_content_width(child, ctx);
                }
            }
            w + b.style.gap * (b.children.len() as f32 - 1.0).max(0.0) + extra
        }
        Kind::Table => table_natural_width(b, ctx) + extra,
        _ => 0.0,
    }
}

/// 表格的自然宽度 = 各列最大内容宽之和。
fn table_natural_width(b: &LayoutBox, ctx: &mut LayoutCtx) -> f32 {
    let mut col_w: Vec<f32> = Vec::new();
    fn walk<'a>(b: &'a LayoutBox, rows: &mut Vec<&'a LayoutBox>) {
        for c in &b.children {
            if let Flow::Box(cb) = c {
                if cb.kind == Kind::TableRow {
                    rows.push(cb);
                } else if cb.kind != Kind::TableCell {
                    walk(cb, rows);
                }
            }
        }
    }
    let mut rows: Vec<&LayoutBox> = Vec::new();
    walk(b, &mut rows);
    for row in rows {
        let mut j = 0usize;
        for c in &row.children {
            if let Flow::Box(cell) = c {
                if cell.kind != Kind::TableCell {
                    continue;
                }
                let w = max_content_width(cell, ctx);
                if j >= col_w.len() {
                    col_w.push(w);
                } else {
                    col_w[j] = col_w[j].max(w);
                }
                j += 1;
            }
        }
    }
    col_w.iter().sum()
}

/// 平移一个盒及其子树（flex 的交叉轴对齐用）。
fn shift_box(b: &mut LayoutBox, dx: f32, dy: f32) {
    b.rect.x += dx;
    b.rect.y += dy;
    for f in b.children.iter_mut() {
        match f {
            Flow::Box(c) => shift_box(c, dx, dy),
            Flow::Line(l) => {
                l.y += dy;
                l.baseline += dy;
                // 行内原子盒（inline-block / 行内图片等）的 rect 是绝对坐标，
                // 外层 flex 居中、相对偏移等整体平移父盒时，必须同步平移它，
                // 否则原子盒会留在布局早期的临时坐标上（Apple 首页 logo 错位叠字）。
                for run in l.runs.iter_mut() {
                    if let RunKind::Atomic(ab) = &run.kind {
                        // 布局阶段单线程持有 &mut LayoutBox；Cell 没有活跃借用。
                        let bx: &mut LayoutBox = unsafe { &mut *(ab.as_ptr() as *mut LayoutBox) };
                        shift_box(bx, dx, dy);
                    }
                }
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::css::Stylesheet;
    use crate::html;

    fn layout_with(src: &str, css: &str, vw: f32) -> LayoutBox {
        let doc = html::parse(src);
        let ua = Stylesheet::parse(crate::style::UA_CSS);
        let author = Stylesheet::parse(css);
        let styles = crate::style::compute_tree(&doc, &[ua, author], vw, 600.0);
        let mut fonts = crate::font::Fonts::load_default();
        let images: HashMap<NodeId, Rc<Bitmap>> = HashMap::new();
        let root = doc.find_tag("body").unwrap();
        let mut b = LayoutBox::build(&doc, root, &styles, &images, None).unwrap();
        let mut ctx = LayoutCtx { fonts: &mut fonts, root_font: 16.0, floats: Vec::new(), cb_h: None };
        b.layout(0.0, 0.0, vw, &mut ctx);
        b
    }

    fn kids(b: &LayoutBox) -> Vec<(f32, f32, f32, f32)> {
        b.children
            .iter()
            .filter_map(|f| match f {
                Flow::Box(c) => Some((c.rect.x, c.rect.y, c.rect.w, c.rect.h)),
                _ => None,
            })
            .collect()
    }

    #[test]
    fn grid_named_areas() {
        let b = layout_with(
            "<body><div class='g'><div class='h'>h</div><div class='s'>s</div><div class='m'>m</div></div></body>",
            ".g{display:grid;grid-template-columns:1fr 1fr;grid-template-areas:'h h' 's m';grid-gap:10px}\
             .h{grid-area:h}.s{grid-area:s}.m{grid-area:m}",
            600.0,
        );
        let g = &b.children[0];
        let Flow::Box(g) = g else { panic!() };
        let k = kids(g);
        assert_eq!(k.len(), 3);
        let (hx, hy, hw, _) = k[0];
        let (sx, sy, _, _) = k[1];
        let (mx, my, _, _) = k[2];
        assert!((hx - sx).abs() < 1.0, "header 与 side 同左边界");
        assert!(hw > 500.0, "header 跨两列，宽 {hw}");
        assert!(my > hy + 10.0, "side/main 在第二行");
        assert!((mx - sx) > 200.0, "main 在右列，x={mx} vs {sx}");
        assert!((sy - my).abs() < 1.0, "同一行");
    }

    #[test]
    fn grid_column_span() {
        let b = layout_with(
            "<body><div class='g'><div class='a'>a</div><div class='b'>b</div><div class='c'>c</div></div></body>",
            ".g{display:grid;grid-template-columns:repeat(3,1fr);grid-gap:10px}\
             .b{grid-column:2 / 4}",
            600.0,
        );
        let Flow::Box(g) = &b.children[0] else { panic!() };
        let k = kids(g);
        assert_eq!(k.len(), 3);
        let (ax, ay, aw, _) = k[0];
        let (bx, by, bw, _) = k[1];
        // b 跨 2、3 列
        assert!(bx > ax + aw, "b 从第 2 列开始");
        assert!(bw > aw * 1.8, "b 跨两列宽 {bw} vs {aw}");
        assert!((by - ay).abs() < 1.0, "同一行");
        // c 自动落到第二行
        let (cx, cy, _, _) = k[2];
        assert!(cy > ay + 5.0, "c 换行 y={cy}");
        assert!((cx - ax).abs() < 1.0);
    }

    #[test]
    fn grid_autofill_and_autofit() {
        let html = "<body><div class='g'><div>1</div><div>2</div><div>3</div><div>4</div><div>5</div></div></div></body>";
        let b = layout_with(
            html,
            ".g{display:grid;grid-template-columns:repeat(auto-fill,minmax(150px,1fr));grid-gap:10px}",
            600.0,
        );
        let Flow::Box(g) = &b.children[0] else { panic!() };
        let k = kids(g);
        // body 有 8px 默认 margin：可用 584，(584+10)/(150+10)=3.7 → 3 列，(584-20)/3≈188
        assert!((k[0].2 - 188.0).abs() < 3.0, "每列约 188，实际 {}", k[0].2);
        assert!((k[3].1 - k[0].1).abs() > 5.0, "第 4 个换行");
    }

    #[test]
    fn grid_autofit_collapses_empty_tracks() {
        let b = layout_with(
            "<body><div class='g'><div>1</div></div></div></body>",
            ".g{display:grid;grid-template-columns:repeat(auto-fit,minmax(150px,1fr));grid-gap:10px}",
            600.0,
        );
        let Flow::Box(g) = &b.children[0] else { panic!() };
        let k = kids(g);
        assert_eq!(k.len(), 1);
        let (x, _, w, _) = k[0];
        assert!((x - 8.0).abs() < 1.0, "从容器左边开始，x={x}");
        assert!((w - 584.0).abs() < 2.0, "空轨道塌陷，占满 584，实际 {w}");
    }

    fn rows_of(b: &LayoutBox) -> Vec<LayoutBox> {
        b.children
            .iter()
            .filter_map(|f| match f {
                Flow::Box(c) if c.kind == Kind::TableRow => Some(c.clone()),
                _ => None,
            })
            .collect()
    }

    #[test]
    fn table_layout_fixed() {
        let b = layout_with(
            "<body><table><tr><td class='a'>x</td><td>longer text here</td></tr></table></body>",
            "table{width:300px;table-layout:fixed;border-collapse:collapse}td{padding:0px;border:0px}.a{width:60px}",
            600.0,
        );
        let Flow::Box(t) = &b.children[0] else { panic!() };
        let rows = rows_of(t);
        let cells: Vec<LayoutBox> = rows[0]
            .children
            .iter()
            .filter_map(|f| match f {
                Flow::Box(c) => Some(c.clone()),
                _ => None,
            })
            .collect();
        assert_eq!(cells.len(), 2);
        let w0 = cells[0].border_box().w;
        let w1 = cells[1].border_box().w;
        // UA 给 td 留了 1px padding：width:60px 是内容宽，边框盒 = 62px；余下给第二列
        assert!((w0 - 62.0).abs() < 1.5, "首列应听首行声明的 60px(+2px padding)，实际 {w0}");
        assert!((w1 - 238.0).abs() < 1.5, "第二列平分剩余空间，实际 {w1}");
        assert!((w0 + w1 - 300.0).abs() < 1.0, "两列合计应等于表格宽 300");
        // 第二列内容 "longer text here" 的自然宽不会被拿来定列宽（否则列宽会按文字撑开）
        assert!(w1 > 200.0);
    }

    #[test]
    fn multicol_two_columns() {
        let b = layout_with(
            "<body><div class='c'><div class='i'></div><div class='i'></div><div class='i'></div><div class='i'></div></div></body>",
            ".c{width:110px;column-count:2;column-gap:10px}.i{height:20px;background:#888}",
            600.0,
        );
        let Flow::Box(c) = &b.children[0] else { panic!() };
        let k = kids(c);
        assert_eq!(k.len(), 4);
        let (x0, y0, w0, _) = k[0];
        assert!((w0 - 50.0).abs() < 1.0, "栏宽应为 (110-10)/2=50，实际 {w0}");
        assert!((k[1].0 - x0).abs() < 0.5, "第二块同栏");
        assert!(k[1].1 > y0 + 19.0, "第二块在第一块下方");
        let (x2, y2, _, _) = k[2];
        assert!((x2 - (x0 + 60.0)).abs() < 1.0, "第三块进第二栏 x={x2}");
        assert!((y2 - y0).abs() < 1.0, "第二栏从顶部重新开始 y={y2}");
    }

    #[test]
    fn table_border_collapse() {
        let b = layout_with(
            "<body><table><tr><td>a</td><td>b</td></tr><tr><td>c</td><td>d</td></tr></table></body>",
            "td{border:1px solid #000;padding:4px}",
            600.0,
        );
        let Flow::Box(t) = &b.children[0] else { panic!() };
        assert!(t.style.border_collapse, "UA 里 table 默认 collapse");
        let rows = rows_of(t);
        assert_eq!(rows.len(), 2);
        let cells: Vec<LayoutBox> = rows
            .iter()
            .flat_map(|r| {
                r.children.iter().filter_map(|f| match f {
                    Flow::Box(c) if c.kind == Kind::TableCell => Some(c.clone()),
                    _ => None,
                })
            })
            .collect();
        assert_eq!(cells.len(), 4);
        // 角上：全画；内部：只画右/下
        assert_eq!(cells[0].draw_edges, [true, true, true, true]);
        assert_eq!(cells[1].draw_edges, [true, true, true, false]);
        assert_eq!(cells[2].draw_edges, [false, true, true, true]);
        assert_eq!(cells[3].draw_edges, [false, true, true, false]);
        // 相邻格边框相切，不能留缝也不能重叠出 2px
        let (r0, r1) = (&rows[0], &rows[1]);
        let c0 = match &r0.children[0] { Flow::Box(x) => x.clone(), _ => panic!() };
        let c1 = match &r1.children[0] { Flow::Box(x) => x.clone(), _ => panic!() };
        assert!(
            (c0.border_box().bottom() - c1.border_box().y).abs() < 0.5,
            "上下相邻边框贴合"
        );
    }
}


/// 粘性定位求解：在已布局好的树上，按当前滚动偏移把 sticky 盒子吸附到父容器内。
/// 语义（简化版 CSS）：元素在滚动过程中 y 不小于 `scroll_y + top`，
/// 且不得超出父容器的内容下边界。
pub fn apply_sticky(root: &mut LayoutBox, scroll_y: f32) {
    fn walk(b: &mut LayoutBox, scroll_y: f32, parent_bottom: Option<f32>) {
        if b.style.position == Position::Sticky {
            let bb = b.border_box();
            let font = b.style.font_size;
            if let Some(top) = resolve(b.style.offset[1], bb.h, font, font) {
                let mut ty = (scroll_y + top).max(bb.y);
                if let Some(pb) = parent_bottom {
                    ty = ty.min((pb - bb.h).max(bb.y));
                }
                if (ty - bb.y).abs() > 0.01 {
                    shift_box(b, 0.0, ty - bb.y);
                }
            }
        }
        let pb = b.border_box().bottom();
        let _ = pb;
        let bottom = Some(b.border_box().bottom());
        for f in b.children.iter_mut() {
            if let Flow::Box(c) = f {
                walk(c, scroll_y, bottom);
            }
        }
    }
    let bottom = root.border_box().bottom();
    let _ = bottom;
    walk(root, scroll_y, None);
}
