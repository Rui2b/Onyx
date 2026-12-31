# Prism / Onyx 架构说明

[English](ARCHITECTURE.md) | **简体中文**

本文记录每个模块的算法选择、数据结构，以及踩过的坑。目标读者是想读懂或继续改这套代码的人。

---

## 0. 总体数据流

```
   ┌─────────┐   bytes    ┌──────────┐   DOM    ┌───────────┐  style  ┌───────────────┐
   │ net.rs  │──────────▶ │ html.rs  │────────▶ │  dom.rs   │───────▶ │  style.rs     │
   └─────────┘            └──────────┘          └───────────┘         └───────┬───────┘
        ▲                                                     css.rs ──┐     │ ComputedStyle 树
        │ URL                                                  ▲       │     ▼
   ┌─────────┐                                                 │       │  ┌───────────┐
   │ url.rs  │─────────────────────────────────────────────────┘       └─▶│ layout.rs │
   └─────────┘                                                             └─────┬─────┘
                                                                                 │ 盒树
                                  font.rs / cff.rs ─────────────────────────┐│
                                                                           ▼▼
                                                                     ┌───────────┐
                     deflate.rs / png.rs ◀─────────────────────────── │ paint.rs  │
                     （jpeg.rs 供布局阶段的 <img> 解码）               └───────────┘
```

`main.rs` 只做四件事：解释命令行、按顺序调用上述模块、把 JS 引擎接到 DOM 上（`DocHost`）、打印指标。

一轮完整渲染是：`net` 取字节 → `html/dom` 建树 → `css/style` 算样式（**在这之前先跑 `js.rs`，因为脚本可能改 DOM 与内联样式**）→ `layout` 排盒树 → `paint` 光栅化（`font/cff` 供字形，`png/jpeg/gif/svg` 供图片）→ `png/deflate` 编码。`window.rs` 把这条链包进一个 X11 事件循环，点击时只重跑「样式 → 布局 → 绘制」这三步。

---

## 1. URL（`url.rs`）

只实现渲染需要的子集：`scheme://host[:port]/path?query#frag`、相对路径（`./`、`../`）、协议相对（`//host/x`）、百分号编码与解码。没有 IDN 转 punycode（依赖系统的 `libidn` 属于第三方，暂不做）。

## 2. 网络（`net.rs`）

- 自己拼请求行与头部，只发必要的几个头（`Host`、`User-Agent`、`Accept`、`Accept-Encoding: gzip, deflate`、`Connection: close`），不发 `Connection: keep-alive` —— 每个页面渲染结束就断开，避免连接状态机。
- 响应解析：状态行 → 头部 → 按 `Transfer-Encoding: chunked` 逐块读取，或按 `Content-Length` 读取，两者都没有就读到 EOF。
- 压缩：`gzip`/`deflate` 用**自己的 inflate** 解（`deflate.rs`），不引 `flate2`。
- 重定向：301/302/303/307/308 跟随，最多 5 跳，相对 `Location` 会基于当前 URL 解析。
- TLS：`rustls` 0.23 + `ring`（纯 Rust 密码学实现，不用 C）。根证书 = 内置的 Mozilla 根池（`webpki-roots`）+ **系统 CA 文件**（解析 `/etc/ssl/certs/ca-certificates.crt` 的 PEM，自己写的 `base64_decode`）。
  - 为什么要加系统 CA：本机 HTTPS 走企业 MITM 代理，证书链的根只在系统信任库里，`webpki-roots` 不认识，会报 `UnknownIssuer`。浏览器必须在「内置根池」之外再信系统根，这本来就是 Chrome/Firefox 的行为。

## 3. HTML（`html.rs` + `dom.rs`）

**词法**：一个手写状态机（`Data / TagOpen / TagName / BeforeAttrName / AttrName / AfterAttrName / BeforeAttrValue / AttrValue(单双引号) / Comment / Doctype / RawText`），不回溯、不分配中间 token 向量，直接驱动树构建。

**树构建**只做渲染必需的「宽容解析」：
- 隐式补 `html / head / body`；
- 隐式结束 `p`（遇到块级开始标签）、`li`、`dt`、`dd`、`td`、`tr`、`option`；
- 空元素（`br / img / meta / link / hr / input` 等）不入栈；
- `script / style / title / textarea` 走 rawtext，只认自己的结束标签；
- 相邻文本节点合并（`append_text`），减少后续布局的 run 数量；
- 字符实体：`&amp; &lt; &gt; &quot; &nbsp; &copy;` 等命名实体 + `&#NN;` + `&#xNN;`。

`dom.rs` 用 **arena**（`Vec<Node>` + `usize` 索引）而不是 `Rc<RefCell<>>`：布局和绘制都要反复遍历树，索引式访问没有借用检查开销，也不用处理循环引用。

## 4. CSS（`css.rs` + `style.rs`）

**解析**：按 `{ }` 切块，`@media` 递归一层，声明按 `:` 切成 `(name, value, important)`。选择器编译成 `Vec<SimpleSelector>` + `Vec<Combinator>`，`matches()` 从右往左匹配（标准做法，遇到不匹配立刻失败）。

**特异性**用 `(id, class, tag)` 三元组，行内 `style` 记为 `(1_000_000, 0, 0)` 保证压过所有规则。

**层叠顺序**：`(!important, 特异性, 来源顺序)`。这里有个容易踩的坑：来源顺序必须是**跨样式表全局递增**的，不能每张表从 0 重新计数，否则 UA 样式表里靠后的规则（比如 `a[href]` 的下划线）会盖住作者样式表里靠前的规则。第一版就是每张表独立编号，导致 `.nav a { text-decoration: none }` 失效，链接一片下划线。

**单位**：`px / em / rem / % / pt / vh / vw`。`em` 依赖父级 `font-size`，所以计算在递归下降时进行（父样式已就绪）；`vh/vw` 在应用声明前先按视口替换成 `px`（`subst_viewport_units`），这样 `padding: 25vh` 这种也能直接用。

**简写**：`margin / padding`（1~4 值）、`border`（宽度 + 样式 + 颜色，支持 `border-left` 这种单边，四边宽度与颜色独立存储 `[f32;4]` / `[Color;4]`）、`font`（`16px/1.6 system-ui, sans-serif` 这种带行高的写法）。`background` 会从 `light-dark(#eee,#222)` 里把第一个十六进制颜色抠出来。

## 5. 字体（`font.rs`）

**解析**：直接读 `head / hhea / maxp / cmap / hmtx / loca / glyf`。
- `cmap` 支持 format 4（BMP）与 format 12（增补平面），取 Unicode 到 glyph id 的映射。
- 轮廓：简单字形读轮廓点数组 + 端点数组，复合字形按 2.14 定点数做变换（平移/缩放/旋转），递归展开。
- 二次贝塞尔用自适应细分（按控制点到弦的距离决定细分数）展平成多边形。

**光栅化**（`rasterize`）：
1. 把字形边界缩放到 `px` 尺寸，落在 4×4 的超采样网格上；
2. 每个子扫描线求与多边形边的交点，按**非零环绕规则**排序填充；
3. 每个像素统计 16 个子采样里被覆盖的比例，得到 0~255 的覆盖率；
4. 绘制时按覆盖率与目标颜色做 alpha 混合，天然抗锯齿。

**字体槽位**：13 个（sans / serif / mono × 常规/粗/斜/粗斜 + 1 个 CJK 槽）。槽位公式 `base + italic*2 + bold` —— 第一版这里写反了，`h1` 里的粗体全变成了斜体。CJK 槽独立回退，缺字先查对应族，查不到再查 CJK 槽。

**合成字体**：没有真正的粗体字重时，用「同一字形向右 0.32px 再画一遍」模拟加粗（`synth_bold`）；斜体用剪切矩阵近似。

**缓存**：字形位图按 `(glyph_id, size 量化到 0.25px, synth_bold)` 缓存，宽度缓存同理。中文页面的字形缓存命中率很高。字体数据（`.ttf` 的几 MB 字节）用 `Arc<Vec<u8>>` 共享，多线程绘制时每线程只是克隆一份指针，不用复制字库。

### 5.1 CFF / OpenType（`cff.rs`）

中文的现代字体（Noto Sans CJK、思源系列）都是 **CFF 轮廓**，字形不是 `glyf` 里的点，而是一段 **Type 2 charstring 程序**。这套实现按 CFF 规范逐层剥：

1. **INDEX**：`count | offSize | offsets | data`。坑在结尾位置：`end = data_base + last_offset`（`data_base = offBase + (count+1)*offSize - 1`），一开始多加了 1，于是读取 Top DICT INDEX 时错位两个字节，`count` 被读成 257 —— 直到我把 Noto 的 23 MB CFF 表打印出来才看出来。
2. **DICT**：操作数有 1/2/4 字节整数与实数（nibble 编码，`0x1e`），操作符 12 xx 是两字节。取 `CharStrings(17)`、`Private(18)`、`FontMatrix(12 7)`。
3. **CID**：带 `ROS(12 30)` 的字体是 CID-keyed，字形 → Font DICT 的映射靠 `FDSelect(12 37)`（格式 0 按字形逐个给，格式 3 给区间），每个 Font DICT 自带 `Private` + `Subrs`，charstring 只能用它自己的局部 subr。
4. **Type2 解释器**：栈式执行。`hstem/vstem/hintmask/cntrmask` 只跳过（提示对 4×4 超采样没意义），`rmoveto/rlineto/hhcurveto/hvcurveto/vhcurveto/vvcurveto/rrcurveto` 生成路径，`flex/flex1/hflex/hflex1` 一次出多段曲线，`callsubr/callgsubr` 用 bias（subr 越多 bias 越大）修正索引，算术与栈操作全实现。
5. **展平**：三次贝塞尔固定切 8 段（CFF 曲线短，8 段足够），随后和 TrueType 共用同一套 4×4 超采样光栅化。

`units_per_em` 取 `1/FontMatrix.a`（一般是 1000）。TTC 里的 CFF 表按 face 偏移切片，`Face::from_bytes_face(data, i)` 支持从字体集合里取第 i 个 face —— 所以 `NotoSansCJK-Regular.ttc` 可以直接取到第 3 个 face（SC）。

验证方式：把 PIL 渲染的同一段文字和引擎输出逐像素比对，同时肉眼对比 `NimbusRoman.otf`（非 CID）与 `NotoSerifCJK.ttc`（CID）的衬线特征。

## 6. 布局（`layout.rs`）

`LayoutBox` 是一棵独立的盒树（不直接复用 DOM，因为行内元素会被拆成 run、块级会被提升）。构建阶段做两件事：

1. **匿名块生成**：如果一个块级盒里混着行内内容，把连续的行内兄弟包成一个匿名块；行内盒里出现块级子元素时，把行内盒「切开」（block-in-inline 提升）。
2. **列表标记**：`li` 生成 marker（`•` 或 `1.`），有序列表按嵌套层级独立计数。

**块级（BFC）**：
```
width = min(max-width, available - margin - border - padding)  // 未指定时
x     = 父内容左边 + margin.left ；若左右 margin 都是 auto 且存在剩余空间 → 居中
y     = max(上一兄弟的 margin-bottom, 本盒 margin-top)         // 相邻折叠
```
（`max-width` 把宽度「收敛」下去时也参与居中——真实浏览器就是这样，第一版只处理了显式 `width`，于是 `max-width + margin: 0 auto` 的容器贴在了左边。）

**行内（IFC）**：
- 行内内容先拍平成 `Vec<InlineItem>`（文本片段、图片、换行、行内盒 margin 占位）；
- `split_words` 切词：英文按空格切，CJK 逐字切，`white-space: pre` 保留换行与连续空格，`nowrap` 不换行；
- 逐词累加宽度，超过 `avail` 就 `finish_line` 开新行；行尾空白在收尾时裁掉并从行宽里扣减；
- 基线：`ascent = max(字体 ascent, 行内图片高度)`，`height = max(line-height, ascent + descent)`，`leading` 平分到上下；
- 图片按「整体坐在基线上」处理（`ascent = 图片高`）。这个细节漏了会很难看：图片会从基线往上顶出整行 90 多 px，压在上一段文字身上。

### 6.1 表格（`display: table / table-row / table-cell`）

不做完整的 CSS 表格算法，只做渲染够用的「自动布局」：

1. 先递归量出每个单元格的 **max-content 宽度**（`max_content_width`），列宽取该列最大值；
2. 表格自身宽度若为 `auto` 就收缩包裹（列宽之和 + 边框），若 `width:100%` 而列宽和不足，则按列宽比例放大到可用宽度；
3. 行高 = 该行最高单元格的自然高度，所有单元格用 `shift_box` 撑到行高（`vertical-align: top` 就是不平移，`center/middle` 会把子树整体位移）。

> **踩坑记录**：第一版用「盒字段」（`b.width` / `b.padding`）算列宽，但在**测量阶段盒子几何还没初始化**，全是 0 —— 于是表格列挤在一起、文字贴着边框。改用 `ComputedStyle` 里的 padding/border 后立刻正常。

**合并单元格（`colspan` / `rowspan`）**用「网格占位」实现：

1. 先扫一遍所有行，对每行维护 `occupied[c]` 标记，遇到已占位的列就跳过（`while occupied[r][c] { c += 1 }`）；
2. 把 `colspan` / `rowspan` 钳到剩余空间内（`clamp(1, 48-c)` / `clamp(1, rows-r)`），记录 `(row, col, cs, rs, cell)` 并占位；
3. 列宽分配：先只按「单列单元格」的内容宽定列宽，跨列单元格只要求「它需要的宽度 - 已占列宽之和」的差额能补进去，最后若 `width:100%` 再等比放大；
4. 行高：第一遍给每个单元格 `layout()` 量自然高，再给跨行单元格补差额；
5. **第二遍不再重新布局**，而是 `shift_box` 把已排好的子树平移到目标位置，最后把 `rect.w/h` 拉到跨行列的总宽/总高。

> **踩坑记录**：第二遍如果直接再 `layout()` 一次，已布局过的 `Flow::Line` 会二次进入行内收集而被丢弃，表现是**合并单元格里的文字全部消失**。改成纯平移就对了。

没有 `table-layout: fixed`，也没有 `border-collapse` 的边框冲突消解。

### 6.2 弹性盒子（单行子集）

`layout_flex` 只处理单行：

1. **收集 flex 项**：块内的行内内容要先「块化」——每个 `<a>` / `<img>` 成为独立项（清掉 margin 与 width），连续的裸文本合成一个匿名项，纯空白组直接丢弃（否则 `gap` 会多出一格）；
2. 主轴按 `flex-basis`（未给则用 max-content）定基础尺寸，剩余空间按 `flex-grow` 比例分配；
3. `justify-content`：start / center / end / space-between / space-around，按剩余空间算偏移；
4. `align-items`：stretch 把项拉到行高；start/center/end 用 `shift_box` 平移整棵子树（不重排，只改几何）。

**`flex-wrap` + `flex-shrink`**（重写过的一版）：

1. 先把 `Vec<Flow>` 里的项 `take()` 成 `Vec<Option<LayoutBox>>`，逐个算 **basis**（显式 `width` > `flex-basis` > shrink-to-fit 的 max-content）；
2. `wrap: wrap` 时按 `basis[i] + gap` 累加，超过容器宽就切下一行（`line_start..i`）；
3. **每行独立分配**：剩余空间按 `flex-grow` 分；不够时按 `flex-shrink × basis` 加权收缩（`flex-shrink: 0` 的项不参与）；
4. `justify-content` 用**行内**剩余空间算偏移，`align-items` 用 `line_heights[..li].sum() + gap*li` 求出该行的 `row_top` 再 `shift_box`。

`order` 已支持（收集 items 后按 `order` 升序稳定排序）；没有 `align-self`、`flex-basis: content`。

#**踩坑记录（flex 外边距）**：`layout()` 的 `cb_width` 是"包含块宽度"，内容宽 = `cb_width - margin - padding - border`。一开始 flex 的 basis 只算了内容 + 内边距，没算外边距，于是 `margin-right:6px` 的徽章每个都被扣掉 6px 内容宽，6 个汉字正好在末尾断行。把外边距并进"外边距盒"宽度后，断行消失。

## 6.3 Grid（按格位放置）

`layout_grid` 分两步：**先定格位，再算轨道宽**。

1. 轨道：`grid-template-columns` 解析成 `Fixed / Fr / Auto`，`repeat(auto-fill, 110px)` 得到 `AutoFixed`、`repeat(auto-fit, minmax(min, 1fr))` 得到 `AutoFit`；两者的重复次数都按 `(容器宽 + gap) / (轨道基宽 + gap)` 向下取整（1..64），区别只是空轨道塌不塌陷。
2. 格位：每项先算 `Cell { r0, c0, span_c, span_r }`。
   - `grid-area: name` → 在 `grid-template-areas` 的字符串矩阵里扫同名格，取最小/最大行列；
   - 否则 `grid-column / grid-row` 的 `line(k)` 转 0 基索引（负数按 `total + 1 + k` 模拟 CSS 负行号）、`span(k)` 转跨度；
   - 显式项先 `occupied[r][c] = true` 占坑；其余按行优先线性扫描找第一个空位。
3. 列宽：`off[c] = Σwidths[..c] + Σgaps`，`gapped[c]` 单独记 c 与 c+1 之间的实际间隙（任一侧宽 ≤ 0.01 时为 0）。跨列宽 = `Σwidths[c0..c0+span] + Σgapped[c0..c0+span-1]`——**不能直接用边界相减**，否则会多算一个 gap（实测列宽 198 而非 188、跨列项起点偏 10px）。
4. auto-fit 塌陷：`live = 非塌陷列数`，用 `used + gap × (live - 1)` 重算剩余宽度再按 fr 权重分给非塌陷列；固定长度轨道则把剩余宽度**均分**给有内容的轨道（CSS 的 stretch 行为）。释放的宽度必须连同两侧 gap 一起重算，只补宽度会差出两个 gap。
5. 行：`row_h[r]` 由单行项决定，跨行项高于其覆盖行高之和时把差额均摊；`tops[r]` 累加后按 `align-items: stretch / center / end` 对齐。

### 6.4 浮动与定位

**`float: left/right`**：浮动盒先独立 `layout`，然后按当前 `flow_y` 靠左或靠右摆放，同时记进**两个**列表——本块的 `floats`（供后续块参考）和 `ctx.floats`（跨块传播）。块结束时 `ctx.floats.truncate(base_floats)` 回收。

行盒每开一行都调 `float_insets(floats, x0, y, h, avail)` 问「这一行的可用区间」：只要浮动块的垂直范围与这一行有交叠，就把左边或右边让出来。方向判定用的是「浮动块中心在左半区还是右半区」，而不是比较 `x`——1px 边框误差会让 `x == x0` 的判断失效，早期版本因此把左浮动当成右浮动，页面里浮动块被画成一块纯黑（背景被后续块压住）。

> **踩坑记录**：最初的浮动只在本块内可见，跨块不传播。于是「浮动 + 紧跟一个 `<p>`」时，`<p>` 的行盒看不到浮动，文字直接压在浮动块上，视觉上像浮动块背景变成了黑块。把浮动列表放进 `LayoutCtx`（并在块结束时按基线截断）之后，绕排才对。

**定位**：`place_absolutes` 是布局完之后的**第二遍**遍历：

1. 递归时维护一个「定位祖先栈」，`position != static` 的盒把 `padding_box()` 压栈；
2. 把绝对/固定定位子盒从 `children` 里摘出来，稍后统一处理（这样它们不占普通流的位置）；
3. 包含块：`fixed` 或栈空 → 视口；否则 → 栈顶（最近定位祖先的 padding box）；
4. 宽度：显式 `width` 优先，否则按 max-content 收缩再钳到包含块内；
5. 坐标：`left` 优先于 `right`，`top` 优先于 `bottom`，都缺就落在包含块左上角；最后 `shift_box` 平移整棵子树（行盒的 `y/baseline` 一起平移）；
6. `relative` 不参与这一遍，它在普通流里排好之后只做视觉偏移（`rect` 加 `offset`，不动兄弟）。

## 7. 绘制（`paint.rs`）

一个 `Painter` 持有 RGBA 画布、裁剪矩形、字形缓存和 `scroll_y`。

- `blend(x, y, color, coverage)`：`dst = src*α + dst*(1-α)`，α = 颜色 alpha × 覆盖率；
- `fill_rect` / `fill_round_rect`：圆角用「到圆心的距离 > r 就跳过」判定；
- 边框：按上/右/下/左四条矩形分别填充，颜色逐边独立；
- 文字：取字形位图，逐像素按覆盖率混合；下划线在基线下方按 `font_size/12` 的粗细画一条；
- 行内背景（`background-color` 的 `span`）：按 `padding` 向外扩一圈再画，圆角用 `border_radius` —— 这样「标签胶囊」才画得出来；
- 图片：最近邻采样（`sample(u, v)`），按目标矩形缩放；
- 遍历顺序：盒背景 → 边框 → 列表 marker → 子盒/行盒。行盒内先画 run 背景，再画文字/图片，保证「高亮」压在文字下面。

### 7.1 分带多线程

绘制天然可切：`Painter` 所有写像素的路径最后都落到 `blend(x, y, ...)`，而 `blend` 只改 `(x, y)` 这个像素，不存在跨像素依赖。

于是把画布按行切成 n 条横带：每线程用自己的 `Bitmap::new(w, band_h)` 和一份独立字形缓存的 `Fonts`（字体数据是 `Arc`，克隆免费），`Painter` 增加 `origin_y` 字段，`blend` 里 `sy - origin_y` 换算成本地行号，带外像素直接丢弃。画完各自 join，按 `top * stride` 把行拷回整页。

两个容易踩的点：

- `blend` 开头的越界判断必须用 `origin_y + bmp.h`，否则第二带的坐标（450..900）会被误判成越界，整条带全白；
- `LayoutBox` 内部用 `Rc<ComputedStyle>` / `Rc<Bitmap>`，不能直接跨线程。绘制是只读的，所以套了一层显式的 `struct RO<'a>(&'a LayoutBox)` + `unsafe impl Send/Sync`，并在注释里写清楚「绘制期间没有任何线程写它」。

结果是逐像素一致的；在 2 核机器上整页（1000×4620）绘制 138ms → 108ms。

> **踩坑记录三（1.0 启动崩溃）**：`RO` 只读共享的前提是"任何线程都不改引用计数"。
> 列表项 marker 绘制里的 `(*b.style).clone()` 曾经克隆内嵌的 `Rc<HashMap>` 变量表，
> 8 条横带并发 clone/drop 同一个 `Rc` 把计数写坏，首帧堆已损坏，下一帧 hover 计算样式
> 一 `malloc` 就触发 libmalloc `SIGTRAP`（`memory corruption of free block`）。
> 修复是把 `ComputedStyle::vars` 换成 `Arc`（原子计数），同时行盒 `inline-block` 的
> `RefCell<LayoutBox>` 在绘制线程改用只读裸引用、不再改非原子借用计数。
> 回归测试 `rc_stress_many_markers` 在旧代码上稳定 SIGTRAP、修复后通过。

> **踩坑记录四（1.0 启动无响应）**：macOS 窗口层最早为了把渲染和事件揉在一个循环里，
> 自己调 `nextEventMatchingMask:untilDate:inMode:dequeue:` 拉事件，并且只处理鼠标/键盘/滚轮，
> 其余事件（特别是 `NSAppKitDefined`）取走后直接丢弃，从不走 `-[NSApplication run]` 和
> `sendEvent:`。结果 `NSWindow` 在 AppKit 里 frame/isVisible 都对，但 WindowServer 侧 bounds 是
> **0×0、不在屏上**（`CGWindowListCopyWindowInfo` 可验证），应用菜单/激活/关闭事件也没人处理，
> 系统直接判 "Application Not Responding"。
> 修复：主循环交回 `[NSApp run]`；`PrismView` 实现 `mouseDown/mouseUp/mouseDragged/mouseMoved/
> scrollWheel` 把事件塞进输入队列，主线程用 `NSTimer`（8ms，`kCFRunLoopCommonModes`）做
> tick + 重绘 + 贴 `layer.contents`；`keyDown:` 里带 Cmd/Ctrl/Alt 的组合键按虚拟键码直接翻译，
> 普通键才走 `interpretKeyEvents:`。
> 验证：最小 Swift 对照 `NSApp.run()` 窗口正常，Rust 同样 FFI 参数只有换 `run` 后才 `onscreen=1`；
> `PRISM_GUI_SWEEP` 逐拍投递合成 `mouseMoved` 可以端到端触发 20+ 帧 hover 重绘且退出码 0。

### 7.2 图层：`opacity` / `transform` / `z-index`

只要盒子的 `opacity < 1` 或 `transform` 不是恒等矩阵，就**不直接画进主画布**，而是：

1. 取 `border_box()`，按 `transform` 留一圈余量（`pad = max(w,h) * 0.5`），建一块透明离屏 `Bitmap`；
2. 造一个子 `Painter`，`origin_x/origin_y` 指到离屏画布，`clip` 就是这块区域，用 `paint_box_plain` 把这一层（含所有子孙）画进去；
3. 再逐像素反变换：以盒中心为原点，`transform.invert(dx - ccx, dy - ccy)` 得到采样坐标，双线性采样后按 `opacity` 合成到主画布。

> **踩坑记录一**：离屏画布的纵向范围如果按「当前横带」裁剪，多线程分带时旋转内容会跨带被切，合成后出现「两个副本的楔形」。改成**纵向不裁横带**（`y0` 取 `bb.y - pad` 与带顶的较松值，`y1` 取 `bb.bottom() + pad`），只让最终合成阶段按带落笔，两条带的结果才逐像素一致。
>
> **踩坑记录二**：一开始先把子树画进离屏再变换，但 `blend` 只知道整宽横带的坐标，子画布的局部坐标算错，整层偏移。给 `Painter` 加 `origin_x`（原来只有 `origin_y`），`blend` 里 `lx = sx - origin_x`，才对齐。

`z-index` 在 `paint_box_plain` 画子盒时做一次**稳定排序**：只有当某个子盒的 `z-index != 0` 时才排序（其余保持文档序，避免无谓地打乱绘制顺序）。

## 8. PNG + DEFLATE（`png.rs` + `deflate.rs`）

**DEFLATE 压缩**：LZ77（hash3 链，链长上限 64）→ `Vec<Token>`，再交给编码阶段。编码阶段两条路都走：一条固定 Huffman（现成码长表），一条**动态 Huffman**（`plan_dynamic`），最后按两者的实际位数择优，写进块头 `BTYPE`。

动态 Huffman 的流程：统计 literal/length 与 distance 的符号频率 → 建最优树 → 用 Huffman 长度限制算法（经典包合并，或频率缩放到深度内）保证码长 ≤ 15 → **Kraft 和不满时把最短的几个码长加一**，直到满足 `Σ2^-len = 1` → `rle_code_lengths` 用 16（重复前一码长 3~6 次）、17（重复 0 共 3~10 次）、18（重复 0 共 11~138 次）压缩码长表本身 → 生成 canonical 码。

> **踩坑记录**：`BTYPE=2` 的块头先给 `HLIT/HDIST/HCLEN`，再是「码长码」的三位长度表，然后才是 RLE 过的码长序列。第一版把 `HCLEN` 的 19 项按 `0..19` 顺序写，正确顺序是 `kCodeLengthCodeOrder = [16,17,18,0,8,7,9,6,10,5,11,4,12,3,13,2,14,1,15]` —— 写错时解码器不报错，只是解出一堆垃圾像素（典型表现：整张图偏色但轮廓还在）。
>
> 收益：showcase 早期版本 900×6885 从 745 KB → 596 KB，编码 341 ms → 237 ms（动态树那点统计开销远小于省下的位）。

**DEFLATE 解压**：stored / 固定 Huffman / 动态 Huffman 三种块都支持（网页里的 gzip 基本都是动态 Huffman）。

**PNG 编码**：每行在 `None / Sub / Up` 三种滤波里选「残差绝对值之和最小」的那个，然后 zlib 打包（`0x78 0x01` + deflate + adler32），分块写 `IHDR / IDAT / IEND`，CRC32 自己算。

**PNG 解码**：颜色类型 0/2/3/4/6、8 位深、非隔行，五种滤波全支持；zlib 层三种块（stored / 固定 / 动态 Huffman）都能解。

**并行压缩**（`deflate_parallel`）：把数据切成 n 段，每段压成一个**独立的固定 Huffman 块**（自己的 LZ77 窗口），然后**按位拼接**：`BitWriter` 额外提供 `into_bits()`，返回「字节 + 有效位数」；拼接时把每段按 8 位、最后残位按实际位数 `put` 进新的 BitWriter。RFC 1951 允许 Huffman 块之间不字节对齐，所以拼出来是一条合法流，解码器完全无感。代价是每段丢掉了跨段的匹配（压缩率略降），换来 2 核上编码 292ms → 204ms。

## 8.1 JPEG（`jpeg.rs`）

**基线与渐进式都做**（`SOF0` 与 `SOF2`）：

1. 段解析：`SOI / APPn / DQT / SOF0 / SOF2 / DHT / DRI / SOS / EOI`，跳过 APPn 里的 EXIF/ICC；
2. 熵解码：`BitReader` 处理 `0xFF00` 字节填充（数据里的 `FF` 后面补 `00`）、`RSTn` 重启标记、遇到 `FFD9` 提前结束；Huffman 用 canonical 码表（`mincode/maxcode/valptr`）加速；
3. 反量化：`DQT` 的 8×8 表反 zigzag 排回二维，注意 16 位量化表（精度 1）也要支持；
4. **IDCT**：分离式（先行后列）8×8 float IDCT，常量表预计算；
5. 色度上采样：4:2:0 / 4:2:2 用**双线性**插值（第一版用最近邻，边缘出现明显锯齿，逐像素误差 mean≈11；换双线性后 mean≈1）；
6. `YCbCr → RGB`，灰度图直接用 Y。

**渐进式的做法**：不逐扫描出图，而是先给每个分量按 `(h_samp × 8) × (v_samp × 8)` 的块网格分配一套系数（`alloc_progressive`），然后按 SOS 里的 `Ss/Se/Ah/Al` 把每个扫描解出的值**累积**到同一组系数上：

- `Ss=0, Se=0`：DC 首扫，差分编码，左移 `Al` 位后写入；
- `Ss=0, Se>0, Ah=0`：DC 细化（补 `Al` 位）；
- `Ss>0, Ah=0`：AC 首扫，zigzag 从 `Se` 往小走到 `Ss`，EOBRUN 用于「一整块 AC 全零」的游程；
- `Ss>0, Ah>0`：AC 细化，每个非零系数补一位、并在它前面插入新出现的 ±1 系数。

所有扫描跑完后 `flatten_progressive` 把系数交回基线那条 IDCT 路径。验证方式是拿 jpegio 的系数逐块比对（1050 块全等），再和 PIL 的像素比（max ≤ 5，差异集中在 IDCT 的浮点舍入）。CMYK/YCCK 仍不支持，返回错误而不是画花屏。

## 8.2 并行 PNG 编码

`filter_rows` 每行只依赖自己与上一行的**原始**像素（Up 滤波用的是未滤波的上一行），所以可以按行分块并行；滤波完的原始流交给 `zlib_compress_parallel`（见上）。

> **踩坑记录（真 bug）**：反滤波第一版写成了 `(v + a).clamp(0, 255)`，用 `i16` 算。PNG 的滤波算术是**模 256 环绕**的，`245 + 29` 应该是 `18`（0x12），不是 `255`。结果就是：浅色的行没错，深色区域整片变白——浅灰背景的卡片中间变成了一块白板。后来用 Python 的 `zlib` 做了一个参考实现，逐字节比对，才定位到第一个错位像素 `(42, 36)`，改成 `wrapping_add` 后一切正常。现在 `png.rs` 里有一条专门的测试，故意让数值跨过 255 边界。

**走进行盒的只有可继承属性**：文本节点在 CSS 里没有自己的盒，`layout` 只能借用父元素的样式。如果原样借用，父块的 `background` 与 `padding` 会被 `draw_line` 当成"行内背景"逐行刷一遍——第二行的底色外扩一个 padding，正好盖掉第一行的下半截，看起来像"小字被压扁"。现在文本盒走 `ComputedStyle::for_text(parent_is_inline)`：块里的文本丢掉背景/内边距/边框，行内元素里的文本才保留（那才是真的行内高亮）。

**放缩质量**：放大用最近邻；缩小按源像素足迹做面积平均（最多 4×4 子采样、按 alpha 加权），否则缩略图里的文字会被最近邻打成噪点。这条是大图缩放显示时唯一"抗锯齿"的来源。

## 8.3 GIF（`gif.rs`）

只取**首帧**（静态页面里 GIF 就是一张图）：

1. 头 `GIF87a` / `GIF89a`，逻辑屏幕描述符给全局调色板（`0x80` 标志 + `2^(N+1)` 色）；
2. 逐块读：`0x21` 扩展（图形控制扩展 `0xF9` 里有透明色索引与处置方式，忽略动画延时）、`0x2C` 图像描述符（可带局部调色板、隔行标志）、`0x3B` 结束；
3. **LZW** 用经典三数组实现（`prefix / suffix / first`），`KwKwK` 特例先 `push(first[o])` 再走链；码长增长条件是 `next == 1 << code_size && code_size < 12`；
4. 隔行扫描的行序按 `0,8,16… / 4,12… / 2,6… / 1,3…` 重排。

> **踩坑记录**：LZW 第一版在真实 PIL 生成的 GIF 上报「码流损坏」——根因是字典回填与码长增长的顺序写反了。按上面这套经典结构重写后正常。另外手搓测试用的 2×2 红色 GIF，全局调色板标志必须写成 `0x80`（N=0 → 2 色 6 字节），写成 `0x80|0x01` 会整体错位，报「没有可解码的图像块」。

## 8.4 SVG（`svg.rs`）

自写一个 **XML-lite** 解析（跳过注释、`<?xml?>`、`<!DOCTYPE>`），把元素按标签分派：

- 形状：`<rect> <circle> <ellipse> <line> <polyline> <polygon> <path>`；
- 路径：`M L H V C S Q Z` **与 `A` 弧**（曲线按 10~12 段折线展平）。`A` 走 SVG 实现注释里的端点参数化 → 圆心参数化：先按 `rx/ry/x-axis-rotation/large-arc/sweep` 求出椭圆中心与起止角，再把每段 ≤90° 的弧转成三次贝塞尔（`arc_to_cubics`），最后走同一条 `C` 的展平逻辑。弧半径不足时按规范放大到刚好够；
- 变换：`translate / scale / rotate / matrix`，内部是 `Aff { a,b,c,d,e,f }` 仿射，`then` 定义为 `self ∘ other`；
- 样式：`fill / stroke / stroke-width / fill-opacity / opacity`，根元素默认 `fill: black`；`viewBox` 做等比缩放；
- **画面填充**：`Paint { None, Solid(rgba), Grad(..) }`。`<linearGradient>` / `<radialGradient>` 连同 `stop` 与 `gradientUnits/objectBoundingBox` 一起解析成「起止点 + 色标表」，光栅化时按像素在渐变轴上的投影位置 `sample_grad` 取色（`Canvas::flush_paint` 统一处理 None/Solid/Grad 三态）。`xlink:href` 引用渐变也支持；
- **`<text>`**：把 `font-size` / `font-family` / `text-anchor` / `x,y` 交给引擎自己的字形光栅器（`draw_text`），和 HTML 里的文字走同一套 TrueType/CFF 代码，所以中文一样能出；
- **`clipPath`**：`clip-path="url(#id)"` 引用的子元素先各自光栅化出一张覆盖率遮罩（`clip_polys`），绘制时把两者相乘（`mask`）；
- 光栅化：`Canvas { cov, out }`，4× 纵向超采样 + 横向解析覆盖率，**偶奇填充**；滤镜与 `mask` 元素仍未做。

> **踩坑记录（真 bug）**：`parse_xml` 扫描属性值时长度的单位混用 —— 字符串下标（字符）当成了字节下标。含中文的 `<text>` 一律 panic（`byte index ... is not a char boundary`）。改成统一按 `chars()` 迭代器推进后正常，中文 SVG 才画得出来。

> **踩坑记录**：路径里的数字扫描最初只在遇到 `-` 或字母时 flush，于是 `"M-46 34"` 被读成 `-4634`。改成「遇到空白/逗号就 flush，然后逐字符扫数字」才正确。另外测试用的 raw string 里含 `#ff0000` 会提前结束 `r#"..."#`，必须用 `r##"..."##`。

## 8.5 图片格式分派（`main.rs::decode_image`）

按魔数判断，不信任扩展名：PNG 魔数 → JPEG（`FFD8FF`）→ GIF（`GIF87a/89a`）→ SVG（`<svg` 或 `<?xml` 且含 `<svg`）→ **WebP**（`RIFF` + `WEBP`）→ 其他报「支持 PNG / JPEG / GIF / SVG / WebP」。画不出来就说画不出来，不画花屏。

## 8.6 WebP 无损（`webp.rs`）

无损走 **VP8L**（有损的 `VP8 ` 块交给 `vp8.rs`，见 §8.7）。RIFF 拆块后取 `VP8L`，逐位读：

1. **头**：签名 `0x2f`、14 位宽高（各减 1）、1 位 alpha 提示、3 位版本；
2. **变换**（0~4 个，最后一个是熵编码的反变换）：`PREDICTOR`（14 种预测器 + 边界取 top/left/TL）、`CROSS_COLOR`（按 `tile` 的 4 元素矩阵混合通道）、`SUBTRACT_GREEN`（每个像素加回绿色量）、`PALETTE`（调色板 + 索引图，索引位藏在绿色字节里）。逆变换**倒序**应用；
3. **熵图**：子图按 3 位 exponent 二次方放大，再套一层 VP8L 解码（`level < 1`），得到「每个像素用哪个 Huffman 组」；
4. **前缀码阅读器**：`read_huffman` 支持「简单码」（1~2 个符号，码长 1）、「规范码」（码长 RLE 用 16/17/18），单符号表退化成不读位。每次读一个 5 位前缀 `p`，`bits(3)+2` 决定组表位数，`num_groups = max((r<<8)|g) + 1`；
5. **主图**：5 位前缀码分成 4 类——绿色 literal（含 256+24+缓存大小的额外符号）、红/蓝/alpha literal（各 256）、距离（40）——然后按 `copy` 标志走 LZ77：长度和距离都用「前缀 + 额外位」的 `prefix_value` 取，**距离 1..120 要过 `kCodeToPlane` 的近邻平面表**（`dist = code-120` 只用于 code>120）；
6. **颜色缓存**按 RFC 9649 §3.7.2.2：每个像素（literal 与拷贝产出的一律）都写缓存，索引是 `(0x1e35a7bd * argb) >> (32-bits)`。

> **踩坑记录（五个真 bug，逐个定位）**：① 距离码 1..120 直接当有效距离用，整张图从某个像素起全错 —— 真正规则是近邻平面偏移 `(xoffset, yoffset) = (8-(code&0xf), code>>4)`；② 调色板颜色是**差分编码**的，要 `add_pixels(px[i], px[i-1])` 累积；③ 调色板索引在绿色字节里（`(px>>8)&0xff`），而且 `Transform::Palette` 要带**原始**宽度做行宽；④ `max_symbol` 限的是「读多少个码」，不是「产出多少条码长」，用计数器区分；⑤ 熵图的组数位宽是 `bits(3)+2`，少加 2 就少读几组、后面全错位。
>
> 验证：`PRISM_TEST_WEBP=<path> cargo test dump_webp` 会把解码结果用自研 PNG 编码器写到 `/tmp/out_<stem>_ours.png`，再用 PIL 逐像素比。17 个样本（调色板、减法绿、各种预测器、cross-color）全部 `max = 0 / mean = 0.0`。
>
> **已修复**：`DIST_MAP` 第 70 项写作 `(-6,3)`（应为 `(-3,6)`），以及调色板变换后宽度没有沿用到子图（引入 `cur_w`）。修完 61+ 张样本逐像素 `max=0`。
>
> 下面这段是修复前的定位记录，保留作为踩坑存档：一张 520×300 的「多 Huffman 组 + 颜色缓存」混合图仍有像素偏差。已定位到第一个错点 `pos=54211 (y=104, x=131)`，那里 `gi=3 / sym=480`（解码成 `cache[200]`），但按 PIL 反算前 54212 个像素没有任何一个落进槽 200 —— 说明「组索引」或「符号」解错了，而不是缓存本身错。已排除：距离平面表逐项核对、`prefix_value` 公式与 libwebp 一致、canonical 码构造一致、`select` 的 tie 语义一致、缓存该不该写（RFC 明确要写）。纯 literal 的噪声图、单组图、`method=0` 编码的渐变图都是 `max=0`，所以 literal 解码与单组表是对的，问题在「多组 + 稀疏 literal + 缓存」的交叉处。

## 9. JavaScript（`js.rs` + `main.rs::DocHost`）

一个「够跑页面交互」的树遍历解释器，约 1800 行：

1. **词法**：数字、字符串、标识符、关键字、多字符运算符、两种注释；
2. **语法**：Pratt 递归下降（`parse_expr(min_bp)`），产出 AST；
3. **求值**：`Value { Undef, Null, Bool, Num, Str(Rc<String>), Obj(Rc<RefCell<Obj>>), Func(Rc<Func>) }`，`Obj` 是 `HashMap<String, Value>` + `ObjKind`（普通对象 / 数组 / 元素 / style / classList / document / Math）；`Env` 是 `Rc<RefCell<{ vars, parent }>>` 作用域链，函数调用建新作用域，`var` 与函数声明提升到函数作用域。
4. **DOM 桥**用 trait 隔离：`JsHost { select, get_attr, set_attr, get_text, set_text, set_html, style_set, style_get, tag, log, fail }`。`main.rs` 的 `DocHost` 实现它：
   - `select` 支持 `tag` / `#id` / `.class` / 组合 / 空格后代链（前一段结果再筛 descendants）；
   - `style_set` **改写元素的内联 `style` 属性**（删掉同 prop 的旧声明再追加），于是下一轮 `style::compute_tree` 自然读到新值——不需要额外的「脏样式」机制；
   - `set_text` 先 detach 子节点再 `append_text`；`set_html` 含 `<` 时走一次 `html::parse("<body>…</body>")` 再深拷贝子节点。
5. **事件**：点击 → `hit_path`（按面积最小取最深盒，再沿父指针上溯成元素链）→ `Interp::dispatch(node, "click", path)` 逐层冒泡，`this` 是对应元素，事件对象有 `type/target`。
6. 步数上限 2e7，防止 `while(true)` 把渲染卡死。

> **踩坑记录**：为了让 `--text` 和 `text_content()` 不把 CSS/JS 吐出来，`collect_text` 遇到 `script/style/title` 直接返回；但样式表收集也是走 `text_content()` 的，于是 `<style>` 一夜之间全失效（页面变成纯无样式 HTML）。修法是给 `Dom` 加 `own_text()`（只取直接文本子节点），样式表与脚本改用它。

## 10. 窗口（`window.rs`）

不引任何 GUI 框架，直接 `#[link(name = "X11")]` 声明十几个 Xlib 函数（`XOpenDisplay / XCreateSimpleWindow / XCreateImage / XPutImage / XNextEvent / XPending / XLookupKeysym / XStoreName …`），结构体按 `#[repr(C)]` 对齐（`XKeyEvent`、`XButtonEvent`、`XConfigureEvent`、`XImage` 前 16 个字段）。

**它不是一个"截图播放器"，而是一个最小浏览器外壳**：每个标签页自己有 `Page`（DOM / 样式表 / 监听器 / 抓取来的字节数）、自己的滚动位置和历史栈。

- **合成**：页面位图只渲染到 `w-SB_W × h-TAB_H` 的区域，然后 `blit` 贴到 `(0, TAB_H)` 的合成画布上；标签栏与滚动条是引擎自己的 `Painter` 画在这块画布上的 —— 也就是说，外壳也是被渲染引擎画出来的，`border-radius`、文字、下划线全走同一套代码。
- **标签页**：`Tab { target, page, scroll, hist, hpos }`。`Ctrl+T` 复制当前地址新建、`Ctrl+W` 关闭（`hist` 空则退出）、`Ctrl+Tab` / `Ctrl+Shift+Tab` 轮转、`Ctrl+1..8` 直达 `Ctrl+9` 最后一个，点标签切换，点 `＋` 新建。标签标题按像素估宽截断（`clip_label` 用 `text_width` 逐字累加，超宽就压成「…」）。
- **历史栈**：每标签一条 `Vec<String>`，最多 64 条，超出从头 `drain`。导航时先 `push` 当前地址；`Alt+←` / `Backspace` 后退、`Alt+→` 前进，实现方式是「取目标地址 → 重新 `load_page` → 存回 `Tab`」，滚动位置也随标签带回。点页面里的 `<a href>` 走同一条导航路径，所以链接天然入栈。
- **滚动条**：滑块高 `scroll_thumb_h = 视口² / 文档高`，下限 26px；点轨道按比例跳转；按住滑块拖动时记下 `drag_off`（抓取点相对滑块顶部的偏移），拖动过程中滑块跟手而不是跳到鼠标位置；滚轮（`Button4/5`）每次 90px。
- **命中与事件**：左键 → 坐标减掉标签栏高度、加回滚动偏移 → `render_page` 取盒树 → `hit_path` → 若是 `<a href>` 就导航，否则 `Interp::dispatch` 走 JS 冒泡；右上角浮一条 4 秒的通知显示「点击 `<tag>`，冒泡 N 层」。
- **贴图**：自己 `malloc` 一块 `w*h*4`，按 X11 24 位真彩的内存序写 **BGRX**（`p = r<<16 | g<<8 | b`），`XCreateImage(..., Z_PIXMAP, 0, data, w, h, 32, 0)` 后 `XPutImage` + `XSync`；`XStoreName` 把标题写成 `Prism —— <标签名>（n/N）`。
- **事件循环**：`while XPending(dpy) > 0` 非阻塞取事件，处理完 `sleep(8ms)` 让出 CPU，`dirty` 标志控制是否重绘。
  > **踩坑记录**：最初写 `while XNextEvent(dpy, &mut ev) == 0`，`XNextEvent` 没有事件时会阻塞，于是窗口开出来永远白屏。换成 `XPending` 先探再取。

> **踩坑记录（真 bug，行内链接点不动）**：`hit_path` 原来只遍历 `Flow::Box`，而 `<a>` 这类行内元素**没有自己的盒子**，所以点链接永远落到外层 `div` 上。修法是给 `layout::Run`（行盒里的一截文字）加 `node: Option<NodeId>`，`collect_inline` 收集时把 `InlineItem.node` 一路带下来；`hit_path` 再遍历 `Flow::Line(line)` 的 `runs`，命中时优先取宽度最小的那个 run（越窄越"深"）。命令行验证 `--click 50,140` 打印「命中 `<a>` #11，冒泡链 4 层」，窗口里点链接才真的会跳页。

截图验证：`Xvfb :99` + `import -window root`；`xdotool key --window <id> ctrl+t / Page_Down / alt+Left`、`xdotool mousemove --window <id> X Y click 1` 真点、`mousedown 1 mousemove ... mouseup 1` 拖滑块。核对过：三个标签切换、`Alt+←→` 在两页之间来回、轨道点击与滑块拖动都只滚到预期位置。

## 11. 测试

```
cargo test        # 71 tests
```

覆盖：HTML 结构/隐式结束/rawtext/实体、选择器与特异性、长度与颜色解析、DEFLATE 往返、PNG 往返（含跨 255 边界）、URL 解析与相对解析、布局（居中、折叠、断行、表格合并 + border-collapse、flex 收缩、grid 命名区域 / 跨列 / auto-fill / auto-fit）、表单字段收集与提交控件识别、hover 过渡插值、字体度量与 CFF 解析、GIF（拒绝非 GIF + 手搓 2×2）、SVG（形状 + transform + 弧 + 中文 `<text>`）、JS（词法/表达式/DOM 调用/函数/class 与原型链/try-catch/正则贪婪与非贪婪/Promise 与 await/箭头函数）、Canvas 2D（矩形/三角形扫描线/描边/圆弧/颜色解析）、分发打包（sha1 已知答案、gzip 与 cpio 与 xar 往返、ustar 校验和、`ar` 三成员）、WebP（`dump_webp` 导出解码结果供 PIL 比对；有损 VP8 有 5 张样本的校验和 + macOS 上与 ImageIO 逐像素比对）、CSS 变量与 `calc()` 求值、动态 Huffman 往返。

另外三项是**外部比对**而不是单元测试：JPEG 解码与 PIL 逐像素比（`j444 max 3 / mean 0.7`，`j420 max 4 / mean 0.96`）、CFF 字体与 PIL 渲染比字形轮廓、多线程结果与单线程逐像素比。

## 12. 已经补上的（累积清单）

1. ~~JPEG 基线解码~~ → `jpeg.rs`，与 PIL 逐像素比对 mean ≈ 1。
2. ~~CFF / OpenType 字体~~ → `cff.rs`，含 CID-keyed（Noto CJK）+ TTC face 选择。
3. ~~table 布局~~ → `layout_table`，自动列宽 + 行高撑满。
4. ~~flex 单行子集~~ → `layout_flex`，direction / justify / align / grow / basis / gap。
5. ~~光栅化与编码多线程~~ → 分带绘制 + 按位精确拼接的并行 deflate。
6. ~~`float` + `position`~~ → `ctx.floats` 跨块传播 + `place_absolutes` 第二遍摆放。
7. ~~grid / z-index / opacity / transform~~ → `layout_grid` + 离屏图层合成。
8. ~~表格 colspan/rowspan~~ → 网格占位 + 跨行跨列补差额。
9. ~~flex wrap / shrink~~ → 行收集 + 行内独立 grow/shrink。
10. ~~GIF / SVG~~ → `gif.rs`（LZW）+ `svg.rs`（仿射 + 覆盖率光栅化）。
11. ~~JS 引擎与事件~~ → `js.rs` + `DocHost` + `--click` / `--gui`。
12. ~~动态 Huffman 压缩~~ → `plan_dynamic`，Kraft 修正 + 码长 RLE，与固定树比大小择优。
13. ~~CSS 变量与 `calc()`~~ → `Length::Calc(CalcSum)` + 递归下降求值，变量沿 DOM 继承、替换深度上限 16。
14. ~~`inline-block` 作为原子行内盒~~ → `RunKind::Atomic`，按基线/`vertical-align` 落位，可与文字同排。
15. ~~渐进式 JPEG~~ → `decode_prog_scan` + `alloc_progressive`，系数逐块与 jpegio 全等。
16. ~~SVG 的 `<text>` / 渐变 / `clipPath` / `A` 弧~~ → `arc_to_cubics`、`Paint::Grad` + `sample_grad`、`draw_text`、`clip_polys` + 遮罩。
17. ~~PNG 动态 Huffman 解码~~ → `deflate.rs` 三种块全支持（网页 gzip 也走这条）。
18. ~~WebP 无损（VP8L）~~ → `webp.rs`，5 位前缀码 + 四种变换 + 颜色缓存，17 个样本逐像素一致。
19. ~~滚动条 UI / 历史栈 / 多标签页~~ → `window.rs` 重写为「合成画布 + 每标签一页」，另有点击命中行内 run 的真 bug 修复。
20. ~~地址栏、书签、`Ctrl+S` 保存~~ → `Ctrl+L` 聚焦右端地址栏回车导航、`Ctrl+D` 写 `~/.prism-bookmarks`、`Ctrl+B` 跳下一个书签。
21. ~~Grid 命名区域 / 跨行跨列 / `auto-fill`~~ → `Cell` 格位放置 + `off/gapped` 列偏移 + auto-fit 塌陷与拉伸（§6.3）。
22. ~~表格 `border-collapse`~~ → `LayoutBox::draw_edges`，每格只画右/下边，第一行补上边、第一列补左边。
23. ~~表单提交~~ → `collect_controls` + `urlencode` + `net::post_form`（GET 拼查询串 / POST 带 `Content-Length` 与 `x-www-form-urlencoded`）。
24. ~~下载列表 UI~~ → `Ctrl+J` 面板，`Ctrl+S` 成功后 push 记录（顺带修掉 GUI 分支 `Page.source` 为空导致存出 0 字节的 bug）。
25. ~~`:hover` 与 `transition`~~ → `css::HOVERED` 线程局部 + `style::compute_tree_hover` 插值 + `MotionNotify` 命中测试 + 主循环节流补帧。
26. ~~JS 的 `class` / 原型链 / 正则 / `async` / `fetch` / `try-catch` / 箭头函数~~ → 见 §9。
27. ~~`transition` 的缓动曲线~~ → `transition_ease: (u8, [f32;4])`，`linear/ease/ease-in/ease-out/ease-in-out/cubic-bezier` 全部映射到三次贝塞尔，牛顿迭代解 x(s)=t。
28. ~~`Canvas 2D`~~ → `canvas.rs`：独立 RGBA 缓冲 + 扫描线填充 + 四边形描边，脚本跑完把位图交给布局层，canvas 元素复用 `Kind::Image` 的绘制路径（见 §14）。
29. ~~`localStorage` / `requestAnimationFrame`~~ → 前者落盘 `~/.prism-storage.json`（键排序 + JSON 转义），后者脚本末尾 flush 一次。
30. ~~安装包~~ → `pkg.rs` 自己写 gzip / tar / ar / cpio / xar / sha1，`--make-deb` / `--make-pkg` / `--make-tar` / `--inspect-pkg`（见 §15）。

## 12.1 仍然缺的

1. **图片格式**：未支持 AVIF / HEIF / JPEG XL（需各自新解码器）；JPEG 不支持 CMYK / 12 位精度；SVG 没有滤镜与 `mask`。WebP 动图已支持（见 12.2）。
2. **CSS**：没有 `mask` / `backdrop-filter` / `column-span`；媒体查询只认 `width` 系列；`background` 渐变只支持最简的线性/径向；`filter` 只支持内置函数（不含 `url()`）。多列不拆单个块/行（无 `break-inside`）。
3. **JS 的完整性**：`async` 是同步执行 + Promise 包装（无真事件循环）、没有 `setTimeout/setInterval`、`Proxy` 只有 `get`/`set` 陷阱（无 `apply`/`construct`/`has`/`ownKeys`）；`Map`/`Set`/`Symbol`、正则捕获组、事件捕获/冒泡已支持。
4. **`subgrid`**（`flex order`、`table-layout: fixed`、grid `min-content`/`max-content`、多列 `column-count` 已支持）。
5. **Canvas**：没有 WebGL（2D 的 drawImage/渐变/clip/transform/save-restore/fillText 已支持）。

## 12.2 本轮补齐的边界项

- **WebP 动图**：`webp.rs::decode_animated` 解析 VP8X（动画标志、画布宽高）与 `ANMF` 帧（16 字节头：x/2、y/2、w-1、h-1、duration、flags 的 dispose/no_blend），每帧子块走 `decode_chunks`，按 blend 做 source-over 合成或覆盖，dispose 把帧矩形清透明；`AnimImage { frames, delays, total_ms }` 的 `frame_at(t)` 按累计时长取模。静态 `ANIMS` 用 `Arc<AnimImage>` 登记（首帧位图指针做键），`paint::draw_image` 按 `ANIM_NOW_MS`（`set_anim_time`）取帧；`main.rs` 的 `load_images` 识别 `RIFF..WEBP` 并 `decode_animated`，`Page.images/has_anim` 缓存位图；`session.rs` 的 `Tab.loaded_at` 提供时间、`tick()` 有动画时每 33ms 标脏；离线渲染用环境变量 `PRISM_ANIM_MS`。
- **CSS `filter`**：`ComputedStyle.filters: Vec<FilterOp>`，`parse_filter()` 解析 9 种滤镜函数；`paint::paint_box` 把带 `filter` 的盒子也走离屏图层，`apply_filter_ops` 逐像素做色彩矩阵（grayscale/sepia/hue-rotate 用 CSS Filter Effects 标准矩阵，brightness/contrast/saturate/invert/opacity 按公式），`blur` 走可分离滑动窗口盒式模糊，离屏 `pad` 加模糊半径。
- **flex `order`**：`ComputedStyle.order`，`layout_flex` 收集 items 后 `sort_by_key` 稳定排序。
- **3D transform / `perspective`（12.3）**、**多列布局 `column-count`**、**`table-layout: fixed`**、**grid `min-content`/`max-content`**、**`drop-shadow()`**、**JS `Proxy`（get/set 陷阱）**。

## 12.3 第二轮补齐

- **3D 变换**：`Mat4` 行主序 4×4 矩阵（translate/scale/rot_x/rot_y/rot_z/rot_axis/persp），`parse_transform` 遇到 3D 函数把整串合成为矩阵存 `Transform2D.m3`；`homography(persp)` 取 z=0 平面 3×3 投影，`paint.rs::invert_homography` 求逆后逐像素采样；`ComputedStyle.perspective` + `Painter.persp` 沿祖先链下传。2D 路径不变（`m3: None`）。
- **多列**：`layout_multicol`，`column-count` / `columns` / `column-gap`（回退用 `gap`），按块高度贪心装栏，不拆块内部。
- **fixed 表格**：`layout_table` 中 `table_fixed` 分支只读首行 `width`，剩余列均分；auto 宽表格不再收缩到自然宽。
- **grid 轨道**：`Track::MinContent/MaxContent` + `min_content_width()`。
- **drop-shadow**：`FilterOp::DropShadow`，`apply_filter_ops` 用图层 alpha 平移染色模糊 + source-over 垫底。
- **Proxy**：`ObjKind::Proxy(Value, Value)`，`get_prop`/`set_prop` 先调 handler 的 `get`/`set` 陷阱（`this` = handler），无陷阱则透传 target。
6. **签名与公证**：`.pkg` / `.app` 只有 ad-hoc 签名（本机 0 张 Apple 开发者证书，真 Developer ID 签名与公证做不到）；`.pkg` 的 `Bom` 索引在 Linux 侧生成不了，macOS 上用 `mkbom` 生成后配 `--bom` 才能双击安装。

## 14. Canvas 2D（`canvas.rs`）

`<canvas>` 在布局阶段被当成 `Kind::Image`（复用图片那条绘制路径），所以引擎的绘制流水线不需要知道 canvas 存在。数据通路是三段：

1. `Interp::canvas_ctx(node)` 给每个 canvas 节点建一块 `Canvas { w, h, data: Vec<u8> }`（RGBA、透明底），并返回一个带 `fillRect/moveTo/fill/stroke…` 属性的普通对象；`getContext` 是个真函数（第一版把它写成「直接返回对象」，于是 `el.getContext('2d')` 被当成调用一个对象，报 `[object Object] 不是函数`——这个坑记在这里）。
2. 绘制：`fill` 是扫描线 even-odd（`y + 0.5` 采样、交点排序成对填充）；`stroke` 把每段扩成宽 `lineWidth` 的四边形再填，并对每个顶点补一个圆点接头，折线才不会在拐角处断开；`arc` 折成 8..64 段。
3. `run_script` 末尾把每块位图 `canvas_publish(node, w, h, data)` 进一个线程局部表，`layout.rs` 建盒时 `canvas_snapshot(node)` 取出来当 `Bitmap`。

## 15. 分发打包（`pkg.rs`）

五种格式，全部逐字节手写，没有 `dpkg-deb` / `xar` / `tar` / `cpio` 参与：

| 格式 | 关键字段 | 自检方式 |
| --- | --- | --- |
| gzip | 10 字节头 + raw deflate + CRC32 + ISIZE | 往返 |
| tar (ustar) | 512 头 + 八进制字段 + 校验和（空格填充后求和） | 独立重算校验和 |
| ar (`.deb` 外层) | `!<arch>\n` + 60 字节成员头，奇数长度补 `\n` | `dpkg-deb -I/-c` 真解析 |
| cpio (odc) | `070707` + 76 字节 ASCII 头 + 4 字节对齐 | 往返 |
| xar (`.pkg` 外层) | 28 字节大端头 + zlib(TOC) + heap，TOC 内 `offset` 相对 heap 起点（heap 开头先放 TOC 的 sha1） | 自己写的 `xar_list` 逐层读回 |

`.deb` 是真的能装的：`dpkg-deb -I` 能读出控制字段、`dpkg-deb -c` 能列出 `usr/bin/prism` 与桌面项与图标，解包后二进制能直接跑。`.pkg` 也能真机双击安装：`Bom`（Apple 私有索引）由 macOS 的 `/usr/bin/mkbom` 对定版二进制生成后，用 `--make-pkg <out.pkg> --bom <bom>` 打进包里；不带 `--bom` 的包结构完整、能被 `xar`/`pkgutil` 展开，但 `Installer.app` 会因缺 BOM 拒绝。

## 13. 依赖声明

```toml
[dependencies]
rustls        = { version = "0.23", default-features = false, features = ["ring", "std", "tls12"] }
webpki-roots  = "1"
```

只有 TLS 相关。渲染、解析、布局、字体、编解码、压缩全部零依赖。`ring` 是纯 Rust + 少量汇编，不含 OpenSSL 之类的 C 库。

## 8.7 WebP 有损（`vp8.rs`，正式路径）

VP8 关键帧解码器，从零移植 libwebp v1.4.0 的解码路径：布尔算术解码器（32 位窗口版）、
宏块头解析（分段 / skip / 4×4 或 16×16 预测模式 / 色度模式）、残差系数树解码（带
`nz` 上下文与"是否漏掉 DC"的分支）、逆变换（4×4 DCT / WHT / DC-only）、七个 4×4
预测器与四种 16×16 预测器、环路滤波（simple / normal，内边与宏块边）、以及 libwebp 同款
**fancy 色度上采样**（`UpsampleRgbaLinePair_C` 的 8 抽头双线性 + `EmitFancyRGB` 的行对驱动 + `VP8YuvToRgba` 定点转换）。

**状态：完成，与 libwebp 逐像素一致（max diff = 0）。** `webp.rs::decode_vp8` 默认走它；
只有自研解码返回错误时才退回 macOS ImageIO 兜底（`PRISM_VP8_SYS=1` 可强制系统解码做对照，
`PRISM_VP8_MAE=1` 打印与系统解码的逐宏块 RGB 误差网格）。

实测（macOS arm64，与 ImageIO 解码对比）：

- 真实照片 5 张（gstatic gallery 1–5，550×368 / 550×404 / 1280×720 / 1024×772 / 1024×752）：全部 `平均 0.00，最差 0.0`；
- 合成图 9 张（libwebp 编码器生成：131×97 的简单/强两种滤波、321×241 多 token 分区、17×13、33×65、1×1、2×2、400×1、160×16）：全部 `平均 0.00`；
- 导出 Y/U/V 与 libwebp 的 I420 逐平面比对：三平面 MAE 全部 0.0000、max 0（逐字节一致）。

收口阶段修掉的 5 个 bug（前四个决定 YUV 是否正确，最后一个只影响色度上采样）：

16. **skip 宏块的 Y2 nz 上下文清错**：libwebp 的 skip 分支只在 `!is_i4x4_` 时把 `nz_dc` 清零——跳过的 i4x4 宏块没有 Y2 块，上下文要沿用更早那个有 Y2 的宏块。原代码无条件清零；照片第 20 行第 0 列跳过 → 第 21 行第 0 列（i16x16）的 Y2 上下文取错 → 整行失步。改后 token 分区从「剩 1103 B 没消费」变成 26715/26716 全部吃完，MAE 5.39 → 2.63。
17. **UV AC 反量化多乘了 1.45 并强制 `max(8)`**：RFC 6386 §14.1 的 `dequant_init` 对 UV AC 就是 `kAcTable[clip(q + uv_ac_delta_q)]`，不乘倍数、没有 `max(8)`（只有 Y2 的 AC 才 ×155/100 且 <8 取 8）。改回后导出 U/V 的 MAE 从 2.02 / 1.31 直接变 0.0000，整体 MAE 2.63 → 0.65。
18. **滤波结果被下一行的整块拷贝冲掉**：行末 `out_y.copy_from_slice(&rec_y)` 每行把整幅输出重写成未滤波的 `rec_*`，前几行的环路滤波全丢（整帧只剩 166 个像素被滤过，参考是 6061 个）。改成只拷本宏块行（Y 取 `mb_y*16..+16`，U/V 取 `mb_y*8..+8`），导出 Y 也变 0.0000。滤波阶段读 `out_y`（上边界读已滤波的上一行、内部读刚拷入的本行），`rec_*` 始终未滤波供预测——与 libwebp 的 cache/top 样本机制一致。
19. （已排除、勿重试）`transform_ac3` 直接调 `transform_one` 与 libwebp 的 `TransformAC3_C` 等价；`transform_one` 两 pass 方向、`ac3_mul1/ac3_mul2`（libwebp 的 `MUL1`=20091 版↔我们的 `ac3_mul2`，`MUL2`=35468 版↔我们的 `ac3_mul1`）、`wht`、DC 取整（`+8>>4` / `+4>>3` / `0x80`）、`pred8` 模式映射（uvmode 0=DC 1=TM 2=V 3=H）、`fstrength`/`hev_thresh`/`limit`/`ilevel`、simple 滤波几何（左边 `2*limit+9`、内边 `x/y=4/8/12` 用 `limit`）全部核对无误。
20. **色度上采样不是最近邻**：`WebPDecodeRGB(A)` / ImageIO 默认是 fancy 双线性上采样，最近邻每像素差 0.6。按 `UpsampleRgbaLinePair_C` + `EmitFancyRGB` 写了 `upsample_rgba_pair` / `put_rgba`（含首行镜像 `top=cur=u[0]`、`while y + 2 < h` 的行对循环、偶数高度补末行 `(h-1)` 且用 `u[cu]`、`len` 为偶数时补末像素），MAE 0.61 → **0.00**。

历史行程（更早修掉的真 bug，按发现顺序，都是对照 libwebp 源码逐条比出来的）：

1. `clip8` 运算符优先级写错，`!(v & !0xff != 0)` 恒真 → 全白。
2. YUV→RGB 用了错误的裁剪函数，改回 libwebp 的 `VP8Clip8` + `VP8YuvToRgb` 系数。
3. 4×4 扫描顺序写成 z 序，libwebp 的 `kScan` 是行主序。
4. 4×4 预测器的 `DST(x,y)` 下标写反（`o[x*4+y]` → `o[x+y*4]`）。
5. 系数表的 band 索引多展开了一层。
6. 色度的 8×8 只有一条内边（`VFilter8i` 只在 +4 处），照抄亮度写了三条导致越界。
7. `do_filter2` 误写成 4 像素版。
8. 简单滤波的内边水平步进漏乘行距。
9. TM4/VE4 被批量替换误改。
10. 4×4 块级"上方参考行"判定只看了 `mb_y`，没看块在宏块内的行号。
11. above/left 的 `nz` 上下文槽位互相覆盖。
12. 布尔解码器 `range -= split` 少减 1（应 `range -= split_c`）。
13. 布尔解码器整体重写为 libwebp 的 32 位窗口实现。
14. 16×16 的 AC 块拷贝把 WHT 写好的 DC 冲掉了（只该拷 `1..16`）。
15. `VR4` 预测器整段重写；token 分区比特流解码器提到宏块行循环外（原先每行都从分区头重读）；行首 `mb_nz[0]` 清零、i4x4 `bx==3` 的 `tr` 取行错、`transform_one` 两 pass 转置方向错。

回归测试：`webp::tests::vp8_fixtures_exact`（5 张合成样本的 RGBA FNV-1a 校验和，跨平台）与
`webp::tests::vp8_fixtures_match_imageio`（macOS 上与 ImageIO 逐像素比，断言最大差 = 0），
样本在 `tests/data/vp8_*.webp`（17×13、1×1、2×2、400×1、131×97）。

导出 YUV 的调试钩子：`PRISM_VP8_YUV=<path>` 写出 `out_y/out_u/out_v`（stride 是宏块对齐的 560/280），
`PRISM_VP8_DUMP=<base>`（配 `PRISM_VP8_MAE`）写出 ours/ref 两张 PNG。

调试开关：`PRISM_VP8_DEBUG`（宏块级中间量）、`PRISM_VP8_MBMAP`、`PRISM_VP8_TOK`、`PRISM_VP8_FDEBUG`、
`PRISM_VP8_MBCOEF`、`PRISM_VP8_BITS`、`PRISM_VP8_COEF`、`PRISM_VP8_NOFILTER`（跳过滤波）、
`PRISM_VP8_MAE`（与系统解码逐宏块对比）、`PRISM_VP8_SYS=1`（强制系统解码）。
