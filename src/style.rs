//! 样式层：UA 默认样式表 + 作者样式表 + 行内 style 的层叠，产出计算样式。

use std::collections::HashMap;
use std::rc::Rc;

use crate::css::{self, Color, Length, Rule, Stylesheet};
use crate::dom::{Doc, NodeId};

pub const UA_CSS: &str = r#"
html { display: block }
head, script, style, title, meta, link, base, noscript, template, param { display: none }
body { display: block; margin: 8px }
div, section, article, header, footer, nav, main, aside, figure, figcaption, form, fieldset,
address, center, details, summary, blockquote, dl, dt, dd, ul, ol, li, table, tr, td, th,
h1, h2, h3, h4, h5, h6, p, pre, hr { display: block }
li { display: list-item }
span, a, b, strong, i, em, u, s, strike, small, big, sub, sup, code, kbd, samp, tt, cite, var,
abbr, label, font, mark, q, br, img, wbr { display: inline }
p { margin: 1em 0 }
h1 { font-size: 2em; font-weight: bold; margin: 0.67em 0 }
h2 { font-size: 1.5em; font-weight: bold; margin: 0.83em 0 }
h3 { font-size: 1.17em; font-weight: bold; margin: 1em 0 }
h4 { font-size: 1em; font-weight: bold; margin: 1.33em 0 }
h5 { font-size: 0.83em; font-weight: bold; margin: 1.67em 0 }
h6 { font-size: 0.67em; font-weight: bold; margin: 2.33em 0 }
b, strong { font-weight: bold }
i, em, cite, var { font-style: italic }
code, kbd, samp, tt, pre { font-family: monospace }
pre { white-space: pre; margin: 1em 0 }
ul, ol { margin: 1em 0; padding-left: 40px }
ol { list-style-type: decimal }
ul { list-style-type: disc }
dl { margin: 1em 0 }
dd { margin-left: 40px }
blockquote { margin: 1em 40px }
hr { border-top: 1px solid #999999; margin: 0.5em 0 }
a[href] { color: #0000ee; text-decoration: underline }
center { text-align: center }
small { font-size: 0.83em }
big { font-size: 1.17em }
sub { font-size: 0.83em }
sup { font-size: 0.83em }
table { display: table; border-collapse: collapse; border-spacing: 0 }
tr { display: table-row }
td, th { display: table-cell }
td, th { padding: 1px; vertical-align: top }
th { font-weight: bold; text-align: center }
table, td, th { border-color: #808080 }
input, button, select, textarea { border: 1px solid #767676; padding: 2px 6px; background-color: #efefef; color: #14181f }
input, select, textarea { display: inline-block; font-size: 13px; line-height: 1.3 }
input { width: 180px; height: 22px; padding: 2px 6px; white-space: nowrap }
input[type="checkbox"], input[type="radio"] { width: 14px; height: 14px; padding: 0; text-align: center }
input[type="submit"], input[type="button"], input[type="reset"] { width: auto; padding: 4px 12px; height: auto; background-color: #e8e8e8; border-radius: 4px }
input[type="hidden"], input[type="file"] { width: auto }
textarea { width: 240px; min-height: 58px; white-space: pre-wrap; padding: 4px 6px }
select { width: 160px; height: 24px; padding: 2px 4px }
button { display: inline-block; padding: 4px 12px; border: 1px solid #5a5a5a; border-radius: 4px; background-color: #e8e8e8; text-align: center; font-size: 13px }
iframe { display: inline-block; width: 300px; height: 150px; border: 2px solid #888888 }
#onyx-toolbar { display: none }
/* P1: shadow host defaults to block so shadow tree lays out like a component box */
[data-prism-shadow-host] { display: block }
/* P5: <slot> is transparent (display: contents) so assigned nodes participate in the host layout */
slot { display: contents }
"#;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Display {
    Inline,
    Block,
    InlineBlock,
    ListItem,
    None,
    Table,
    TableRow,
    TableCell,
    Flex,
    Grid,
    /// display: contents —— 盒子本身不生成，子节点直接参与父级布局（<slot> 默认值）
    Contents,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum FontStyle {
    Normal,
    Italic,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Family {
    Sans,
    Serif,
    Mono,
    /// 由 `@font-face` 注册的自定义字体（槽位序号）
    Custom(u16),
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Default)]
pub enum VerticalAlign {
    #[default]
    Baseline,
    Top,
    Middle,
    Bottom,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Default)]
pub enum TextAlign {
    #[default]
    Left,
    Center,
    Right,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum WhiteSpace {
    Normal,
    Pre,
}

#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub struct Edges {
    pub top: f32,
    pub right: f32,
    pub bottom: f32,
    pub left: f32,
}

impl Edges {
    fn set(&mut self, t: f32, r: f32, b: f32, l: f32) {
        self.top = t;
        self.right = r;
        self.bottom = b;
        self.left = l;
    }
}

#[derive(Clone, Copy, Debug, PartialEq)]
pub enum LineHeightSpec {
    Normal,
    Number(f32),
    Length(Length),
}

/// `animation` 简写的解析结果（只保留渲染需要的信息）
#[derive(Clone, Debug, PartialEq)]
pub struct AnimSpec {
    pub name: String,
    pub duration_ms: f32,
    pub delay_ms: f32,
    /// 负数表示无限循环
    pub iterations: f32,
    pub linear: bool,
    /// 0 normal / 1 reverse / 2 alternate / 3 alternate-reverse
    pub direction: u8,
    /// 0 none / 1 forwards / 2 backwards / 3 both
    pub fill_mode: u8,
    /// 0 表示连续；n 表示 `steps(n)`
    pub steps: u16,
}

impl Default for AnimSpec {
    fn default() -> Self {
        AnimSpec {
            name: String::new(),
            duration_ms: 0.0,
            delay_ms: 0.0,
            iterations: 1.0,
            linear: false,
            direction: 0,
            fill_mode: 0,
            steps: 0,
        }
    }
}

#[derive(Clone, Debug)]
pub struct ComputedStyle {
    pub display: Display,
    pub color: Color,
    pub background: Color,
    pub font_size: f32,
    pub font_weight: u16,
    pub font_style: FontStyle,
    pub family: Family,
    pub line_height: f32,
    pub text_align: TextAlign,
    pub white_space: WhiteSpace,
    pub underline: bool,
    pub margin: Edges,
    pub margin_auto: [bool; 2],
    /// 继承下来的自定义属性（--x），`var()` 从这里取值
    pub vars: std::sync::Arc<std::collections::HashMap<String, String>>,
    pub padding: Edges,
    pub border: Edges,
    pub border_colors: [Color; 4],
    pub width: Length,
    pub height: Length,
    pub min_width: Length,
    pub max_width: Length,
    pub min_height: Length,
    pub max_height: Length,
    /// box-sizing: border-box（宽高含 padding/border）
    pub border_box_sizing: bool,
    /// overflow 非 visible：把子树绘制裁剪到 padding box 内
    pub overflow_clip: bool,
    pub line_height_spec: LineHeightSpec,
    pub list_style: ListStyle,
    pub border_radius: f32,
    /// table 的 border-collapse: collapse（相邻边共享一条线）
    pub border_collapse: bool,
    /// table-layout: fixed（列宽只看首行单元格的显式宽度，不看内容）
    pub table_fixed: bool,
    /// perspective 属性（父容器给 3D 子元素的透视距离，CSS px）
    pub perspective: Option<f32>,
    /// 多列布局：column-count（0/1 = 不分列）
    pub column_count: usize,
    /// column-gap（None 用默认 16px，或复用 gap）
    pub column_gap: Option<f32>,
    /// transition 的时长（毫秒），None 表示没声明
    pub transition_ms: Option<f32>,
    /// 过渡缓动：0=linear 1=ease 2=ease-in 3=ease-out 4=ease-in-out 5=三次贝塞尔([4])
    pub transition_ease: (u8, [f32; 4]),
    pub flex_dir: FlexDir,
    pub justify: Justify,
    pub align_items: AlignItems,
    pub flex_grow: f32,
    pub flex_basis: Length,
    pub gap: f32,
    // ---- 定位与层叠
    pub position: Position,
    pub z_index: i32,
    pub opacity: f32,
    pub offset: [Length; 4], // left, top, right, bottom
    // ---- 浮动
    pub float_side: FloatSide,
    // ---- 弹性换行 / 收缩
    pub flex_wrap: bool,
    pub vertical_align: VerticalAlign,
    pub flex_shrink: f32,
    // ---- 网格
    pub grid_cols: Vec<Track>,
    pub grid_rows: Vec<Track>,
    pub grid_gap: f32,
    /// grid-row / grid-column 的起止线
    pub grid_row: (GridLine, GridLine),
    pub grid_col: (GridLine, GridLine),
    /// grid-area 的名字（对应 grid-template-areas）
    pub grid_area: Option<String>,
    /// grid-template-areas 展开成 行×列 的名字矩阵，空串代表空位
    pub grid_areas: Vec<Vec<String>>,
    // ---- 变换
    pub transform: Transform2D,
    // ---- 滤镜（filter: brightness(1.2) blur(4px) ...）与 flex order
    pub filters: Vec<FilterOp>,
    pub order: i32,
    /// CSS `aspect-ratio: 16/10`（宽 / 高）
    pub aspect_ratio: Option<f32>,
    /// `-webkit-text-stroke-width` / color
    pub text_stroke_width: f32,
    pub text_stroke_color: css::Color,
    // ---- P5：backdrop-filter / mask / 分片控制 / subgrid
    /// `backdrop-filter: blur(...)` 作用在元素背后的已绘制像素上
    pub backdrop_filters: Vec<FilterOp>,
    /// `mask-image: linear-gradient(...)|radial-gradient(...)`（按 alpha 通道遮罩图层）
    pub mask_image: Option<Gradient>,
    /// `break-inside: avoid`（多列布局里保持整块不拆）
    pub break_inside_avoid: bool,
    /// `break-before: column` —— 强制从新的一栏开始
    pub break_before_col: bool,
    /// `break-after: column` —— 本项之后另起一栏
    pub break_after_col: bool,
    /// `grid-template-columns: subgrid` —— 列轨道沿用父网格
    pub grid_subgrid_cols: bool,
    /// P13：`column-span: all` —— 多列容器里横跨所有栏
    pub column_span_all: bool,
    // ---- 动画
    pub anim: Option<AnimSpec>,
}

/// CSS `filter` 的单个滤镜函数，按声明顺序依次作用在元素离屏图层上
#[derive(Clone, Copy, Debug, PartialEq)]
pub enum FilterOp {
    Brightness(f32),
    Contrast(f32),
    Saturate(f32),
    Grayscale(f32),
    Sepia(f32),
    Invert(f32),
    Opacity(f32),
    HueRotate(f32),
    Blur(f32),
    DropShadow { dx: f32, dy: f32, blur: f32, color: Color },
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Default)]
pub enum Position {
    #[default]
    Static,
    Relative,
    Absolute,
    Fixed,
    /// 粘性定位：正常流内参与布局，滚动时在父容器范围内吸附
    Sticky,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Default)]
pub enum FloatSide {
    #[default]
    None,
    Left,
    Right,
}

/// 网格线位置（`grid-column: 1 / 3`、`span 2`）
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum GridLine {
    Auto,
    /// 1 起算的网格线，负数从末尾倒数
    Line(i32),
    /// 跨 n 格
    Span(i32),
}

impl Default for GridLine {
    fn default() -> Self {
        GridLine::Auto
    }
}

/// 网格轨道：固定长度、按剩余空间比例(fr)、或自动
#[derive(Clone, Copy, Debug, PartialEq)]
pub enum Track {
    Fixed(f32),
    Fr(f32),
    Auto,
    /// `repeat(auto-fit, minmax(min, 1fr))`：轨道数按容器宽算出
    AutoFit { min: f32, max_fr: f32, collapse: bool },
    /// `repeat(auto-fill, 110px)`：固定长度重复，轨道数按容器宽算出
    AutoFixed { w: f32, collapse: bool },
    /// `min-content`：轨道宽 = 该列内容的最窄不可断宽度
    MinContent,
    /// `max-content`：轨道宽 = 该列内容的不换行自然宽
    MaxContent,
}

impl Default for Track {
    fn default() -> Self {
        Track::Auto
    }
}

/// 2D 仿射变换（只存平移/缩放/旋转，够覆盖绝大多数声明）
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Transform2D {
    pub tx: f32,
    pub ty: f32,
    /// translate(-50%) 这种百分比平移：解析样式时还没有盒尺寸，留到绘制阶段按盒宽高换算
    pub tx_pct: f32,
    pub ty_pct: f32,
    pub sx: f32,
    pub sy: f32,
    pub rot_deg: f32,
    /// 含 3D 函数（translateZ / rotateX / rotateY / rotate3d / perspective / matrix3d）时
    /// 存完整的 4×4 矩阵（行主序），2D 快路径为 None
    pub m3: Option<[f32; 16]>,
}

impl Default for Transform2D {
    fn default() -> Self {
        Transform2D { tx: 0.0, ty: 0.0, tx_pct: 0.0, ty_pct: 0.0, sx: 1.0, sy: 1.0, rot_deg: 0.0, m3: None }
    }
}

impl Transform2D {
    pub fn is_identity(&self) -> bool {
        self.m3.is_none()
            && self.tx.abs() < 0.01
            && self.ty.abs() < 0.01
            && self.tx_pct.abs() < 0.001
            && self.ty_pct.abs() < 0.001
            && (self.sx - 1.0).abs() < 0.001
            && (self.sy - 1.0).abs() < 0.001
            && self.rot_deg.abs() < 0.01
    }
    /// 3D 矩阵在 z=0 平面上的 3×3 齐次投影（行主序），带透视距离 d（None = 正交）
    pub fn homography(&self, persp: Option<f32>) -> Option<[f32; 9]> {
        let m = self.m3?;
        let mut h = [m[0], m[1], m[3], m[4], m[5], m[7], m[12], m[13], m[15]];
        if let Some(d) = persp {
            if d > 0.5 {
                let zr = [m[8], m[9], m[11]];
                for c in 0..3 {
                    h[6 + c] -= zr[c] / d;
                }
            }
        }
        Some(h)
    }
    /// 把源点 (x,y) 映射到目标坐标（原点为变换原点，即盒中心）
    pub fn apply(&self, x: f32, y: f32) -> (f32, f32) {
        let (sx, sy) = (x * self.sx, y * self.sy);
        if self.rot_deg.abs() < 0.01 {
            return (sx + self.tx, sy + self.ty);
        }
        let r = self.rot_deg.to_radians();
        let (c, s) = (r.cos(), r.sin());
        (sx * c - sy * s + self.tx, sx * s + sy * c + self.ty)
    }
    /// 逆映射：目标坐标 → 源坐标
    pub fn invert(&self, x: f32, y: f32) -> (f32, f32) {
        let (mut x, mut y) = (x - self.tx, y - self.ty);
        if self.rot_deg.abs() >= 0.01 {
            let r = -self.rot_deg.to_radians();
            let (c, s) = (r.cos(), r.sin());
            let (nx, ny) = (x * c - y * s, x * s + y * c);
            x = nx;
            y = ny;
        }
        let sx = if self.sx.abs() < 1e-4 { 1e-4 } else { self.sx };
        let sy = if self.sy.abs() < 1e-4 { 1e-4 } else { self.sy };
        (x / sx, y / sy)
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum FlexDir {
    Row,
    Column,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Justify {
    Start,
    Center,
    End,
    SpaceBetween,
    SpaceAround,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum AlignItems {
    Stretch,
    Start,
    Center,
    End,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ListStyle {
    Disc,
    Decimal,
    None,
}

impl ComputedStyle {
    pub fn initial() -> Self {
        ComputedStyle {
            display: Display::Inline,
            color: Color::BLACK,
            background: Color::rgba(0, 0, 0, 0),
            font_size: 16.0,
            font_weight: 400,
            font_style: FontStyle::Normal,
            family: Family::Sans,
            line_height: 19.2,
            text_align: TextAlign::Left,
            white_space: WhiteSpace::Normal,
            underline: false,
            margin: Edges::default(),
            margin_auto: [false, false],
            vars: std::sync::Arc::new(std::collections::HashMap::new()),
            padding: Edges::default(),
            border: Edges::default(),
            border_colors: [Color::rgba(0, 0, 0, 255); 4],
            width: Length::Auto,
            height: Length::Auto,
            min_width: Length::Auto,
            max_width: Length::Auto,
            min_height: Length::Auto,
            max_height: Length::Auto,
            border_box_sizing: false,
            overflow_clip: false,
            line_height_spec: LineHeightSpec::Normal,
            list_style: ListStyle::Disc,
            flex_dir: FlexDir::Row,
            justify: Justify::Start,
            align_items: AlignItems::Stretch,
            flex_grow: 0.0,
            flex_basis: Length::Auto,
            gap: 0.0,
            border_radius: 0.0,
            border_collapse: false,
            table_fixed: false,
            perspective: None,
            column_count: 0,
            column_gap: None,
            transition_ms: None,
            transition_ease: (1, [0.25, 0.1, 0.25, 1.0]),
            position: Position::Static,
            z_index: 0,
            opacity: 1.0,
            offset: [Length::Auto; 4],
            float_side: FloatSide::None,
            flex_wrap: false,
            vertical_align: VerticalAlign::Baseline,
            flex_shrink: 1.0,
            grid_cols: Vec::new(),
            grid_rows: Vec::new(),
            grid_gap: 0.0,
            grid_row: (GridLine::Auto, GridLine::Auto),
            grid_col: (GridLine::Auto, GridLine::Auto),
            grid_area: None,
            grid_areas: Vec::new(),
            transform: Transform2D::default(),
            filters: Vec::new(),
            backdrop_filters: Vec::new(),
            mask_image: None,
            break_inside_avoid: false,
            break_before_col: false,
            break_after_col: false,
            grid_subgrid_cols: false,
            column_span_all: false,
            order: 0,
            aspect_ratio: None,
            text_stroke_width: 0.0,
            text_stroke_color: css::Color::rgba(0, 0, 0, 0),
            anim: None,
        }
    }

    pub fn is_bold(&self) -> bool {
        self.font_weight >= 600
    }

    fn inherit_from(&mut self, parent: &ComputedStyle) {
        self.color = parent.color;
        self.font_size = parent.font_size;
        self.font_weight = parent.font_weight;
        self.font_style = parent.font_style;
        self.family = parent.family;
        self.line_height_spec = parent.line_height_spec;
        self.text_align = parent.text_align;
        self.white_space = parent.white_space;
        self.underline = parent.underline;
        self.list_style = parent.list_style;
        self.vars = parent.vars.clone();
    }

    /// 文本节点的样式：CSS 里文本没有自己的盒，只能继承父元素的可继承属性。
    /// `background` / `padding` / `border` 不参与继承——父元素是块时若把它们带进行盒，
    /// 每一行都会先刷一遍父块的底色（还外扩一个 padding），把上一行的下半截盖掉。
    /// 只有父元素是行内盒时才保留背景与内边距，那才是真正的"行内背景"。
    pub fn for_text(&self, parent_inline: bool) -> ComputedStyle {
        let mut s = self.clone();
        s.display = Display::Inline;
        s.margin = Edges::default();
        s.margin_auto = [false, false];
        s.width = Length::Auto;
        s.height = Length::Auto;
        s.position = Position::Static;
        s.z_index = 0;
        s.opacity = 1.0;
        s.transform = Transform2D::default();
        if !parent_inline {
            s.padding = Edges::default();
            s.border = Edges::default();
            s.border_radius = 0.0;
            s.background = Color::rgba(0, 0, 0, 0);
        }
        s
    }

    pub fn finalize(&mut self) {
        self.line_height = match self.line_height_spec {
            LineHeightSpec::Normal => self.font_size * 1.2,
            LineHeightSpec::Number(n) => self.font_size * n,
            LineHeightSpec::Length(l) => l
                .resolve_px(self.font_size, self.font_size, self.font_size)
                .unwrap_or(self.font_size * 1.2),
        };
        if self.line_height <= 0.0 {
            self.line_height = self.font_size * 1.2;
        }
    }
}

struct MatchedDecl {
    important: bool,
    /// 0 = UA default, 1 = author, 2 = inline style
    origin: u8,
    specificity: (u32, u32, u32),
    order: usize,
    name: String,
    raw: String,
}

pub fn compute(
    doc: &Doc,
    el: NodeId,
    parent: Option<&ComputedStyle>,
    sheets: &[Stylesheet],
    viewport_width: f32,
    viewport_height: f32,
    root_font: f32,
) -> ComputedStyle {
    let set = RuleSet::build(sheets, viewport_width);
    compute_with_set(doc, el, parent, &set, viewport_width, viewport_height, root_font)
}

fn compute_with_set(
    doc: &Doc,
    el: NodeId,
    parent: Option<&ComputedStyle>,
    rules: &RuleSet<'_>,
    viewport_width: f32,
    viewport_height: f32,
    root_font: f32,
) -> ComputedStyle {
    let mut style = ComputedStyle::initial();
    let parent_font = parent.map(|p| p.font_size).unwrap_or(16.0);
    if let Some(p) = parent {
        style.inherit_from(p);
        style.display = Display::Inline;
        style.margin = Edges::default();
        style.padding = Edges::default();
        style.border = Edges::default();
        style.width = Length::Auto;
        style.height = Length::Auto;
        style.background = Color::rgba(0, 0, 0, 0);
        style.underline = p.underline;
    }

    let mut cands: Vec<(usize, &Rule)> = Vec::new();
    rules.candidates(doc, el, &mut cands);
    let mut matched: Vec<MatchedDecl> = Vec::new();
    for (_, rule) in &cands {
        let mut best: Option<(u32, u32, u32)> = None;
        for sel in &rule.selectors {
            if sel.matches(doc, el) {
                let s = sel.specificity;
                if best.map(|b| s > b).unwrap_or(true) {
                    best = Some(s);
                }
            }
        }
        if let Some(spec) = best {
            for d in &rule.decls {
                matched.push(MatchedDecl {
                    important: d.important,
                    origin: if rule.is_ua { 0 } else { 1 },
                    specificity: spec,
                    order: rule.order,
                    name: d.name.clone(),
                    raw: d.raw.clone(),
                });
            }
        }
    }
    // 行内样式优先级最高（除 !important 外按作者最高特异性）
    if let Some(inline) = doc.attr(el, "style") {
        for d in css::parse_declarations(&inline.replace('\n', " ")) {
            matched.push(MatchedDecl {
                important: d.important,
                origin: 2,
                specificity: (1_000_000, 1_000_000, 1_000_000),
                order: usize::MAX - 1,
                name: d.name,
                raw: d.raw,
            });
        }
    }
    matched.sort_by(|a, b| {
        a.important
            .cmp(&b.important)
            .then(a.origin.cmp(&b.origin))
            .then(a.specificity.cmp(&b.specificity))
            .then(a.order.cmp(&b.order))
    });

    // 自定义属性先收集（var() 可能在任何声明里被引用）
    {
        let mut vars: std::collections::HashMap<String, String> =
            (*style.vars).clone();
        for m in &matched {
            if m.name.starts_with("--") {
                let mut raw = m.raw.trim().to_string();
                if let Some(pos) = raw.to_ascii_lowercase().rfind("!important") {
                    raw = raw[..pos].trim().to_string();
                }
                vars.insert(m.name.clone(), raw);
            }
        }
        style.vars = std::sync::Arc::new(vars);
    }
    for m in matched {
        if m.name.starts_with("--") {
            continue;
        }
        let kw = m.raw.trim().to_ascii_lowercase();
        if kw == "inherit" {
            match m.name.as_str() {
                "color" => {
                    if let Some(p) = parent {
                        style.color = p.color;
                    }
                }
                "text-decoration" | "text-decoration-line" => {
                    style.underline = parent.map(|p| p.underline).unwrap_or(false);
                }
                _ => {}
            }
            continue;
        }
        apply_declaration(&mut style, &m.name, &m.raw, parent_font, root_font, viewport_width, viewport_height);
    }
    style.finalize();
    if let Ok(key) = std::env::var("PRISM_TRACE_CLASS") {
        if !key.is_empty() {
            let cls = doc.attr(el, "class").unwrap_or("");
            let tag = doc.tag(el).unwrap_or("");
            if cls.split_whitespace().any(|c| c == key) || tag == key {
                eprintln!(
                    "[trace] <{tag} class=\"{cls}\" id={:?}> display={:?} w={:?} h={:?} minw={:?} maxw={:?} minh={:?} maxh={:?} pos={:?} font={} color=({},{},{}) bg=({},{},{}) align={:?} flexdir={:?} lh={} textalign={:?}",
                    doc.attr(el, "id"),
                    style.display, style.width, style.height, style.min_width, style.max_width, style.min_height, style.max_height,
                    style.position, style.font_size,
                    style.color.r, style.color.g, style.color.b,
                    style.background.r, style.background.g, style.background.b,
                    style.align_items, style.flex_dir, style.line_height, style.text_align
                );
            }
        }
    }
    style
}

fn parse_time_ms(tok: &str) -> Option<f32> {
    let t = tok.trim();
    if let Some(v) = t.strip_suffix("ms") {
        return v.trim().parse::<f32>().ok();
    }
    if let Some(v) = t.strip_suffix('s') {
        return v.trim().parse::<f32>().ok().map(|x| x * 1000.0);
    }
    None
}

fn len_or(s: &str, fallback: Length) -> Length {
    css::parse_length(s).unwrap_or(fallback)
}

pub fn apply_declaration(
    style: &mut ComputedStyle,
    name: &str,
    raw: &str,
    parent_font: f32,
    root_font: f32,
    vw: f32,
    vh: f32,
) {
    let vars = style.vars.clone();
    let expanded = css::substitute_vars(raw, &vars);
    if expanded.contains("\u{1}invalid-var") {
        return;
    }
    let substituted = subst_viewport_units(&expanded, vw, vh);
    let raw = substituted.trim();
    if raw.is_empty() || raw.eq_ignore_ascii_case("inherit") {
        return;
    }
    let lower = raw.to_ascii_lowercase();
    match name {
        "display" => {
            style.display = match lower.as_str() {
                "table" | "table-caption" => Display::Table,
                "table-row" => Display::TableRow,
                "table-cell" | "table-header-group" | "table-footer-group" | "table-row-group" => {
                    Display::TableCell
                }
                "flex" | "inline-flex" => Display::Flex,
                "grid" | "inline-grid" => Display::Grid,
                "contents" => Display::Contents,
                "block" | "flow-root" => Display::Block,
                "list-item" => Display::ListItem,
                "inline" | "ruby" | "contents" => Display::Inline,
                "inline-block" | "inline-table" => Display::InlineBlock,
                "none" => Display::None,
                _ => return,
            };
        }
        "flex-direction" => {
            style.flex_dir = if lower.starts_with("column") { FlexDir::Column } else { FlexDir::Row };
        }
        "justify-content" => {
            style.justify = match lower.split_whitespace().next().unwrap_or("") {
                "center" => Justify::Center,
                "flex-end" | "end" | "right" => Justify::End,
                "space-between" => Justify::SpaceBetween,
                "space-around" | "space-evenly" => Justify::SpaceAround,
                _ => Justify::Start,
            };
        }
        "align-items" => {
            style.align_items = match lower.as_str() {
                "flex-start" | "start" => AlignItems::Start,
                "center" => AlignItems::Center,
                "flex-end" | "end" => AlignItems::End,
                _ => AlignItems::Stretch,
            };
        }
        "flex-grow" => {
            style.flex_grow = lower.parse::<f32>().unwrap_or(0.0);
        }
        "flex-basis" => {
            style.flex_basis = css::parse_length(&lower).unwrap_or(Length::Auto);
        }
        "gap" | "column-gap" | "row-gap" => {
            let toks = tokens(raw);
            let first = toks.first().map(|s| s.as_str()).unwrap_or("");
            let g = css::parse_length(first).and_then(|l| l.resolve_px(0.0, 16.0, 16.0)).unwrap_or(0.0);
            style.gap = g;
            // P5：`gap` 同时作用于网格（此前只认 grid-gap，导致 gap:10px 的网格没有间隙）
            style.grid_gap = g;
        }
        "vertical-align" => {
            style.vertical_align = match lower.as_str() {
                "top" => VerticalAlign::Top,
                "middle" => VerticalAlign::Middle,
                "bottom" => VerticalAlign::Bottom,
                _ => VerticalAlign::Baseline,
            };
        }
        "position" => {
            style.position = match lower.as_str() {
                "relative" => Position::Relative,
                "absolute" => Position::Absolute,
                "fixed" => Position::Fixed,
                "sticky" => Position::Sticky,
                _ => Position::Static,
            };
        }
        "z-index" => {
            style.z_index = lower.trim_start_matches('+').parse::<i32>().unwrap_or(0);
        }
        "animation" | "animation-name" => {
            if name == "animation-name" {
                if raw.eq_ignore_ascii_case("none") {
                    style.anim = None;
                    return;
                }
                let mut spec = style.anim.clone().unwrap_or_default();
                spec.name = raw.trim().to_string();
                style.anim = Some(spec);
                return;
            }
            if raw.eq_ignore_ascii_case("none") {
                style.anim = None;
                return;
            }
            // 简写：name duration timing delay iteration-count ...
            let mut spec = AnimSpec::default();
            let mut first_time = true;
            for tok in raw.split_whitespace().map(|t| t.trim_matches(',')) {
                if tok.is_empty() {
                    continue;
                }
                if let Some(ms) = parse_time_ms(tok) {
                    if first_time {
                        spec.duration_ms = ms;
                        first_time = false;
                    } else {
                        spec.delay_ms = ms;
                    }
                    continue;
                }
                let lower = tok.to_ascii_lowercase();
                match lower.as_str() {
                    "linear" => spec.linear = true,
                    "ease" | "ease-in" | "ease-out" | "ease-in-out" => spec.linear = false,
                    "infinite" => spec.iterations = -1.0,
                    "normal" => spec.direction = 0,
                    "reverse" => spec.direction = 1,
                    "alternate" => spec.direction = 2,
                    "alternate-reverse" => spec.direction = 3,
                    "forwards" => spec.fill_mode = 1,
                    "backwards" => spec.fill_mode = 2,
                    "both" => spec.fill_mode = 3,
                    "none" | "running" | "paused" => {}
                    _ if lower.starts_with("steps(") => {
                        spec.steps = parse_steps(&lower);
                    }
                    _ if lower.starts_with("cubic-bezier(") => spec.linear = false,
                    _ => {
                        if let Ok(n) = lower.parse::<f32>() {
                            spec.iterations = n;
                        } else if spec.name.is_empty() {
                            spec.name = tok.to_string();
                        }
                    }
                }
            }
            if !spec.name.is_empty() && spec.name != "none" {
                style.anim = Some(spec);
            }
        }
        "animation-duration" => {
            if let Some(mut spec) = style.anim.clone() {
                spec.duration_ms = parse_time_ms(raw).unwrap_or(spec.duration_ms);
                style.anim = Some(spec);
            }
        }
        "animation-delay" => {
            if let Some(mut spec) = style.anim.clone() {
                spec.delay_ms = parse_time_ms(raw).unwrap_or(spec.delay_ms);
                style.anim = Some(spec);
            }
        }
        "animation-iteration-count" => {
            if let Some(mut spec) = style.anim.clone() {
                spec.iterations = if lower == "infinite" {
                    -1.0
                } else {
                    lower.parse().unwrap_or(spec.iterations)
                };
                style.anim = Some(spec);
            }
        }
        "animation-timing-function" => {
            if let Some(mut spec) = style.anim.clone() {
                if lower.starts_with("steps(") {
                    spec.steps = parse_steps(&lower);
                } else {
                    spec.linear = lower == "linear";
                    spec.steps = 0;
                }
                style.anim = Some(spec);
            }
        }
        "animation-direction" => {
            if let Some(mut spec) = style.anim.clone() {
                spec.direction = match lower.as_str() {
                    "reverse" => 1,
                    "alternate" => 2,
                    "alternate-reverse" => 3,
                    _ => 0,
                };
                style.anim = Some(spec);
            }
        }
        "animation-fill-mode" => {
            if let Some(mut spec) = style.anim.clone() {
                spec.fill_mode = match lower.as_str() {
                    "forwards" => 1,
                    "backwards" => 2,
                    "both" => 3,
                    _ => 0,
                };
                style.anim = Some(spec);
            }
        }
        "opacity" => {
            let v = lower.parse::<f32>().unwrap_or(1.0);
            style.opacity = if lower.ends_with('%') {
                (v / 100.0).clamp(0.0, 1.0)
            } else {
                v.clamp(0.0, 1.0)
            };
        }
        "float" => {
            style.float_side = match lower.as_str() {
                "left" => FloatSide::Left,
                "right" => FloatSide::Right,
                _ => FloatSide::None,
            };
        }
        "left" | "top" | "right" | "bottom"
        | "inset-inline-start" | "inset-inline-end" | "inset-block-start" | "inset-block-end" => {
            let idx = match name {
                "left" | "inset-inline-start" => 0,
                "top" | "inset-block-start" => 1,
                "right" | "inset-inline-end" => 2,
                _ => 3,
            };
            style.offset[idx] = css::parse_length(raw).unwrap_or(Length::Auto);
        }
        "inset-inline" | "inset-block" => {
            let parts = tokens(raw);
            let pair = |i: usize| -> Length {
                parts
                    .get(if i == 0 { 0 } else { parts.len().saturating_sub(1) })
                    .and_then(|v| css::parse_length(v))
                    .unwrap_or(Length::Auto)
            };
            if name == "inset-inline" {
                style.offset[0] = pair(0);
                style.offset[2] = pair(1);
            } else {
                style.offset[1] = pair(0);
                style.offset[3] = pair(1);
            }
        }
        "inset" => {
            // inset: top right bottom left（1~4 值简写）
            let parts: Vec<&str> = raw.split_whitespace().collect();
            let vals: [Option<Length>; 4] = match parts.len() {
                1 => [css::parse_length(parts[0]); 4],
                2 => [css::parse_length(parts[0]), css::parse_length(parts[1]), css::parse_length(parts[0]), css::parse_length(parts[1])],
                3 => [css::parse_length(parts[0]), css::parse_length(parts[1]), css::parse_length(parts[2]), css::parse_length(parts[1])],
                4 => [css::parse_length(parts[0]), css::parse_length(parts[1]), css::parse_length(parts[2]), css::parse_length(parts[3])],
                _ => [None, None, None, None],
            };
            for i in 0..4 {
                style.offset[i] = vals[i].unwrap_or(Length::Auto);
            }
        }
        "flex-wrap" => {
            style.flex_wrap = matches!(lower.as_str(), "wrap" | "wrap-reverse");
        }
        "flex-shrink" => {
            style.flex_shrink = lower.parse::<f32>().unwrap_or(1.0);
        }
        "flex-flow" => {
            if lower.contains("wrap") {
                style.flex_wrap = true;
            }
            if lower.starts_with("column") {
                style.flex_dir = FlexDir::Column;
            }
        }
        "grid-template-columns" => {
            if lower.trim() == "subgrid" {
                // P5：列方向 subgrid —— 轨道由父网格在布局时注入
                style.grid_subgrid_cols = true;
                style.grid_cols = Vec::new();
            } else {
                style.grid_subgrid_cols = false;
                style.grid_cols = parse_tracks(&lower, raw, parent_font, root_font);
            }
        }
        "grid-template-rows" => {
            if lower.trim() == "subgrid" {
                // 行方向 subgrid 目前按隐式自动行处理（不继承父级行高）
                style.grid_rows = Vec::new();
            } else {
                style.grid_rows = parse_tracks(&lower, raw, parent_font, root_font);
            }
        }
        "grid-template-areas" => {
            style.grid_areas = parse_grid_areas(raw);
        }
        "grid-area" => {
            let parts: Vec<&str> = raw.split('/').map(|x| x.trim()).collect();
            if parts.len() == 1 {
                let v = parts[0].trim().trim_matches(|c| c == '"' || c == '\'');
                if v.eq_ignore_ascii_case("auto") {
                    style.grid_area = None;
                } else {
                    style.grid_area = Some(v.to_ascii_lowercase());
                }
            } else if !parts.is_empty() {
                let r: Vec<GridLine> = parts.iter().map(|p| parse_grid_line(p)).collect();
                let (rs, re) = (r.first().copied().unwrap_or(GridLine::Auto), r.get(1).copied().unwrap_or(GridLine::Auto));
                let (cs, ce) = (r.get(2).copied().unwrap_or(GridLine::Auto), r.get(3).copied().unwrap_or(GridLine::Auto));
                style.grid_row = (rs, re);
                style.grid_col = (cs, ce);
                style.grid_area = None;
            }
        }
        "grid-row" | "grid-row-start" | "grid-row-end" => {
            if name == "grid-row" {
                let v: Vec<&str> = raw.split('/').map(|x| x.trim()).collect();
                style.grid_row = (
                    v.first().map(|p| parse_grid_line(p)).unwrap_or(GridLine::Auto),
                    v.get(1).map(|p| parse_grid_line(p)).unwrap_or(GridLine::Auto),
                );
            } else if name == "grid-row-start" {
                style.grid_row.0 = parse_grid_line(raw);
            } else {
                style.grid_row.1 = parse_grid_line(raw);
            }
        }
        "grid-column" | "grid-column-start" | "grid-column-end" => {
            if name == "grid-column" {
                let v: Vec<&str> = raw.split('/').map(|x| x.trim()).collect();
                style.grid_col = (
                    v.first().map(|p| parse_grid_line(p)).unwrap_or(GridLine::Auto),
                    v.get(1).map(|p| parse_grid_line(p)).unwrap_or(GridLine::Auto),
                );
            } else if name == "grid-column-start" {
                style.grid_col.0 = parse_grid_line(raw);
            } else {
                style.grid_col.1 = parse_grid_line(raw);
            }
        }
        "grid-gap" | "grid-column-gap" | "grid-row-gap" => {
            let first = lower.split_whitespace().next().unwrap_or("");
            style.grid_gap =
                css::parse_length(first).and_then(|l| l.resolve_px(0.0, parent_font, root_font)).unwrap_or(0.0);
        }
        "-webkit-text-stroke" => {
            let mut width = None;
            let mut color = None;
            for tok in tokens(raw) {
                if let Some(c) = css::parse_color(&tok) {
                    color = Some(c);
                } else if let Some(l) = css::parse_length(&tok) {
                    width = l.resolve_px(0.0, style.font_size, root_font);
                }
            }
            if let Some(w) = width {
                style.text_stroke_width = w.max(0.0);
            }
            if let Some(c) = color {
                style.text_stroke_color = c;
            }
        }
        "-webkit-text-stroke-width" => {
            if let Some(l) = css::parse_length(raw) {
                if let Some(w) = l.resolve_px(0.0, style.font_size, root_font) {
                    style.text_stroke_width = w.max(0.0);
                }
            }
        }
        "-webkit-text-stroke-color" => {
            if let Some(c) = css::parse_color(raw) {
                style.text_stroke_color = c;
            }
        }
        "aspect-ratio" => {
            let v = lower.split_whitespace().next().unwrap_or("");
            if let Some((a, b)) = v.split_once('/') {
                if let (Ok(x), Ok(y)) = (a.trim().parse::<f32>(), b.trim().parse::<f32>()) {
                    if x > 0.0 && y > 0.0 {
                        style.aspect_ratio = Some(x / y);
                    }
                }
            } else if let Ok(x) = v.parse::<f32>() {
                if x > 0.0 {
                    style.aspect_ratio = Some(x);
                }
            }
        }
        "transform" => {
            style.transform = parse_transform(&lower, parent_font, root_font);
        }
        "filter" => {
            style.filters = parse_filter(&lower);
        }
        "backdrop-filter" | "-webkit-backdrop-filter" => {
            style.backdrop_filters = parse_filter(&lower);
        }
        "mask-image" | "-webkit-mask-image" | "mask" => {
            if lower.trim() == "none" {
                style.mask_image = None;
            } else if let Some(g) = parse_gradient(raw) {
                style.mask_image = Some(g);
            }
        }
        "break-inside" | "page-break-inside" => {
            style.break_inside_avoid = matches!(lower.trim(), "avoid" | "avoid-column" | "avoid-page" | "avoid-region");
        }
        "break-before" | "page-break-before" => {
            style.break_before_col = matches!(
                lower.trim(),
                "column" | "always" | "page" | "left" | "right" | "recto" | "verso"
            );
        }
        "break-after" | "page-break-after" => {
            style.break_after_col = matches!(
                lower.trim(),
                "column" | "always" | "page" | "left" | "right" | "recto" | "verso"
            );
        }
        "order" => {
            style.order = lower.trim().parse::<i32>().unwrap_or(0);
        }
        "flex" => {
            // flex: <grow> [<shrink>] [<basis>] / flex: 1
            let parts: Vec<&str> = lower.split_whitespace().collect();
            if let Some(g) = parts.first().and_then(|v| v.parse::<f32>().ok()) {
                style.flex_grow = g;
            }
            let basis = parts.iter().find(|p| {
                p.ends_with("px") || p.ends_with('%') || p.ends_with("em") || p.ends_with("rem") || **p == "auto"
            });
            if let Some(b) = basis {
                style.flex_basis = css::parse_length(b).unwrap_or(Length::Auto);
            } else if parts.len() == 1 {
                style.flex_basis = Length::Percent(0.0);
            }
        }
        "color" => {
            if let Some(c) = css::parse_color(raw) {
                style.color = c;
            }
        }
        "background-color" | "background" => {
            // 背景可能带 url()/渐变，取其中可解析的颜色
            if let Some(c) = css::parse_color(raw) {
                style.background = c;
            } else if let Some(c) = first_hex_color(raw).or_else(|| {
                tokens(raw).iter().find_map(|t| css::parse_color(t))
            }) {
                style.background = c;
            }
        }
        "font-size" => {
            if lower == "smaller" {
                style.font_size = parent_font * 0.83;
            } else if lower == "larger" {
                style.font_size = parent_font * 1.2;
            } else if let Some(l) = css::parse_length(raw) {
                if let Some(px) = l.resolve_px(parent_font, parent_font, root_font) {
                    style.font_size = px;
                }
                style.font_size = style.font_size.clamp(1.0, 400.0);
            }
        }
        "font-weight" => {
            style.font_weight = match lower.as_str() {
                "bold" | "bolder" => 700,
                "normal" | "lighter" => 400,
                _ => lower.parse::<u16>().unwrap_or(style.font_weight),
            };
        }
        "font-style" => {
            style.font_style = if lower.starts_with("italic") || lower.starts_with("oblique") {
                FontStyle::Italic
            } else {
                FontStyle::Normal
            };
        }
        "font-family" => {
            style.family = family_from(&lower);
        }
        "font" => {
            apply_font_shorthand(style, raw, parent_font, root_font);
        }
        "line-height" => {
            if lower == "normal" {
                style.line_height_spec = LineHeightSpec::Normal;
            } else if let Ok(n) = raw.parse::<f32>() {
                style.line_height_spec = LineHeightSpec::Number(n);
            } else if let Some(l) = css::parse_length(raw) {
                style.line_height_spec = LineHeightSpec::Length(l);
            }
        }
        "text-align" => {
            style.text_align = match lower.as_str() {
                "center" | "-webkit-center" => TextAlign::Center,
                "right" | "end" => TextAlign::Right,
                _ => TextAlign::Left,
            };
        }
        "white-space" => {
            style.white_space = match lower.as_str() {
                "pre" | "pre-wrap" | "break-spaces" => WhiteSpace::Pre,
                _ => WhiteSpace::Normal,
            };
        }
        "text-decoration" | "text-decoration-line" => {
            style.underline = lower.contains("underline");
        }
        "margin" => {
            let v = four_values(raw);
            if let Some([t, r, b, l]) = v {
                let f = |s: &str| len_or(s, Length::Px(0.0));
                let px = |s: &str| f(s).resolve_px(0.0, style.font_size, root_font).unwrap_or(0.0);
                style.margin_auto = [
                    l.eq_ignore_ascii_case("auto"),
                    r.eq_ignore_ascii_case("auto"),
                ];
                style.margin.set(px(&t), px(&r), px(&b), px(&l));
            }
        }
        "margin-top" | "margin-right" | "margin-bottom" | "margin-left" => {
            if let Some(l) = css::parse_length(raw) {
                let v = l.resolve_px(0.0, style.font_size, root_font).unwrap_or(0.0);
                match name {
                    "margin-top" => style.margin.top = v,
                    "margin-right" => {
                        style.margin.right = v;
                        style.margin_auto[1] = raw.eq_ignore_ascii_case("auto");
                    }
                    "margin-bottom" => style.margin.bottom = v,
                    _ => {
                        style.margin.left = v;
                        style.margin_auto[0] = raw.eq_ignore_ascii_case("auto");
                    }
                }
            }
        }
        "margin-inline-start" | "margin-inline-end" | "margin-block-start" | "margin-block-end"
        | "margin-inline" | "margin-block" => {
            let is_auto = raw.eq_ignore_ascii_case("auto");
            let v = css::parse_length(raw)
                .and_then(|l| l.resolve_px(0.0, style.font_size, root_font))
                .unwrap_or(0.0);
            let mut set = |idx: usize, val: f32, auto: bool| match idx {
                0 => { style.margin.left = val; style.margin_auto[0] = auto; }
                1 => { style.margin.right = val; style.margin_auto[1] = auto; }
                2 => { style.margin.top = val; }
                _ => { style.margin.bottom = val; }
            };
            match name {
                "margin-inline-start" => set(0, v, is_auto),
                "margin-inline-end" => set(1, v, is_auto),
                "margin-block-start" => set(2, v, false),
                "margin-block-end" => set(3, v, false),
                "margin-inline" => {
                    let parts = tokens(raw);
                    let vals: Vec<String> = match parts.len() {
                        0 => Vec::new(),
                        1 => vec![parts[0].clone(), parts[0].clone()],
                        _ => parts.iter().take(2).cloned().collect(),
                    };
                    for (i, p) in vals.iter().enumerate() {
                        let a = p.eq_ignore_ascii_case("auto");
                        let px = css::parse_length(p)
                            .and_then(|l| l.resolve_px(0.0, style.font_size, root_font))
                            .unwrap_or(0.0);
                        set(i, px, a);
                    }
                }
                _ => {
                    let parts = tokens(raw);
                    let vals: Vec<String> = match parts.len() {
                        0 => Vec::new(),
                        1 => vec![parts[0].clone(), parts[0].clone()],
                        _ => parts.iter().take(2).cloned().collect(),
                    };
                    for (i, p) in vals.iter().enumerate() {
                        let px = css::parse_length(p)
                            .and_then(|l| l.resolve_px(0.0, style.font_size, root_font))
                            .unwrap_or(0.0);
                        set(2 + i, px, false);
                    }
                }
            }
        }
        "padding-inline" | "padding-block" => {
            let parts = tokens(raw);
            let vals: Vec<String> = match parts.len() {
                0 => Vec::new(),
                1 => vec![parts[0].clone(), parts[0].clone()],
                _ => parts.iter().take(2).cloned().collect(),
            };
            let px = |v: &str| {
                css::parse_length(v)
                    .and_then(|l| l.resolve_px(0.0, style.font_size, root_font))
                    .unwrap_or(0.0)
            };
            if vals.len() == 2 {
                if name == "padding-inline" {
                    style.padding.left = px(&vals[0]);
                    style.padding.right = px(&vals[1]);
                } else {
                    style.padding.top = px(&vals[0]);
                    style.padding.bottom = px(&vals[1]);
                }
            }
        }
        "padding-inline-start" | "padding-inline-end" | "padding-block-start" | "padding-block-end" => {
            let v = css::parse_length(raw)
                .and_then(|l| l.resolve_px(0.0, style.font_size, root_font))
                .unwrap_or(0.0);
            match name {
                "padding-inline-start" => style.padding.left = v,
                "padding-inline-end" => style.padding.right = v,
                "padding-block-start" => style.padding.top = v,
                _ => style.padding.bottom = v,
            }
        }
        "padding" => {
            if let Some([t, r, b, l]) = four_values(raw) {
                let px = |s: &str| {
                    css::parse_length(s)
                        .and_then(|l| l.resolve_px(0.0, style.font_size, root_font))
                        .unwrap_or(0.0)
                };
                style.padding.set(px(&t), px(&r), px(&b), px(&l));
            }
        }
        "padding-top" | "padding-right" | "padding-bottom" | "padding-left" => {
            if let Some(l) = css::parse_length(raw) {
                let v = l.resolve_px(0.0, style.font_size, root_font).unwrap_or(0.0);
                match name {
                    "padding-top" => style.padding.top = v,
                    "padding-right" => style.padding.right = v,
                    "padding-bottom" => style.padding.bottom = v,
                    _ => style.padding.left = v,
                }
            }
        }
        "border" | "border-top" | "border-right" | "border-bottom" | "border-left"
        | "border-width" | "border-style" | "border-color" | "border-top-width"
        | "border-right-width" | "border-left-width" | "border-bottom-width"
        | "border-top-color" | "border-right-color" | "border-left-color"
        | "border-bottom-color" => {
            apply_border(style, name, raw);
        }
        "transition" | "transition-duration" => {
            // 时间取最大值；顺带认 timing-function（linear / ease / ease-in / ease-out /
            // ease-in-out / cubic-bezier(a,b,c,d)），cubic-bezier 里的逗号不能当分隔符
            let mut ms: Option<f32> = None;
            let lower = raw.to_ascii_lowercase();
            let mut depth = 0i32;
            let mut cur = String::new();
            let mut toks: Vec<String> = Vec::new();
            for ch in lower.chars() {
                match ch {
                    '(' => {
                        depth += 1;
                        cur.push(ch);
                    }
                    ')' => {
                        depth -= 1;
                        cur.push(ch);
                    }
                    ',' | ' ' | '\t' if depth == 0 => {
                        if !cur.is_empty() {
                            toks.push(std::mem::take(&mut cur));
                        }
                    }
                    _ => cur.push(ch),
                }
            }
            if !cur.is_empty() {
                toks.push(cur);
            }
            for t in &toks {
                let t = t.trim();
                if t.is_empty() {
                    continue;
                }
                if let Some(v) = parse_time_ms(t) {
                    ms = Some(ms.unwrap_or(0.0).max(v));
                    continue;
                }
                match t {
                    "linear" => style.transition_ease = (0, [0.0, 0.0, 1.0, 1.0]),
                    "ease" => style.transition_ease = (1, [0.25, 0.1, 0.25, 1.0]),
                    "ease-in" => style.transition_ease = (2, [0.42, 0.0, 1.0, 1.0]),
                    "ease-out" => style.transition_ease = (3, [0.0, 0.0, 0.58, 1.0]),
                    "ease-in-out" => style.transition_ease = (4, [0.42, 0.0, 0.58, 1.0]),
                    _ => {
                        if let Some(rest) = t.strip_prefix("cubic-bezier(") {
                            let nums: Vec<f32> = rest
                                .trim_end_matches(')')
                                .split(',')
                                .filter_map(|v| v.trim().parse::<f32>().ok())
                                .collect();
                            if nums.len() == 4 {
                                style.transition_ease =
                                    (5, [nums[0], nums[1], nums[2], nums[3]]);
                            }
                        }
                    }
                }
            }
            style.transition_ms = ms;
        }
        "border-collapse" => {
            style.border_collapse = raw.trim().eq_ignore_ascii_case("collapse");
        }
        "table-layout" => {
            style.table_fixed = raw.trim().eq_ignore_ascii_case("fixed");
        }
        "perspective" => {
            if lower.trim() == "none" {
                style.perspective = None;
            } else {
                style.perspective = css::parse_length(raw.trim())
                    .and_then(|l| l.resolve_px(0.0, style.font_size, root_font))
                    .filter(|v| *v > 0.0);
            }
        }
        "column-count" => {
            style.column_count = raw.trim().parse::<usize>().unwrap_or(0);
        }
        "column-span" => {
            // P13：column-span: all —— 跨全部栏（none 取消）
            style.column_span_all = matches!(lower.trim(), "all");
        }
        "column-gap" => {
            style.column_gap = css::parse_length(raw.trim())
                .and_then(|l| l.resolve_px(0.0, style.font_size, root_font))
                .map(|v| v.max(0.0));
        }
        "columns" => {
            // 简写：`columns: 2` 或 `columns: 12em 2` 这种，取能解析成数字的当列数
            for tok in lower.split_whitespace() {
                if let Ok(n) = tok.parse::<usize>() {
                    style.column_count = n;
                }
            }
        }
        "border-radius" => {
            if let Some(l) = css::parse_length(raw.split('/').next().unwrap_or(raw)) {
                if let Some(px) = l.resolve_px(0.0, style.font_size, root_font) {
                    style.border_radius = px.max(0.0);
                }
            }
        }
        "width" | "height" | "min-width" | "max-width" | "min-height" | "max-height" => {
            let kw = lower.as_str();
            let val = if matches!(kw, "unset" | "initial" | "revert" | "inherit" | "none" | "auto") {
                Length::Auto
            } else {
                css::parse_length(raw).unwrap_or(Length::Auto)
            };
            match name {
                "width" => style.width = val,
                "height" => style.height = val,
                "min-width" => style.min_width = val,
                "max-width" => style.max_width = val,
                "min-height" => style.min_height = val,
                _ => style.max_height = val,
            }
        }
        "box-sizing" => {
            style.border_box_sizing = lower == "border-box";
        }
        "overflow" | "overflow-x" | "overflow-y" => {
            let v = lower.split_whitespace().next().unwrap_or("");
            style.overflow_clip = !matches!(v, "visible" | "initial" | "unset" | "inherit");
        }
        "list-style-type" | "list-style" => {
            style.list_style = if lower.contains("none") {
                ListStyle::None
            } else if lower.contains("decimal") || lower.contains("number") {
                ListStyle::Decimal
            } else {
                ListStyle::Disc
            };
        }
        _ => {}
    }
}


/// 把 `25vh` / `50vw` 这类视口单位换算成 px（其它 token 原样保留）。
fn subst_viewport_units(raw: &str, vw: f32, vh: f32) -> String {
    if !(raw.contains("vh") || raw.contains("vw") || raw.contains("vmin") || raw.contains("vmax") || raw.contains("cqw")) {
        return raw.to_string();
    }
    let cqw_px = (vw - 64.0).clamp(1.0, 1152.0) / 100.0;
    let chars: Vec<char> = raw.chars().collect();
    let mut out = String::with_capacity(raw.len());
    let mut i = 0;
    while i < chars.len() {
        let c = chars[i];
        if c.is_ascii_digit() || (c == '.' && i + 1 < chars.len() && chars[i + 1].is_ascii_digit()) {
            let start = i;
            while i < chars.len() && (chars[i].is_ascii_digit() || chars[i] == '.') {
                i += 1;
            }
            let num: String = chars[start..i].iter().collect();
            let unit_start = i;
            while i < chars.len() && chars[i].is_ascii_alphabetic() {
                i += 1;
            }
            let unit: String = chars[unit_start..i].iter().collect::<String>().to_ascii_lowercase();
            let factor = match unit.as_str() {
                "vh" | "svh" | "lvh" | "dvh" => Some(vh / 100.0),
                "vw" | "svw" | "lvw" | "dvw" => Some(vw / 100.0),
                "vmin" => Some(vw.min(vh) / 100.0),
                "vmax" => Some(vw.max(vh) / 100.0),
                "cqw" | "cqi" => Some(cqw_px),
                "cqh" | "cqb" => Some(cqw_px * 0.625),
                _ => None,
            };
            if let (Some(f), Ok(v)) = (factor, num.parse::<f32>()) {
                out.push_str(&format!("{}px", v * f));
            } else {
                out.extend(chars[start..i].iter());
            }
        } else {
            out.push(c);
            i += 1;
        }
    }
    out
}


fn parse_grid_line(s: &str) -> GridLine {
    let t = s.trim().to_ascii_lowercase();
    if t.is_empty() || t == "auto" {
        return GridLine::Auto;
    }
    if let Some(n) = t.strip_prefix("span ") {
        return n.trim().parse().map(GridLine::Span).unwrap_or(GridLine::Auto);
    }
    t.parse().map(GridLine::Line).unwrap_or(GridLine::Auto)
}

/// `grid-template-areas`：`"a a" "b c"`，同名的相邻格构成一个矩形区域
fn parse_grid_areas(raw: &str) -> Vec<Vec<String>> {
    let mut rows: Vec<Vec<String>> = Vec::new();
    let chars: Vec<char> = raw.chars().collect();
    let mut i = 0;
    while i < chars.len() {
        if chars[i] == '"' || chars[i] == '\'' {
            let q = chars[i];
            i += 1;
            let start = i;
            while i < chars.len() && chars[i] != q {
                i += 1;
            }
            let line: String = chars[start..i].iter().collect();
            i += 1;
            let cells: Vec<String> = line
                .split_whitespace()
                .map(|w| {
                    if w == "." || w == "none" {
                        String::new()
                    } else {
                        w.to_ascii_lowercase()
                    }
                })
                .collect();
            if !cells.is_empty() {
                rows.push(cells);
            }
        } else {
            i += 1;
        }
    }
    rows
}

/// 解析 grid-template-columns：`1fr 1fr`、`120px auto 2fr`、`repeat(3, 1fr)`
fn parse_tracks(lower: &str, _raw: &str, font: f32, root_font: f32) -> Vec<Track> {
    let mut out: Vec<Track> = Vec::new();
    let s = lower.trim();
    if let Some(rest) = s.strip_prefix("repeat(") {
        if let Some((head, tail)) = rest.split_once(',') {
            let head = head.trim();
            let inner = tail.trim().strip_suffix(')').unwrap_or(tail.trim()).trim();
            // auto-fill 保留空轨道，auto-fit 让空轨道塌陷
            let collapse = head != "auto-fill";
            if head == "auto-fit" || head == "auto-fill" {
                // 只支持 minmax(min, 1fr) / minmax(min, max)
                if let Some(mm) = inner.trim().strip_prefix("minmax(") {
                    let mm = mm.trim_end_matches(')');
                    let parts: Vec<&str> = mm.split(',').map(|x| x.trim()).collect();
                    let min = parts
                        .first()
                        .and_then(|v| css::parse_length(v))
                        .and_then(|l| l.resolve_px(0.0, font, root_font))
                        .unwrap_or(0.0)
                        .max(0.0);
                    let max_fr = parts
                        .get(1)
                        .and_then(|v| v.trim().strip_suffix("fr"))
                        .and_then(|v| v.trim().parse::<f32>().ok())
                        .unwrap_or(1.0);
                    out.push(Track::AutoFit { min, max_fr: max_fr.max(0.0), collapse });
                    return out;
                }
                if let Some(px) = css::parse_length(inner.trim())
                    .and_then(|l| l.resolve_px(0.0, font, root_font))
                {
                    out.push(Track::AutoFixed { w: px.max(0.0), collapse });
                    return out;
                }
                out.push(Track::AutoFit { min: 0.0, max_fr: 1.0, collapse });
                return out;
            }
            let n: usize = head.parse().unwrap_or(1);
            let sub = parse_tracks(inner, inner, font, root_font);
            for _ in 0..n.clamp(0, 64) {
                out.extend_from_slice(&sub);
            }
            return out;
        }
    }
    for tok in s.split_whitespace() {
        if let Some(mm) = tok.strip_prefix("minmax(") {
            let mm = mm.trim_end_matches(')');
            let parts: Vec<&str> = mm.split(',').map(|x| x.trim()).collect();
            let max = parts.get(1).copied().unwrap_or("1fr");
            if let Some(v) = max.strip_suffix("fr").and_then(|v| v.trim().parse::<f32>().ok()) {
                out.push(Track::Fr(v.max(0.0)));
            } else if max == "auto" || max == "max-content" {
                out.push(Track::Auto);
            } else if let Some(px) = css::parse_length(max)
                .and_then(|l| l.resolve_px(0.0, font, root_font))
            {
                out.push(Track::Fixed(px.max(0.0)));
            }
        } else if let Some(v) = tok.strip_suffix("fr") {
            if let Ok(v) = v.parse::<f32>() {
                out.push(Track::Fr(v.max(0.0)));
            }
        } else if tok == "min-content" {
            out.push(Track::MinContent);
        } else if tok == "max-content" {
            out.push(Track::MaxContent);
        } else if tok == "auto" {
            out.push(Track::Auto);
        } else if let Some(px) = css::parse_length(tok)
            .and_then(|l| l.resolve_px(0.0, font, root_font))
        {
            out.push(Track::Fixed(px.max(0.0)));
        }
    }
    out
}

// ---------------------------------------------------------------- P5：CSS 渐变（mask-image 用）

#[derive(Clone, Debug, PartialEq)]
pub enum StopPos {
    Frac(f32),
    Px(f32),
}

#[derive(Clone, Debug, PartialEq)]
pub struct GradientStop {
    pub pos: Option<StopPos>,
    pub color: Color,
}

#[derive(Clone, Debug)]
pub enum GradientKind {
    /// 角度：0deg = 向上，90deg = 向右，180deg = 向下（默认）
    Linear { angle: f32 },
    /// 以盒子中心为圆心、到最远角为半径的圆（farthest-corner）
    Radial,
}

#[derive(Clone, Debug)]
pub struct Gradient {
    pub kind: GradientKind,
    pub stops: Vec<GradientStop>,
}

fn split_top_commas(s: &str) -> Vec<String> {
    let mut out = Vec::new();
    let mut cur = String::new();
    let mut depth = 0i32;
    let mut quote: Option<char> = None;
    for c in s.chars() {
        if let Some(q) = quote {
            cur.push(c);
            if c == q { quote = None; }
            continue;
        }
        match c {
            '"' | '\'' => { quote = Some(c); cur.push(c); }
            '(' => { depth += 1; cur.push(c); }
            ')' => { depth -= 1; cur.push(c); }
            ',' if depth <= 0 => out.push(std::mem::take(&mut cur)),
            _ => cur.push(c),
        }
    }
    if !cur.trim().is_empty() { out.push(cur); }
    out
}

/// 按顶层空白切词（括号里的逗号/空格不切）
fn split_top_words(s: &str) -> Vec<String> {
    let mut out = Vec::new();
    let mut cur = String::new();
    let mut depth = 0i32;
    for c in s.chars() {
        match c {
            '(' => { depth += 1; cur.push(c); }
            ')' => { depth -= 1; cur.push(c); }
            c if c.is_whitespace() && depth <= 0 => {
                if !cur.is_empty() { out.push(std::mem::take(&mut cur)); }
            }
            _ => cur.push(c),
        }
    }
    if !cur.is_empty() { out.push(cur); }
    out
}

fn parse_angle_deg(s: &str) -> Option<f32> {
    let t = s.trim().to_ascii_lowercase();
    if let Some(v) = t.strip_suffix("deg") {
        return v.trim().parse::<f32>().ok();
    }
    if let Some(v) = t.strip_suffix("turn") {
        return v.trim().parse::<f32>().ok().map(|x| x * 360.0);
    }
    if let Some(v) = t.strip_suffix("rad") {
        return v.trim().parse::<f32>().ok().map(|x| x.to_degrees());
    }
    if let Some(v) = t.strip_suffix("grad") {
        return v.trim().parse::<f32>().ok().map(|x| x * 0.9);
    }
    None
}

fn parse_stop_pos(tok: &str) -> Option<StopPos> {
    let t = tok.trim().to_ascii_lowercase();
    if let Some(v) = t.strip_suffix('%') {
        return v.trim().parse::<f32>().ok().map(|x| StopPos::Frac(x / 100.0));
    }
    if let Some(v) = t.strip_suffix("px") {
        return v.trim().parse::<f32>().ok().map(StopPos::Px);
    }
    if let Ok(v) = t.parse::<f32>() {
        // 无单位数字按 CSS 语义只有在 0 时合法，这里宽松当作比例（0~1）
        return Some(StopPos::Frac(v));
    }
    None
}

/// 解析 `linear-gradient(...)` / `radial-gradient(...)`（可带 repeating- 前缀）
pub fn parse_gradient(raw: &str) -> Option<Gradient> {
    let lower = raw.trim().to_ascii_lowercase();
    let (kind_linear, open) = if let Some(i) = lower.find("linear-gradient(") {
        (true, i + "linear-gradient".len())
    } else if let Some(i) = lower.find("repeating-linear-gradient(") {
        (true, i + "repeating-linear-gradient".len())
    } else if let Some(i) = lower.find("radial-gradient(") {
        (false, i + "radial-gradient".len())
    } else if let Some(i) = lower.find("repeating-radial-gradient(") {
        (false, i + "repeating-radial-gradient".len())
    } else {
        return None;
    };
    // 找到与 open 处 '(' 匹配的 ')'
    let bytes = raw.as_bytes();
    let mut depth = 0i32;
    let mut close = raw.len();
    for (k, &b) in bytes.iter().enumerate().skip(open) {
        if b == b'(' { depth += 1; }
        if b == b')' {
            depth -= 1;
            if depth == 0 { close = k; break; }
        }
    }
    if close <= open { return None; }
    let inner = &raw[open + 1..close];
    let args = split_top_commas(inner);
    if args.is_empty() { return None; }
    let mut stop_start = 0usize;
    let kind = if kind_linear {
        let mut angle = 180.0f32;
        let first = args[0].trim().to_ascii_lowercase();
        if first.starts_with("to ") {
            let dirs: Vec<&str> = first[3..].split_whitespace().collect();
            let (mut has_top, mut has_bottom, mut has_left, mut has_right) = (false, false, false, false);
            for d in &dirs {
                match *d {
                    "top" => has_top = true,
                    "bottom" => has_bottom = true,
                    "left" => has_left = true,
                    "right" => has_right = true,
                    _ => {}
                }
            }
            angle = match (has_top, has_bottom, has_left, has_right) {
                (true, _, _, false) if !has_right => 0.0,
                (true, _, true, _) => 315.0,
                (true, _, _, true) => 45.0,
                (_, true, true, _) => 225.0,
                (_, true, _, true) => 135.0,
                (_, _, true, _) => 270.0,
                (_, _, _, true) => 90.0,
                _ => 180.0,
            };
            stop_start = 1;
        } else if let Some(a) = parse_angle_deg(&first) {
            angle = a;
            stop_start = 1;
        }
        GradientKind::Linear { angle }
    } else {
        // radial：第一段若是形状/位置（circle / ellipse / at ... / closest-* / farthest-*）则跳过
        let first = args[0].trim().to_ascii_lowercase();
        let is_shape = first.starts_with("circle")
            || first.starts_with("ellipse")
            || first.starts_with("at ")
            || first.starts_with("closest")
            || first.starts_with("farthest")
            || first.contains(" at ");
        if is_shape && !css::parse_color(&first).is_some() {
            stop_start = 1;
        }
        GradientKind::Radial
    };
    let mut stops: Vec<GradientStop> = Vec::new();
    for a in args.iter().skip(stop_start) {
        let words = split_top_words(a.trim());
        if words.is_empty() { continue; }
        let mut color: Option<Color> = None;
        let mut positions: Vec<StopPos> = Vec::new();
        for w in &words {
            if color.is_none() {
                if let Some(c) = css::parse_color(w) {
                    color = Some(c);
                    continue;
                }
            }
            if let Some(p) = parse_stop_pos(w) {
                positions.push(p);
            } else if let Some(c) = css::parse_color(w) {
                color = Some(c);
            }
        }
        let Some(color) = color else { continue };
        if positions.is_empty() {
            stops.push(GradientStop { pos: None, color });
        } else {
            for p in positions.into_iter().take(2) {
                stops.push(GradientStop { pos: Some(p), color });
            }
        }
    }
    if stops.is_empty() {
        return None;
    }
    Some(Gradient { kind, stops })
}

/// 把一个渐变的 stop 位置解析成「沿渐变线长度 L 的像素位置」
pub fn resolve_gradient_stops(g: &Gradient, length: f32) -> Vec<(f32, Color)> {
    let n = g.stops.len();
    let mut out: Vec<(Option<f32>, Color)> = Vec::with_capacity(n);
    for st in &g.stops {
        let p = st.pos.as_ref().map(|p| match *p {
            StopPos::Frac(f) => f * length,
            StopPos::Px(v) => v,
        });
        out.push((p, st.color));
    }
    // 第一个没写位置 → 0；最后一个没写 → length
    if n > 0 && out[0].0.is_none() {
        out[0].0 = Some(0.0);
    }
    if n > 0 && out[n - 1].0.is_none() {
        out[n - 1].0 = Some(length);
    }
    // 中间连续的未定位 stop 均匀插值
    let mut i = 0usize;
    while i < n {
        if out[i].0.is_none() {
            let start = i - 1;
            let mut j = i;
            while j < n && out[j].0.is_none() {
                j += 1;
            }
            let a = out[start].0.unwrap_or(0.0);
            let b = if j < n { out[j].0.unwrap_or(length) } else { length };
            let cnt = (j - start) as f32;
            for (k, idx) in (start + 1..j).enumerate() {
                out[idx].0 = Some(a + (b - a) * (k as f32 + 1.0) / cnt);
            }
            i = j;
        } else {
            i += 1;
        }
    }
    out.into_iter().map(|(p, c)| (p.unwrap_or(0.0), c)).collect()
}

/// 计算渐变在盒子内 (px,py) 处的颜色（非预乘 RGBA 线性插值）
pub fn gradient_color_at(g: &Gradient, stops: &[(f32, Color)], px: f32, py: f32, rx: f32, ry: f32, w: f32, h: f32) -> Color {
    let (cx, cy) = (rx + w / 2.0, ry + h / 2.0);
    let (t, length) = match &g.kind {
        GradientKind::Linear { angle } => {
            let a = angle.to_radians();
            let (dx, dy) = (a.sin(), -a.cos());
            let len = (w * dx.abs() + h * dy.abs()).max(1e-3);
            (0.5 + ((px - cx) * dx + (py - cy) * dy) / len, len)
        }
        GradientKind::Radial => {
            let radius = ((w / 2.0).powi(2) + (h / 2.0).powi(2)).sqrt().max(1e-3);
            ((((px - cx).powi(2) + (py - cy).powi(2)).sqrt()) / radius, radius)
        }
    };
    let _ = length;
    if stops.is_empty() {
        return Color::rgba(0, 0, 0, 0);
    }
    // 把 t∈[0,1] 换算回沿渐变线的像素位置
    let line_pos = t * match &g.kind {
        GradientKind::Linear { .. } => {
            let a = match &g.kind { GradientKind::Linear { angle } => *angle, _ => 180.0 };
            let ar = a.to_radians();
            let (dx, dy) = (ar.sin(), -ar.cos());
            (w * dx.abs() + h * dy.abs()).max(1e-3)
        }
        GradientKind::Radial => ((w / 2.0).powi(2) + (h / 2.0).powi(2)).sqrt().max(1e-3),
    };
    if line_pos <= stops[0].0 {
        return stops[0].1;
    }
    for k in 0..stops.len() - 1 {
        let (p0, c0) = stops[k];
        let (p1, c1) = stops[k + 1];
        if line_pos <= p1 || k + 2 == stops.len() {
            let span = (p1 - p0).max(1e-6);
            let f = ((line_pos - p0) / span).clamp(0.0, 1.0);
            let mix = |a: u8, b: u8| -> u8 { (a as f32 + (b as f32 - a as f32) * f).round().clamp(0.0, 255.0) as u8 };
            return Color::rgba(mix(c0.r, c1.r), mix(c0.g, c1.g), mix(c0.b, c1.b), mix(c0.a, c1.a));
        }
    }
    stops[stops.len() - 1].1
}

/// 解析 CSS `filter`：brightness / contrast / saturate / grayscale / sepia / invert /
/// opacity / hue-rotate / blur（支持百分数与角度单位 deg/rad/turn）；`none` 返回空表
pub fn parse_filter(lower: &str) -> Vec<FilterOp> {
    let mut out = Vec::new();
    if lower.trim() == "none" {
        return out;
    }
    let mut rest = lower;
    while let Some(open) = rest.find('(') {
        let name = rest[..open].trim().split_whitespace().last().unwrap_or("").to_string();
        let Some(close) = rest[open..].find(')') else { break };
        let arg = rest[open + 1..open + close].trim().to_string();
        rest = &rest[open + close + 1..];
        let frac = |s: &str| -> f32 {
            let t = s.trim();
            if let Some(v) = t.strip_suffix('%') {
                v.trim().parse::<f32>().map(|v| v / 100.0).unwrap_or(1.0)
            } else {
                t.parse::<f32>().unwrap_or(1.0)
            }
        };
        match name.as_str() {
            "brightness" => out.push(FilterOp::Brightness(frac(&arg).max(0.0))),
            "contrast" => out.push(FilterOp::Contrast(frac(&arg).max(0.0))),
            "saturate" => out.push(FilterOp::Saturate(frac(&arg).max(0.0))),
            "grayscale" => out.push(FilterOp::Grayscale(frac(&arg).clamp(0.0, 1.0))),
            "sepia" => out.push(FilterOp::Sepia(frac(&arg).clamp(0.0, 1.0))),
            "invert" => out.push(FilterOp::Invert(frac(&arg).clamp(0.0, 1.0))),
            "opacity" => out.push(FilterOp::Opacity(frac(&arg).clamp(0.0, 1.0))),
            "hue-rotate" => {
                let t = arg.trim();
                let deg = if let Some(v) = t.strip_suffix("deg") {
                    v.trim().parse::<f32>().unwrap_or(0.0)
                } else if let Some(v) = t.strip_suffix("rad") {
                    v.trim().parse::<f32>().map(|r| r.to_degrees()).unwrap_or(0.0)
                } else if let Some(v) = t.strip_suffix("turn") {
                    v.trim().parse::<f32>().map(|x| x * 360.0).unwrap_or(0.0)
                } else {
                    t.parse::<f32>().unwrap_or(0.0)
                };
                out.push(FilterOp::HueRotate(deg));
            }
            "blur" => {
                let px = arg.trim().trim_end_matches("px").trim().parse::<f32>().unwrap_or(0.0).max(0.0);
                out.push(FilterOp::Blur(px));
            }
            "drop-shadow" => {
                // drop-shadow(dx dy [blur] [color])，颜色省略时用黑色
                let toks: Vec<&str> = arg.split_whitespace().collect();
                let mut nums: Vec<f32> = Vec::new();
                let mut color = Color::rgba(0, 0, 0, 255);
                for tok in toks {
                    if let Some(c) = css::parse_color(tok) {
                        color = c;
                        continue;
                    }
                    if let Some(px) = css::parse_length(tok)
                        .and_then(|l| l.resolve_px(0.0, 16.0, 16.0))
                    {
                        nums.push(px);
                    } else if tok == "0" {
                        nums.push(0.0);
                    }
                }
                let dx = nums.first().copied().unwrap_or(0.0);
                let dy = nums.get(1).copied().unwrap_or(0.0);
                let blur = nums.get(2).copied().unwrap_or(0.0).max(0.0);
                out.push(FilterOp::DropShadow { dx, dy, blur, color });
            }
            _ => {}
        }
    }
    out
}

// ---------------------------------------------------------------- 4×4 矩阵（3D transform）

/// 行主序 4×4 矩阵，用于 3D transform 合成
#[derive(Clone, Copy, Debug)]
struct Mat4(pub [f32; 16]);

impl Mat4 {
    fn identity() -> Self {
        let mut m = [0.0f32; 16];
        m[0] = 1.0;
        m[5] = 1.0;
        m[10] = 1.0;
        m[15] = 1.0;
        Mat4(m)
    }
    fn mul(&self, o: &Mat4) -> Mat4 {
        let mut r = [0.0f32; 16];
        for row in 0..4 {
            for col in 0..4 {
                let mut s = 0.0;
                for k in 0..4 {
                    s += self.0[row * 4 + k] * o.0[k * 4 + col];
                }
                r[row * 4 + col] = s;
            }
        }
        Mat4(r)
    }
    fn translate(x: f32, y: f32, z: f32) -> Self {
        let mut m = Mat4::identity();
        m.0[3] = x;
        m.0[7] = y;
        m.0[11] = z;
        m
    }
    fn scale(x: f32, y: f32, z: f32) -> Self {
        let mut m = Mat4::identity();
        m.0[0] = x;
        m.0[5] = y;
        m.0[10] = z;
        m
    }
    fn rot_x(deg: f32) -> Self {
        let (s, c) = deg.to_radians().sin_cos();
        let mut m = Mat4::identity();
        m.0[5] = c;
        m.0[6] = -s;
        m.0[9] = s;
        m.0[10] = c;
        m
    }
    fn rot_y(deg: f32) -> Self {
        let (s, c) = deg.to_radians().sin_cos();
        let mut m = Mat4::identity();
        m.0[0] = c;
        m.0[2] = s;
        m.0[8] = -s;
        m.0[10] = c;
        m
    }
    fn rot_z(deg: f32) -> Self {
        let (s, c) = deg.to_radians().sin_cos();
        let mut m = Mat4::identity();
        m.0[0] = c;
        m.0[1] = -s;
        m.0[4] = s;
        m.0[5] = c;
        m
    }
    /// 绕任意轴 (x,y,z) 旋转 deg 度（Rodrigues 公式，rotate3d）
    fn rot_axis(x: f32, y: f32, z: f32, deg: f32) -> Self {
        let len = (x * x + y * y + z * z).sqrt();
        if len < 1e-6 {
            return Mat4::identity();
        }
        let (x, y, z) = (x / len, y / len, z / len);
        let (s, c) = deg.to_radians().sin_cos();
        let t = 1.0 - c;
        let mut m = Mat4::identity();
        m.0[0] = t * x * x + c;
        m.0[1] = t * x * y - s * z;
        m.0[2] = t * x * z + s * y;
        m.0[4] = t * x * y + s * z;
        m.0[5] = t * y * y + c;
        m.0[6] = t * y * z - s * x;
        m.0[8] = t * x * z - s * y;
        m.0[9] = t * y * z + s * x;
        m.0[10] = t * z * z + c;
        m
    }
    /// perspective(d)：m34 = -1/d
    fn persp(d: f32) -> Self {
        let mut m = Mat4::identity();
        if d > 0.0 {
            m.0[14] = -1.0 / d;
        }
        m
    }
}

/// 解析 transform：支持 2D（translate/scale/rotate/skew）与 3D 函数
/// （translateZ/translate3d/scaleZ/scale3d/rotateX/rotateY/rotateZ/rotate3d/perspective/matrix3d）。
/// 一旦出现 3D 函数就把整串 transform 合成为 4×4 矩阵存入 `m3`；纯 2D 走原有快路径。
fn parse_transform(lower: &str, font: f32, root_font: f32) -> Transform2D {
    let mut t = Transform2D::default();
    if lower.trim() == "none" {
        return t;
    }
    // 先扫一遍判断有没有 3D 函数
    let is3d = ["translatez(", "translate3d(", "scalez(", "scale3d(", "rotatex(", "rotatey(",
        "rotate3d(", "perspective(", "matrix3d("]
        .iter()
        .any(|k| lower.contains(k));
    let mut mat = Mat4::identity();
    let mut rest = lower;
    while let Some(open) = rest.find('(') {
        let name = rest[..open].trim().split_whitespace().last().unwrap_or("").to_string();
        let close = match rest[open..].find(')') {
            Some(c) => open + c,
            None => break,
        };
        let args: Vec<&str> =
            rest[open + 1..close].split([',', ' ']).filter(|s| !s.is_empty()).collect();
        let len = |i: usize| -> f32 {
            args.get(i)
                .and_then(|v| css::parse_length(v))
                .and_then(|l| l.resolve_px(0.0, font, root_font))
                .unwrap_or(0.0)
        };
        // 百分比平移保留 pct，px/em 正常解析（百分比的基准是元素自身盒尺寸）
        let len_pct = |i: usize| -> (f32, f32) {
            match args.get(i).and_then(|v| css::parse_length(v)) {
                Some(Length::Percent(p)) => (0.0, p),
                Some(Length::Calc(c)) => (c.px + font * c.em + root_font * c.rem, c.pct),
                Some(l) => (l.resolve_px(0.0, font, root_font).unwrap_or(0.0), 0.0),
                None => (0.0, 0.0),
            }
        };
        let num = |i: usize| -> f32 { args.get(i).and_then(|v| v.parse::<f32>().ok()).unwrap_or(1.0) };
        let num_or = |i: usize, d: f32| -> f32 { args.get(i).and_then(|v| v.parse::<f32>().ok()).unwrap_or(d) };
        let ang = |i: usize| -> f32 {
            let v = *args.get(i).unwrap_or(&"0");
            if let Some(x) = v.strip_suffix("deg") {
                x.parse::<f32>().unwrap_or(0.0)
            } else if let Some(x) = v.strip_suffix("rad") {
                x.parse::<f32>().map(|r| r.to_degrees()).unwrap_or(0.0)
            } else if let Some(x) = v.strip_suffix("turn") {
                x.parse::<f32>().map(|r| r * 360.0).unwrap_or(0.0)
            } else {
                v.parse::<f32>().unwrap_or(0.0)
            }
        };
        if is3d {
            let op = match name.as_str() {
                "translate" => Mat4::translate(len(0), if args.len() > 1 { len(1) } else { 0.0 }, 0.0),
                "translatex" => Mat4::translate(len(0), 0.0, 0.0),
                "translatey" => Mat4::translate(0.0, len(0), 0.0),
                "translatez" => Mat4::translate(0.0, 0.0, len(0)),
                "translate3d" => Mat4::translate(len(0), len(1), len(2)),
                "scale" => {
                    let (a, b) = (num(0), if args.len() > 1 { num(1) } else { num(0) });
                    Mat4::scale(a, b, 1.0)
                }
                "scalex" => Mat4::scale(num(0), 1.0, 1.0),
                "scaley" => Mat4::scale(1.0, num(0), 1.0),
                "scalez" => Mat4::scale(1.0, 1.0, num(0)),
                "scale3d" => Mat4::scale(num(0), num(1), num(2)),
                "rotate" => Mat4::rot_z(ang(0)),
                "rotatez" => Mat4::rot_z(ang(0)),
                "rotatex" => Mat4::rot_x(ang(0)),
                "rotatey" => Mat4::rot_y(ang(0)),
                "rotate3d" => Mat4::rot_axis(num(0), num(1), num(2), ang(3)),
                "skewx" => {
                    let mut m = Mat4::identity();
                    m.0[1] = ang(0).to_radians().tan();
                    m
                }
                "skewy" => {
                    let mut m = Mat4::identity();
                    m.0[4] = ang(0).to_radians().tan();
                    m
                }
                "perspective" => Mat4::persp(len(0)),
                "matrix3d" => {
                    if args.len() >= 16 {
                        let mut m = Mat4::identity();
                        for (i, a) in args.iter().take(16).enumerate() {
                            m.0[i] = a.parse::<f32>().unwrap_or(if i % 5 == 0 { 1.0 } else { 0.0 });
                        }
                        m
                    } else {
                        Mat4::identity()
                    }
                }
                _ => Mat4::identity(),
            };
            let _ = num_or;
            mat = mat.mul(&op);
        } else {
            match name.as_str() {
                "translate" => {
                    let (ax, ap) = len_pct(0);
                    let (ay, aq) = if args.len() > 1 { len_pct(1) } else { (0.0, 0.0) };
                    t.tx += ax;
                    t.tx_pct += ap;
                    t.ty += ay;
                    t.ty_pct += aq;
                }
                "translatex" => {
                    let (ax, ap) = len_pct(0);
                    t.tx += ax;
                    t.tx_pct += ap;
                }
                "translatey" => {
                    let (ay, aq) = len_pct(0);
                    t.ty += ay;
                    t.ty_pct += aq;
                }
                "scale" => {
                    t.sx *= num(0);
                    t.sy *= if args.len() > 1 { num(1) } else { num(0) };
                }
                "scalex" => t.sx *= num(0),
                "scaley" => t.sy *= num(0),
                "rotate" => t.rot_deg += ang(0),
                _ => {}
            }
        }
        rest = &rest[close + 1..];
    }
    if is3d {
        // translateZ(0) / 单位 matrix3d 没有实际 3D 效果：退回无变换，避免给整块区域开巨型离屏图层
        let is_ident = mat.0.iter().enumerate().all(|(i, v)| {
            let want = if i == 0 || i == 5 || i == 10 || i == 15 { 1.0 } else { 0.0 };
            (*v - want).abs() < 1e-5
        });
        if is_ident {
            return Transform2D::default();
        }
        t.m3 = Some(mat.0);
        // 供 2D 回退（如布局/命中测试）读取的近似分量
        t.tx = mat.0[3];
        t.ty = mat.0[7];
        t.sx = (mat.0[0] * mat.0[0] + mat.0[4] * mat.0[4]).sqrt().max(0.0001);
        t.sy = (mat.0[1] * mat.0[1] + mat.0[5] * mat.0[5]).sqrt().max(0.0001);
        t.rot_deg = 0.0;
    }
    t
}

/// 从字符串里抠出第一个 #hex 颜色（兼容 light-dark(#eee,#222) 这类函数）。
fn first_hex_color(raw: &str) -> Option<Color> {
    let bytes: Vec<char> = raw.chars().collect();
    for i in 0..bytes.len() {
        if bytes[i] == '#' {
            let mut j = i + 1;
            while j < bytes.len() && bytes[j].is_ascii_hexdigit() {
                j += 1;
            }
            let hex: String = bytes[i..j].iter().collect();
            if let Some(c) = css::parse_color(&hex) {
                return Some(c);
            }
        }
    }
    None
}

/// `@font-face` 注册表：字体族名 → 自定义槽位
static CUSTOM_FAMILIES: std::sync::OnceLock<
    std::sync::Mutex<std::collections::HashMap<String, u16>>,
> = std::sync::OnceLock::new();

fn custom_families() -> &'static std::sync::Mutex<std::collections::HashMap<String, u16>> {
    CUSTOM_FAMILIES.get_or_init(|| std::sync::Mutex::new(std::collections::HashMap::new()))
}

/// 把一份已加载的 `@font-face` 字体登记成可被 `font-family` 引用的族名。
pub fn register_font_family(name: &str, slot: u16) {
    custom_families()
        .lock()
        .unwrap()
        .insert(normalize_family_name(name), slot);
}

pub fn clear_font_families() {
    custom_families().lock().unwrap().clear();
}

fn normalize_family_name(n: &str) -> String {
    n.trim()
        .trim_matches(|c| c == '"' || c == '\'')
        .trim()
        .to_ascii_lowercase()
}

fn family_from(lower: &str) -> Family {
    // 先看有没有 @font-face 注册过的族名（按逗号顺序取第一个命中的）
    {
        let map = custom_families().lock().unwrap();
        if !map.is_empty() {
            for part in lower.split(',') {
                let name = normalize_family_name(part);
                if let Some(&i) = map.get(&name) {
                    return Family::Custom(i);
                }
            }
        }
    }
    let first = lower.split(',').next().unwrap_or("").trim();
    if lower.contains("mono") || lower.contains("courier") || lower.contains("consolas") {
        Family::Mono
    } else if first.contains("serif") && !first.contains("sans") {
        Family::Serif
    } else {
        Family::Sans
    }
}

fn apply_font_shorthand(style: &mut ComputedStyle, raw: &str, parent_font: f32, root_font: f32) {
    // `16px/1.6 system-ui,sans-serif` 这种写法：先把斜杠拆成空格
    let norm = raw.replace('/', " ");
    let toks = tokens(&norm);
    let mut idx = 0usize;
    while idx < toks.len() {
        let l = toks[idx].to_ascii_lowercase();
        if l == "bold" || l == "bolder" {
            style.font_weight = 700;
            idx += 1;
        } else if l == "lighter" {
            style.font_weight = 300;
            idx += 1;
        } else if l == "italic" || l == "oblique" {
            style.font_style = FontStyle::Italic;
            idx += 1;
        } else if l == "normal" || l == "small-caps" {
            idx += 1;
        } else {
            break;
        }
    }
    if idx < toks.len() {
        let l = toks[idx].to_ascii_lowercase();
        let is_size_unit = l.ends_with("px")
            || l.ends_with("pt")
            || l.ends_with("em")
            || l.ends_with("rem")
            || l.ends_with('%');
        if is_size_unit {
            if let Some(len) = css::parse_length(&l) {
                style.font_size = len
                    .resolve_px(parent_font, parent_font, root_font)
                    .unwrap_or(style.font_size)
                    .clamp(1.0, 400.0);
                idx += 1;
                if idx < toks.len() {
                    let lh = toks[idx].to_ascii_lowercase();
                    if let Ok(n) = lh.parse::<f32>() {
                        style.line_height_spec = LineHeightSpec::Number(n);
                        idx += 1;
                    } else if lh.ends_with("px") || lh.ends_with('%') || lh.ends_with("em") {
                        if let Some(len) = css::parse_length(&lh) {
                            style.line_height_spec = LineHeightSpec::Length(len);
                            idx += 1;
                        }
                    }
                }
            }
        }
    }
    if idx < toks.len() {
        style.family = family_from(&toks[idx..].join(",").to_ascii_lowercase());
    }
}

fn apply_border(style: &mut ComputedStyle, name: &str, raw: &str) {
    let toks = tokens(raw);
    let mut width: Option<f32> = None;
    let mut color: Option<Color> = None;
    let mut has_style = false;
    for t in &toks {
        let l = t.to_ascii_lowercase();
        if let Some(c) = css::parse_color(&l) {
            color = Some(c);
            continue;
        }
        if let Some(n) = css::parse_length(&l).and_then(|v| v.resolve_px(0.0, style.font_size, 16.0)) {
            width = Some(n);
            continue;
        }
        if matches!(l.as_str(), "solid" | "dotted" | "dashed" | "double" | "groove" | "ridge" | "inset" | "outset") {
            has_style = true;
            continue;
        }
        if l == "none" {
            has_style = false;
            width = Some(0.0);
        }
    }
    let w = width.unwrap_or(if has_style { 1.0 } else { 0.0 });
    let set_color = |style: &mut ComputedStyle, idx: usize, c: Color| style.border_colors[idx] = c;
    match name {
        "border" => {
            style.border.set(w, w, w, w);
            if let Some(c) = color {
                style.border_colors = [c; 4];
            }
        }
        "border-color" => {
            if let Some(c) = color {
                style.border_colors = [c; 4];
            }
        }
        "border-width" => style.border.set(w, w, w, w),
        "border-top" => {
            style.border.top = w;
            if let Some(c) = color {
                set_color(style, 0, c);
            }
        }
        "border-right" => {
            style.border.right = w;
            if let Some(c) = color {
                set_color(style, 1, c);
            }
        }
        "border-bottom" => {
            style.border.bottom = w;
            if let Some(c) = color {
                set_color(style, 2, c);
            }
        }
        "border-left" => {
            style.border.left = w;
            if let Some(c) = color {
                set_color(style, 3, c);
            }
        }
        "border-top-width" => style.border.top = w,
        "border-right-width" => style.border.right = w,
        "border-bottom-width" => style.border.bottom = w,
        "border-left-width" => style.border.left = w,
        "border-top-color" => {
            if let Some(c) = color.or_else(|| css::parse_color(raw)) {
                set_color(style, 0, c);
            }
        }
        "border-bottom-color" => {
            if let Some(c) = color.or_else(|| css::parse_color(raw)) {
                set_color(style, 2, c);
            }
        }
        _ => {}
    }
}

fn tokens(raw: &str) -> Vec<String> {
    let mut out = Vec::new();
    let mut cur = String::new();
    let mut depth = 0;
    for c in raw.chars() {
        match c {
            '(' => {
                depth += 1;
                cur.push(c);
            }
            ')' => {
                depth -= 1;
                cur.push(c);
            }
            c if (c.is_whitespace() || c == ',') && depth == 0 => {
                if !cur.is_empty() {
                    out.push(std::mem::take(&mut cur));
                }
            }
            _ => cur.push(c),
        }
    }
    if !cur.is_empty() {
        out.push(cur);
    }
    out
}

/// 1~4 值展开成 [top,right,bottom,left]
fn four_values(raw: &str) -> Option<[String; 4]> {
    let toks = tokens(raw);
    match toks.len() {
        1 => Some([toks[0].clone(), toks[0].clone(), toks[0].clone(), toks[0].clone()]),
        2 => Some([toks[0].clone(), toks[1].clone(), toks[0].clone(), toks[1].clone()]),
        3 => Some([toks[0].clone(), toks[1].clone(), toks[2].clone(), toks[1].clone()]),
        4 => Some([toks[0].clone(), toks[1].clone(), toks[2].clone(), toks[3].clone()]),
        _ => None,
    }
}

/// 为整棵树计算样式。
/// 按「最右复合选择器的 key」给规则分桶：每个元素只查 id/class/tag/通配 四个桶，
/// 不用对 5000 条规则逐条跑选择器匹配（apple.com 首页有 5041 条规则、1400+ 元素）。
struct RuleSet<'a> {
    by_id: HashMap<&'a str, Vec<(usize, &'a Rule)>>,
    by_class: HashMap<&'a str, Vec<(usize, &'a Rule)>>,
    by_tag: HashMap<&'a str, Vec<(usize, &'a Rule)>>,
    universal: Vec<(usize, &'a Rule)>,
}

impl<'a> RuleSet<'a> {
    fn build(sheets: &'a [Stylesheet], vw: f32) -> RuleSet<'a> {
        let mut rs = RuleSet {
            by_id: HashMap::new(),
            by_class: HashMap::new(),
            by_tag: HashMap::new(),
            universal: Vec::new(),
        };
        let mut idx = 0usize;
        for sheet in sheets {
            for rule in &sheet.rules {
                let i = idx;
                idx += 1;
                if let Some(m) = &rule.media {
                    if !css::media_matches(m, vw) {
                        continue;
                    }
                }
                for sel in &rule.selectors {
                    let Some(last) = sel.parts.last() else { continue };
                    if let Some(id) = &last.id {
                        rs.by_id.entry(id.as_str()).or_default().push((i, rule));
                    } else if let Some(cls) = last.classes.first() {
                        rs.by_class.entry(cls.as_str()).or_default().push((i, rule));
                    } else if let Some(tag) = &last.tag {
                        rs.by_tag.entry(tag.as_str()).or_default().push((i, rule));
                    } else {
                        rs.universal.push((i, rule));
                    }
                }
            }
        }
        rs
    }

    fn candidates(&self, doc: &Doc, el: NodeId, out: &mut Vec<(usize, &'a Rule)>) {
        out.clear();
        out.extend_from_slice(&self.universal);
        if let Some(tag) = doc.tag(el) {
            if let Some(v) = self.by_tag.get(tag) {
                out.extend_from_slice(v);
            }
        }
        if let Some(id) = doc.attr(el, "id") {
            if let Some(v) = self.by_id.get(id) {
                out.extend_from_slice(v);
            }
        }
        if let Some(cls) = doc.attr(el, "class") {
            for c in cls.split_whitespace() {
                if let Some(v) = self.by_class.get(c) {
                    out.extend_from_slice(v);
                }
            }
        }
        out.sort_unstable_by_key(|(i, _)| *i);
        out.dedup_by_key(|(i, _)| *i);
    }
}

pub fn compute_tree(
    doc: &Doc,
    sheets: &[Stylesheet],
    viewport_width: f32,
    viewport_height: f32,
) -> Vec<Option<Rc<ComputedStyle>>> {
    let set = RuleSet::build(sheets, viewport_width);
    let mut out: Vec<Option<Rc<ComputedStyle>>> = vec![None; doc.nodes.len()];
    walk(doc, 0, None, &set, viewport_width, viewport_height, 16.0, &mut out);
    out
}

fn walk(
    doc: &Doc,
    id: NodeId,
    parent: Option<&ComputedStyle>,
    rules: &RuleSet<'_>,
    vw: f32,
    vh: f32,
    root_font: f32,
    out: &mut Vec<Option<Rc<ComputedStyle>>>,
) {
    if doc.is_element(id) {
        let style = compute_with_set(doc, id, parent, rules, vw, vh, root_font);
        let rf = if doc.tag(id) == Some("html") { style.font_size } else { root_font };
        let rc = Rc::new(style);
        let for_children = rc.clone();
        out[id] = Some(rc);
        for &c in doc.children(id) {
            walk(doc, c, Some(&for_children), rules, vw, vh, rf, out);
        }
    } else {
        for &c in doc.children(id) {
            walk(doc, c, parent, rules, vw, vh, root_font, out);
        }
    }
}


/// 在 `compute_tree` 基础上叠加 `@keyframes` 动画（`t_ms` 为页面时间）。
/// 带 `:hover` 的一帧样式：先算「无悬停」基线，再算「悬停」结果，
/// 对声明了 `transition` 的元素按时间在两者之间插值（颜色/不透明度/圆角/边框色）。
pub fn compute_tree_hover(
    doc: &Doc,
    sheets: &[Stylesheet],
    viewport_width: f32,
    viewport_height: f32,
    t_ms: f32,
    hovered: &[NodeId],
) -> Vec<Option<Rc<ComputedStyle>>> {
    if hovered.is_empty() {
        crate::css::set_hovered(Vec::new());
        return compute_tree_at(doc, sheets, viewport_width, viewport_height, t_ms);
    }
    crate::css::set_hovered(Vec::new());
    let base = compute_tree(doc, sheets, viewport_width, viewport_height);
    crate::css::set_hovered(hovered.to_vec());
    let mut hot = compute_tree_at(doc, sheets, viewport_width, viewport_height, t_ms);
    crate::css::set_hovered(Vec::new());
    for id in 0..hot.len() {
        let (Some(h), Some(b)) = (hot[id].clone(), base[id].clone()) else {
            continue;
        };
        let Some(ms) = h.transition_ms else { continue };
        if ms <= 1.0 {
            continue;
        }
        let k = ease_apply(h.transition_ease, (t_ms / ms).clamp(0.0, 1.0));
        if k >= 1.0 {
            continue;
        }
        let mut st = (*h).clone();
        st.background = mix_color(b.background, h.background, k);
        st.color = mix_color(b.color, h.color, k);
        st.opacity = b.opacity + (h.opacity - b.opacity) * k;
        st.border_radius = b.border_radius + (h.border_radius - b.border_radius) * k;
        for i in 0..4 {
            st.border_colors[i] = mix_color(b.border_colors[i], h.border_colors[i], k);
        }
        hot[id] = Some(Rc::new(st));
    }
    hot
}

/// 过渡缓动：按 (种类, 控制点) 把线性进度映射成曲线进度
///
/// 种类：0 = `linear`，1..=4 = CSS 的 `ease / ease-in / ease-out / ease-in-out`
/// （各自对应一条三次贝塞尔），5 = 作者写的 `cubic-bezier(a,b,c,d)`。
pub fn ease_apply(e: (u8, [f32; 4]), t: f32) -> f32 {
    let t = t.clamp(0.0, 1.0);
    if e.0 == 0 {
        return t;
    }
    let [x1, y1, x2, y2] = e.1;
    let bez = |a: f32, b: f32, s: f32| {
        let u = 1.0 - s;
        3.0 * u * u * s * a + 3.0 * u * s * s * b + s * s * s
    };
    // 解 x(s) = t：牛顿迭代，导数接近 0 时退回二分
    let mut s = t;
    for _ in 0..8 {
        let x = bez(x1, x2, s) - t;
        if x.abs() < 1e-6 {
            break;
        }
        let d = 3.0 * (1.0 - s) * (1.0 - s) * x1
            + 6.0 * (1.0 - s) * s * (x2 - x1)
            + 3.0 * s * s * (1.0 - x2);
        if d.abs() < 1e-5 {
            break;
        }
        s = (s - x / d).clamp(0.0, 1.0);
    }
    bez(y1, y2, s).clamp(0.0, 1.0)
}

fn mix_color(a: crate::css::Color, b: crate::css::Color, k: f32) -> crate::css::Color {
    let m = |x: u8, y: u8| -> u8 { (x as f32 + (y as f32 - x as f32) * k).round() as u8 };
    crate::css::Color {
        r: m(a.r, b.r),
        g: m(a.g, b.g),
        b: m(a.b, b.b),
        a: m(a.a, b.a),
    }
}

pub fn compute_tree_at(
    doc: &Doc,
    sheets: &[Stylesheet],
    viewport_width: f32,
    viewport_height: f32,
    t_ms: f32,
) -> Vec<Option<Rc<ComputedStyle>>> {
    let mut out = compute_tree(doc, sheets, viewport_width, viewport_height);
    for id in 0..out.len() {
        let Some(st) = out[id].clone() else { continue };
        let Some(anim) = st.anim.clone() else { continue };
        let Some(kf) = sheets.iter().rev().find_map(|sh| sh.keyframes_for(&anim.name)) else {
            continue;
        };
        let frames = &kf.frames;
        if frames.is_empty() {
            continue;
        }
        let mut style = (*st).clone();
        let mut names: Vec<&str> = Vec::new();
        for f in frames {
            for d in &f.decls {
                if !names.contains(&d.name.as_str()) {
                    names.push(&d.name);
                }
            }
        }
        let p = animation_progress(&anim, t_ms);
        for name in names {
            let sample = |edge: bool| -> Option<(f32, &str)> {
                let mut best: Option<(f32, &str)> = None;
                for f in frames {
                    for d in &f.decls {
                        if d.name != name {
                            continue;
                        }
                        let ok = if edge {
                            f.offset <= p
                        } else {
                            f.offset >= p
                        };
                        if !ok {
                            continue;
                        }
                        let better = match best {
                            None => true,
                            Some((o, _)) => {
                                if edge {
                                    f.offset > o
                                } else {
                                    f.offset < o
                                }
                            }
                        };
                        if better {
                            best = Some((f.offset, d.raw.trim()));
                        }
                    }
                }
                best
            };
            let lo = sample(true);
            let hi = sample(false);
            let value = match (lo, hi) {
                (Some((oa, a)), Some((ob, b))) => {
                    if (ob - oa).abs() < 1e-6 {
                        a.to_string()
                    } else {
                        lerp_value(name, a, b, (p - oa) / (ob - oa))
                    }
                }
                // 区间外沿用最近的那一帧
                (Some((_, a)), None) => a.to_string(),
                (None, Some((_, b))) => b.to_string(),
                (None, None) => continue,
            };
            let fs = style.font_size;
            apply_declaration(
                &mut style,
                name,
                &value,
                fs,
                16.0,
                viewport_width,
                viewport_height,
            );
        }
        out[id] = Some(Rc::new(style));
    }
    out
}

/// `steps(4)` / `steps(4, end)` → 4；解析失败返回 0（当作连续）
fn parse_steps(tok: &str) -> u16 {
    let inner = tok
        .trim_start_matches("steps(")
        .trim_end_matches(')')
        .split(',')
        .next()
        .unwrap_or("")
        .trim();
    inner.parse::<u16>().unwrap_or(0)
}

fn animation_progress(anim: &AnimSpec, t_ms: f32) -> f32 {
    let dur = if anim.duration_ms > 0.0 { anim.duration_ms } else { 1.0 };
    let mut t = t_ms - anim.delay_ms;
    // 结束时间点：无限循环时为无穷
    let total = if anim.iterations < 0.0 {
        f32::INFINITY
    } else {
        dur * anim.iterations.max(1.0)
    };
    // fill-mode：延迟期用 backwards/both 的首帧
    if t < 0.0 {
        if anim.fill_mode == 2 || anim.fill_mode == 3 {
            return 0.0;
        }
        t = 0.0;
    }
    if t >= total {
        // forwards/both 停在末帧；none/backwards 也是末帧（已经跑完）
        return 1.0;
    }
    let iter = (t / dur).floor();
    let mut p = (t / dur) - iter;
    // alternate / alternate-reverse：奇数轮反向
    if (anim.direction == 2 || anim.direction == 3) && (iter as i64) % 2 != 0 {
        p = 1.0 - p;
    }
    // reverse / alternate-reverse 再整体反向一次
    if anim.direction == 1 || anim.direction == 3 {
        p = 1.0 - p;
    }
    if p < 0.0 {
        p += 1.0;
    }
    if anim.steps > 0 {
        // steps(n)：每一格是常量，跳到格首
        let n = anim.steps as f32;
        p = (p * n).floor() / n;
        return p.clamp(0.0, 1.0);
    }
    if !anim.linear {
        // ease-in-out 的近似（三次贝塞尔 0.42,0,0.58,1）
        p = p * p * (3.0 - 2.0 * p);
    }
    p
}

/// 两个关键帧值之间插值：颜色走 rgba 通道，数字/长度按单位插值。
/// 把 `translateX(20px)` 拆成 ("translateX", "20px")
fn split_func(v: &str) -> Option<(String, String)> {
    let open = v.find('(')?;
    let close = v.rfind(')')?;
    if close <= open {
        return None;
    }
    Some((v[..open].trim().to_string(), v[open + 1..close].trim().to_string()))
}

fn lerp_value(name: &str, a: &str, b: &str, k: f32) -> String {
    let k = k.clamp(0.0, 1.0);
    // 函数式值（transform 的 translateX/scale/rotate 等）：同名函数插值括号里的数字
    if let (Some((fa, ia)), Some((fb, ib))) = (split_func(a), split_func(b)) {
        if fa == fb {
            let (na, ua) = split_number(&ia);
            let (nb, ub) = split_number(&ib);
            if let (Some(va), Some(vb)) = (na, nb) {
                let v = va + (vb - va) * k;
                let unit = if ub.is_empty() { ua } else { ub };
                return format!("{}({}{})", fa, v, unit);
            }
        }
    }
    if let (Some(ca), Some(cb)) = (crate::css::parse_color(a), crate::css::parse_color(b)) {
        let mix = |x: u8, y: u8| -> u8 { (x as f32 + (y as f32 - x as f32) * k).round() as u8 };
        return format!(
            "rgba({},{},{},{})",
            mix(ca.r, cb.r),
            mix(ca.g, cb.g),
            mix(ca.b, cb.b),
            (mix(ca.a, cb.a) as f32 / 255.0 * 1000.0).round() / 1000.0
        );
    }
    let (na, ua) = split_number(a);
    let (nb, ub) = split_number(b);
    if let (Some(va), Some(vb)) = (na, nb) {
        if ua == ub || ub.is_empty() || ua.is_empty() {
            let v = va + (vb - va) * k;
            let unit = if ub.is_empty() { ua } else { ub };
            let rounded = (v * 1000.0).round() / 1000.0;
            if unit.is_empty() {
                return format!("{rounded}");
            }
            return format!("{rounded}{unit}");
        }
    }
    // 不能插值的离散属性（如 display）取后一帧
    if k >= 0.5 {
        b.to_string()
    } else {
        a.to_string()
    }
}

/// 把 `12px` / `0.5` / `-3em` 拆成数值与单位
fn split_number(s: &str) -> (Option<f32>, &str) {
    let t = s.trim();
    let end = t
        .char_indices()
        .find(|(i, c)| !(*c == '-' && *i == 0) && !(c.is_ascii_digit() || *c == '.' || *c == '-'))
        .map(|(i, _)| i)
        .unwrap_or(t.len());
    let (num, unit) = t.split_at(end);
    (num.parse::<f32>().ok(), unit)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::html;

    #[test]
    fn transform3d_and_drop_shadow_parse() {
        let t = parse_transform("translatez(0px) rotatey(60deg)", 16.0, 16.0);
        assert!(t.m3.is_some(), "含 3D 函数应走 4×4 矩阵");
        let h = t.homography(None).unwrap();
        let x = h[0] * 50.0 + h[1] * 0.0 + h[2];
        let w = h[6] * 50.0 + h[7] * 0.0 + h[8];
        assert!((x / w - 25.0).abs() < 0.1, "rotateY(60) 后 x'≈25，实际 {}", x / w);
        // 不带 perspective() 的 rotateY 是正交投影，w 恒为 1
        assert!((w - 1.0).abs() < 1e-4);
        // perspective() 进入矩阵后产生透视除法
        let t2 = parse_transform("perspective(200px) rotatey(60deg)", 16.0, 16.0);
        let h2 = t2.homography(None).unwrap();
        let w2 = h2[6] * 50.0 + h2[8];
        assert!(w2 > 1.0, "右侧（z<0 远处）w 应 >1，实际 {w2}");
        // 2D 函数仍然走快路径
        let t3 = parse_transform("translate(10px, 20px) scale(2)", 16.0, 16.0);
        assert!(t3.m3.is_none());
        assert_eq!((t3.tx, t3.ty, t3.sx), (10.0, 20.0, 2.0));
        let ops = parse_filter("drop-shadow(4px 6px 2px #ff0000)");
        assert_eq!(ops.len(), 1);
        match ops[0] {
            FilterOp::DropShadow { dx, dy, blur, color } => {
                assert_eq!((dx, dy, blur), (4.0, 6.0, 2.0));
                assert_eq!((color.r, color.g, color.b), (255, 0, 0));
            }
            other => panic!("应解析成 DropShadow，得到 {other:?}"),
        }
    }

    #[test]
    fn filter_ops_parse_and_apply() {
        let ops = parse_filter("grayscale(1) brightness(50%) blur(2px)");
        assert_eq!(
            ops,
            vec![FilterOp::Grayscale(1.0), FilterOp::Brightness(0.5), FilterOp::Blur(2.0)]
        );
        assert!(parse_filter("none").is_empty());
        let mut bmp = crate::png::Bitmap::new(2, 2, [255, 0, 0, 255]);
        crate::paint::apply_filter_ops(&mut bmp, &parse_filter("invert(1)"), 1.0);
        assert_eq!(bmp.get(0, 0), [0, 255, 255, 255]);
        let mut b2 = crate::png::Bitmap::new(2, 2, [255, 0, 0, 255]);
        crate::paint::apply_filter_ops(&mut b2, &parse_filter("grayscale(1)"), 1.0);
        let g = b2.get(0, 0);
        assert!(g[0] == g[1] && g[1] == g[2] && (40..70).contains(&g[0]), "red→灰度应约 54，得到 {:?}", g);
    }

    fn style_of(html_src: &str, tag: &str) -> ComputedStyle {
        let doc = html::parse(html_src);
        let ua = Stylesheet::parse_ua(UA_CSS);
        let styles = compute_tree(&doc, &[ua], 1024.0, 768.0);
        let el = doc.find_tag(tag).unwrap();
        (*styles[el].clone().unwrap()).clone()
    }

    #[test]
    fn font_face_registration() {
        let Ok(data) = std::fs::read("/usr/share/fonts/truetype/dejavu/DejaVuSans.ttf") else {
            return;
        };
        let Some(face) = crate::font::Face::from_bytes(data) else { return };
        let mut fonts = crate::font::Fonts::load_default();
        let idx = fonts.add_custom_face(face, "test".into());
        register_font_family("Prism Display", idx as u16);
        assert_eq!(
            family_from("'prism display', monospace"),
            Family::Custom(idx as u16)
        );
        assert_eq!(family_from("'not registered', monospace"), Family::Mono);
        clear_font_families();
        assert_eq!(family_from("'prism display'"), Family::Sans);
    }

    #[test]
    fn keyframes_interpolate() {
        let doc = html::parse("<body><div id='d'>x</div></body>");
        let ua = Stylesheet::parse_ua(UA_CSS);
        let author = Stylesheet::parse(
            "@keyframes fade { from { opacity: 0; width: 0px } 50% { opacity: 0.4 } to { opacity: 1; width: 100px } } #d { animation: fade 1000ms linear }",
        );
        let sheets = [ua, author];
        let el = doc.find_tag("div").unwrap();
        let at = |t: f32| {
            let tree = compute_tree_at(&doc, &sheets, 1024.0, 768.0, t);
            tree[el].as_ref().unwrap().clone()
        };
        assert!((at(0.0).opacity - 0.0).abs() < 0.01);
        assert!((at(250.0).opacity - 0.2).abs() < 0.02);
        assert!((at(500.0).opacity - 0.4).abs() < 0.02);
        assert!((at(1000.0).opacity - 1.0).abs() < 0.01);
        match at(500.0).width {
            Length::Px(v) => assert!((v - 50.0).abs() < 1.0, "width 插值 {v}"),
            _ => panic!("width 应为 px"),
        }
    }

    #[test]
    fn animation_iteration_and_delay() {
        let doc = html::parse("<body><p id='p'>x</p></body>");
        let ua = Stylesheet::parse_ua(UA_CSS);
        let author = Stylesheet::parse(
            "@keyframes blink { 0% { opacity: 1 } 100% { opacity: 0 } } #p { animation: blink 100ms linear 50ms infinite }",
        );
        let sheets = [ua, author];
        let el = doc.find_tag("p").unwrap();
        let at = |t: f32| compute_tree_at(&doc, &sheets, 1024.0, 768.0, t)[el]
            .as_ref()
            .unwrap()
            .opacity;
        assert!((at(0.0) - 1.0).abs() < 0.05, "延迟内保持首帧");
        assert!((at(100.0) - 0.5).abs() < 0.05);
        assert!((at(150.0) - 1.0).abs() < 0.05, "循环回到首帧");
    }

    #[test]
    fn ua_heading() {
        let s = style_of("<body><h1>t</h1></body>", "h1");
        assert_eq!(s.font_size, 32.0);
        assert!(s.is_bold());
        assert_eq!(s.display, Display::Block);
    }

    #[test]
    fn inline_style_wins() {
        let s = style_of("<body><p style='color: red; font-size: 20px'>t</p></body>", "p");
        assert_eq!(s.color, Color::rgba(255, 0, 0, 255));
        assert_eq!(s.font_size, 20.0);
    }

    #[test]
    fn author_sheet() {
        let doc = html::parse("<body><p id='a' class='x'>t</p><p>u</p></body>");
        let ua = Stylesheet::parse_ua(UA_CSS);
        let author = Stylesheet::parse("p { color: #123456 } #a { color: #ff0000 }");
        let styles = compute_tree(&doc, &[ua, author], 1024.0, 768.0);
        let p = doc.find_tag("p").unwrap();
        assert_eq!(styles[p].as_ref().unwrap().color, Color::rgba(255, 0, 0, 255));
    }

    #[test]
    fn text_style_drops_block_background() {
        // 块元素的底色/内边距不能进入行盒，否则每行都会盖掉上一行的下半截
        let block = style_of(
            "<body><div style='background:#ffe9c8;padding:8px;border:1px solid #000;font-size:13px'>t</div></body>",
            "div",
        );
        assert!(block.background.a > 0);
        assert_eq!(block.padding.top, 8.0);

        let text = block.for_text(false);
        assert_eq!(text.background.a, 0);
        assert_eq!(text.padding.top, 0.0);
        assert_eq!(text.border.top, 0.0);
        assert_eq!(text.font_size, 13.0, "可继承属性必须保留");
        assert_eq!(text.color, block.color);

        // 行内盒的背景要留着，那才是真的"行内背景"
        let inline = block.for_text(true);
        assert_eq!(inline.background, block.background);
        assert_eq!(inline.padding.left, 8.0);
    }

    #[test]
    fn easing_curves() {
        assert!((ease_apply((0, [0.0, 0.0, 1.0, 1.0]), 0.5) - 0.5).abs() < 1e-4);
        // CSS ease 在 0.5 处约 0.802
        assert!((ease_apply((1, [0.25, 0.1, 0.25, 1.0]), 0.5) - 0.80).abs() < 0.03);
        // ease-in 起步慢、ease-out 起步快
        assert!(ease_apply((2, [0.42, 0.0, 1.0, 1.0]), 0.5) < 0.35);
        assert!(ease_apply((3, [0.0, 0.0, 0.58, 1.0]), 0.5) > 0.65);
        // 两端固定
        for k in 0..6u8 {
            assert_eq!(ease_apply((k, [0.25, 0.1, 0.25, 1.0]), 0.0), 0.0);
            assert!((ease_apply((k, [0.25, 0.1, 0.25, 1.0]), 1.0) - 1.0).abs() < 1e-4);
        }
    }

    #[test]
    fn hover_transition_interpolates() {
        let doc = crate::html::parse(
            "<html><body><div class='c'>x</div></body></html>",
        );
        let sh = Stylesheet::parse(
            ".c{background:#000000;color:#000000;border-radius:0px;transition:background-color 100ms linear}\
             .c:hover{background:#ffffff;color:#ffffff;border-radius:20px}",
        );
        let el = doc.find_tag("div").unwrap();
        let mid = compute_tree_hover(&doc, &[sh.clone()], 600.0, 400.0, 50.0, &[el]);
        let st = mid[el].clone().unwrap();
        assert!(st.background.r > 90 && st.background.r < 200, "中间帧背景 {}", st.background.r);
        assert!(st.border_radius > 5.0 && st.border_radius < 15.0, "圆角 {}", st.border_radius);
        let done = compute_tree_hover(&doc, &[sh.clone()], 600.0, 400.0, 200.0, &[el]);
        let st2 = done[el].clone().unwrap();
        assert_eq!(st2.background.r, 255, "终态背景");
        assert!((st2.border_radius - 20.0).abs() < 0.5, "终态圆角 {}", st2.border_radius);
        let plain = compute_tree_hover(&doc, &[sh], 600.0, 400.0, 200.0, &[]);
        assert_eq!(plain[el].clone().unwrap().background.r, 0, "未悬停保持原色");
    }
}
