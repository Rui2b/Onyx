# Prism 浏览器 · Onyx 引擎

[English](README.md) | **简体中文**

一个**全部用 Rust 从零写成**的浏览器：内核叫 **Onyx**，可执行文件叫 **prism**。没有 Chromium、没有 WebKit、没有 Gecko、没有 Servo——从一条 TCP 报文到屏幕上的一个像素，整条渲染管线都是自己实现的，最后还带一个基于 X11 的真实窗口。

- 仓库：<https://github.com/Rui2b/Prism>
- 下载：<https://github.com/Rui2b/Prism/releases/tag/1.0>（全部为单文件安装包：macOS Intel + Apple Silicon 通用 pkg、Linux amd64 / arm64 deb、Windows x86_64 / arm64 setup.exe）

```bash
cargo build --release
./target/release/prism examples/showcase.html --width 900 --height 10989 --out out/showcase.png --stats
# 或者开个窗口，鼠标点击能跑页面里的 JS
./target/release/prism examples/showcase.html --width 900 --height 640 --gui

# 自己打包自己（不借助 dpkg-deb / xar / tar）
./target/release/prism --make-deb dist/prism_1.0_amd64.deb
./target/release/prism --make-pkg dist/Prism-1.0.pkg
./target/release/prism --make-tar dist/prism-1.0-linux-x86_64.tar.gz
./target/release/prism --make-win dist/prism-1.0-windows-x86_64.zip --arch x86_64
./target/release/prism --inspect-pkg dist/Prism-1.0.pkg   # 读回自检
```

---

## 1. 它到底自己做了什么

| 环节 | 实现 | 依赖 |
| --- | --- | --- |
| URL 解析 / 相对解析 / 百分号编码 | `src/url.rs` | 自己写 |
| HTTP/1.1 客户端（chunked、gzip、重定向） | `src/net.rs` | 自己写 |
| TLS 1.2/1.3 握手与证书校验 | `src/net.rs` | rustls + ring |
| HTML 词法分析 + 树构建 | `src/html.rs` | 自己写 |
| CSS 解析（选择器、@media、简写展开） | `src/css.rs` | 自己写 |
| 层叠 / 继承 / 计算样式 | `src/style.rs` | 自己写 |
| 布局（BFC / IFC / 表格 / Flex / Grid / 浮动 / 绝对定位） | `src/layout.rs` | 自己写 |
| TrueType 轮廓（`glyf`）+ 抗锯齿光栅化 | `src/font.rs` | 自己写 |
| OpenType CFF 轮廓（Type2 charstring，含 CID） | `src/cff.rs` | 自己写 |
| 绘制（背景、圆角、边框、文字、图片、图层合成） | `src/paint.rs` | 自己写 |
| DEFLATE 压缩 / 解压（LZ77 + Huffman） | `src/deflate.rs` | 自己写 |
| PNG 编码 / 解码（自适应滤波） | `src/png.rs` | 自己写 |
| JPEG 解码（基线 + 渐进式，Huffman + IDCT） | `src/jpeg.rs` | 自己写 |
| GIF 解码（LZW、调色板、透明色、隔行） | `src/gif.rs` | 自己写 |
| WebP 无损解码（VP8L：前缀码 + LZ77 + 颜色缓存 + 四种变换） | `src/webp.rs` | 自己写 |
| WebP 有损解码（VP8 关键帧：布尔解码器 + 预测器 + 变换 + 环路滤波 + fancy 色度上采样） | `src/vp8.rs` | 自己写（默认路径，与 libwebp 逐像素一致） |
| SVG 光栅化（path/shape/transform/fill-stroke/渐变/`<text>`/`clipPath`） | `src/svg.rs` | 自己写 |
| JavaScript 引擎（class/原型链/正则/Promise/async-fetch） | `src/js.rs` | 自己写 |
| X11 窗口：标签页栏 / 历史栈 / 滚动条，自带合成画布 | `src/window.rs` | 系统 `libX11`（纯 FFI，无 GUI 框架） |
| Canvas 2D（`fillRect` / 路径 / `arc` / `fill` / `stroke` / `fillText` / `drawImage` / 渐变 / `clip` / `transform` / `save-restore`） | `src/canvas.rs` | 自己写 |
| 安装包：`gzip` / `tar` / `ar` / `cpio(odc)` / `xar` / `sha1` | `src/pkg.rs` | 自己写（不调 `dpkg-deb` / `xar` / `tar`） |

**第三方代码只有 TLS**（`rustls` + `ring`）**和 `wuff`**（一个 no_std 的 WOFF2/Brotli 解容器器，只负责把 WOFF2 还原成 sfnt 字体表，之后仍走 Onyx 自己的字体解析）。密码学不该由一个人手写；WOFF2 的 Brotli 解压也不值得重复造轮子。除此之外 `Cargo.toml` 里没有任何渲染、图片编解码、脚本相关的 crate；窗口那层也只是直接 `#[link(name="X11")]` 调 Xlib，没有引入 egui/SDL/winit。

**约 6.5 万行 Rust**（47 个模块），P13 测试数：Linux 上 **202 个全部通过**、macOS 上 **202 个全部通过**，release 可执行文件约 5 MB。

**本轮 P0 能力**：表单输入（input/textarea/select/checkbox/radio/button，焦点、光标、选区、复制粘贴、Enter 提交、Tab 切换、input/change/focus/blur/submit 事件）；页面文本拖选与复制；真实 JavaScript 定时器（`setTimeout`/`setInterval` 跨事件持久化，由帧循环驱动）；`document.cookie` 与持久 Cookie 罐；`fetch` 的 CORS 预检与 `Access-Control-Allow-Origin` 校验；`<iframe src/srcdoc>` 位图渲染；工具栏新增书签、页面查找、菜单按钮（均为可见图标并保留快捷键），书签管理面板 `~/.prism-bookmarks`、设置面板（图片/JavaScript 开关）、页面查找条高亮与上下跳转。

**本轮 P1 能力**：
- **SPA 框架兼容**：`history.pushState/replaceState/back/forward/go`（同源校验、前进栈截断、URL/base_url/location 同步且不重新加载）、`popstate`/`hashchange`（带 `state`）、`document.readyState` 的 `loading→interactive→complete` 与 `readystatechange`/`DOMContentLoaded`/`load` 事件、`onclick`/`onpopstate` 等属性事件处理器、`MutationObserver`（childList/subtree/attributes/characterData/takeRecords/disconnect）。
- **Web Components 与 Shadow DOM**：全局 `Event`/`CustomEvent`/`Node`/`Element`/`DocumentFragment`/`Document`/`Window`/`HTMLElement`/`MutationObserver`/`customElements`；自定义元素类沿原型链查方法/getter；`attachShadow` 与 `shadowRoot`（查询作用域隔离）、`template.content` 克隆、`cloneNode`/`matches`/`closest`/`getRootNode`/`replaceWith`/`prepend`/`before`/`after`、`connectedCallback`/`disconnectedCallback`；渲染前刷新动态 `<style>` 和 Shadow DOM 内 `<style>`，影子内样式按宿主/容器作用域隔离并支持 `:host` / `:host(.class)`。
- **字体与图片**：`@font-face` 支持 WOFF1（自研 DEFLATE 解压后重建 sfnt 表）与 WOFF2（`wuff` 解 Brotli 得到 sfnt 后交给自研字体解析器），TTF/OTF/TTC 照旧；新增自研 BMP（24/32 位、正/倒高度）、ICO/CUR（内嵌 BMP DIB）与 TIFF（小端/大端未压缩 RGB）解码，macOS 上另保留 ImageIO 兜底。
- **下载与上传**：`<a download>`、`data:` URL、表单提交写入 `~/Downloads`（唯一文件名、`Content-Disposition` 文件名、本地路径复制）；`input type=file` 路径输入面板、`input.files`（name/size/type）与 `multipart/form-data` 上传请求体。
- **标签页与会话恢复**：多标签、活动标签与滚动位置持久化到 `~/.prism-session.json`（可用 `PRISM_SESSION_FILE` 覆盖），下次从起始页启动时恢复；关闭标签可用 `Ctrl+Shift+T` 重新打开（最多 16 条）。
- **布局修复**：flex 项带 padding/border 的 `content-box` 宽度计算已修正（此前相邻卡片会重叠），`--stats` 渲染截图里的卡片已不再重叠。

**本轮 P9 字体能力**：
- **可变字体与 WOFF2 CFF/CFF2**（新建 `varfont.rs`，扩展 `cff.rs`、`font.rs`、`paint.rs`、`layout.rs`、`session.rs`）：从零实现 OpenType 可变字体数据：`fvar`（轴与归一化）、`avar` 分段映射、ItemVariationStore / VarData 区域标量（短字/长字、DeltaSetIndexMap）、`HVAR` 字宽增量、`gvar` 字形增量（packed 点号与增量、共享/内嵌 peak 元组、中间区域、共享/私有 point numbers）以及 CFF2 的 VariationStore。`cff.rs` 新增 CFF2 读取（`Cff2Font`：32 位 CHARSTRING 索引、Top DICT 里的 vstore、FDArray/FDSelect），Type 2 解释器支持 CFF2 的 `vsindex` 与 `blend`（默认值与内联 delta 按区域标量加权）。`font.rs` 解析 `fvar`/`avar`/`gvar`/`HVAR`/`CFF2`，把 `gvar` 增量应用到 `glyf` 轮廓（简单与复合字形），按请求字重渲染 CFF2 轮廓，通过 HVAR 调整字宽；绘制/排版/测量路径改为传真实数值 `font-weight`（不再只是粗体开关），因此 `font-weight: 400..700` 对 `glyf` 与 CFF2 可变字体连续插值，WOFF2 包装的可变字体同样生效；字体本身带 `wght` 轴时不再做合成加粗。没有变体表的字体行为与之前完全一致。测试夹具 `tests/fixtures/{varbold.ttf,varbold.woff2,cff2.otf,cff2.woff2,cff.otf,cff.woff2}` 由 fontTools 生成，验证 TTF/WOFF2 与 CFF2/OTF 在字重 400 和 700 下的字形边界。
- **P9 之后仍未做的（如实说明）**：GPU 硬件光栅合成、内置 H.264/HEVC/VP9/AV1 解码器、Linux/Windows 内置 AVIF/HEIF/JPEG XL 解码。（HTTP/3 已在 P10 完成；三平台读屏桥已在 P12 完成。）

**本轮 P13 引擎收口（WebGL 1.0 补全 + CSS 多列/圆角背景滤镜 + 声明式 Shadow DOM）：**
- **WebGL 1.0 补全**（`src/webgl.rs`，新增 5 个单测）：帧缓冲对象——`createFramebuffer`/`deleteFramebuffer`/`isFramebuffer`/`bindFramebuffer`/`framebufferTexture2D`/`framebufferRenderbuffer`/`checkFramebufferStatus`，`clear` 与 `readPixels` 作用于当前绑定的 FBO，`getParameter(FRAMEBUFFER_BINDING/RENDERBUFFER_BINDING)`，颜色附件纹理在解绑/删除 FBO 时把内容刷回纹理（之后 `texture2D` 能采到离屏渲染结果；深度/模板纹理附件不支持会报 `INVALID_OPERATION`）；renderbuffer——`createRenderbuffer`/`deleteRenderbuffer`/`isRenderbuffer`/`bindRenderbuffer`/`renderbufferStorage`，颜色格式 RGBA4/RGB5_A1/RGB565、深度 DEPTH_COMPONENT16、模板 STENCIL_INDEX8/DEPTH24_STENCIL8/DEPTH_STENCIL，格式与附件类型不匹配报 `INVALID_OPERATION`；真正的 8 位模板缓冲与模板测试——`stencilFunc`/`stencilFuncSeparate`/`stencilOp`/`stencilOpSeparate`/`stencilMask`/`stencilMaskSeparate`/`clearStencil`，7 种模板操作（KEEP/REPLACE/INCR/DECR/INVERT/INCR_WRAP/DECR_WRAP，饱和与回绕按规范）；`colorMask` 四通道写掩码；mipmap——`generateMipmap` 用盒式滤波逐级缩到 1x1，缩减时按 varying 的屏幕空间导数算每片元 LOD，支持 NEAREST/LINEAR × MIPMAP_NEAREST/LINEAR 四种缩小滤镜（LINEAR_MIPMAP_LINEAR 为三线性），`texImage2D`/`texSubImage2D` 会作废旧 mip 链；LINES / LINE_STRIP / LINE_LOOP 图元（DDA 光栅化）；`OES_element_index_uint` 与 `WEBGL_debug_renderer_info` 扩展对象以及 `getSupportedExtensions()`（返回字符串数组）。WebGL 仍缺：立方体/3D/压缩纹理、变换反馈、`#define` 以外的 GLSL 预处理器、多渲染目标、深度/模板纹理附件（`WEBGL_depth_texture`）、MSAA、硬件加速。
- **CSS 多列与背景滤镜**（`src/style.rs`、`src/layout.rs`、`src/paint.rs`，新增 2 个单测）：`column-span: all` —— 跨栏元素把多列内容切成若干段，每段独立按本段总高/栏数分栏，跨栏元素按整幅宽度插在段之间；`backdrop-filter` 在 `border-radius` 下按圆角矩形裁剪回写（圆角外像素保持原样），不再只是矩形。
- **声明式 Shadow DOM**（`src/dom.rs`、`src/html.rs`、`src/js.rs`，新增 1 个单测）：解析 HTML 时遇到 `<template shadowrootmode="open|closed">` 就把它升级为宿主下的真实影子根（新建 `<div data-prism-shadow="<id>">` 取代模板在树上的位置，模板内容整体搬入并移除模板；`shadowRoot` 属性对 open 返回该根、closed 返回 null；之后再调 `attachShadow` 会复用这个声明式根而不是新建；样式作用域、`<slot>` 投影沿用既有机制）。
- **本轮测试**：新增 8 个 P13 单测（FBO 离屏渲染→读回→贴图采样闭环、模板测试/stencilMask、LINES/LINE_STRIP、mipmap 生成与 LOD/三线性采样、renderbuffer FBO 与扩展对象、column-span、圆角 backdrop-filter、声明式 Shadow DOM 与 slot 投影），全套 Linux 202 个通过。
- **P13 之后仍然没做的（如实说明）**：GPU 硬件光栅合成（Metal/Vulkan/OpenGL）、内置 H.264/HEVC/VP9/AV1 解码器、Linux/Windows 内置 AVIF/HEIF/JPEG XL 解码器、brotli 内容编码、`grid-template-rows: subgrid`、`prefers-color-scheme: dark`、多列布局 `break-inside: auto` 拆块、HTTP/2 完整多路复用、Windows 真机运行验证。

**本轮 P12 三平台读屏桥能力**（Linux AT-SPI 收尾、macOS VoiceOver、Windows Narrator）：
- **Linux AT-SPI 收尾**（`a11y_atspi.rs`）：新增 `org.a11y.atspi.Component`（`Contains`、`GetAccessibleAtPoint`、`GetExtents`、`GetPosition`、`GetSize`、`GetLayer`、`GetMDIZOrder`、`GetAlpha`、`GrabFocus`；矩形来自布局盒加滚动偏移，点命中取包含该点的最深节点）；`Text` 接口补上选区与光标（`GetSelection`、`AddSelection`、`SetSelection`、`RemoveSelection`、`GetRangeExtents`、`GetAttributeRun`、`GetDefaultAttributeSet`、`GetAllAttributes`，`SetCaretOffset` 改为可写）、新增 `org.a11y.atspi.EditableText`（`SetTextContents`、`InsertText`、`DeleteText` 真正写回 DOM 输入框；`CopyText`/`CutText`/`PasteText` 返回 false）；`Properties` 的 `CaretOffset` 改为真实光标（此前恒为 0），状态位增加 `focused`；新增变更事件信号 `org.a11y.atspi.Event.Object`（`PropertyChange`、`StateChanged`、`ChildrenChanged`、`TextChanged`（delete+insert）、`ValueChanged`、`TextCaretMoved`、`TextSelectionChanged`、`BoundsChanged`），每帧比对旧新快照后发出。
- **Linux 实测**（`dbus-run-session` + Xvfb + python dbus_next）：文档/标题/按钮/输入框 extents、`Contains(中心)=true / 框外=false`、`GetAccessibleAtPoint` 命中 heading 与 push button；输入框 `InsertText(0,"hello",5)=true` → `Text="hello"`、`CaretOffset=5`，并收到 `TextChanged ["insert",0,5,"hello"]` 与 `ValueChanged`；`SetSelection(0,0,5)` → `SelectionCount=1`、`GetSelection=[0,5]` 并收到 `TextSelectionChanged`；`RemoveSelection` → 0；`SetCaretOffset(2)` → 收到 `TextCaretMoved ["",2,0,""]`；`DeleteText(1,3)` → `"hlo"`；`SetTextContents("你好")` → `CharacterCount=2`；`GrabFocus` → 状态含 focused 位；复选框 `DoAction(0)=true` → `StateChanged ["checked",4,1]`。
- **macOS VoiceOver（NSAccessibility）**（新建 `src/a11y_mac.rs`，约 1000 行）：用 objc runtime 动态创建 `PrismA11yElement`（NSObject 子类，`class_addMethod` 实现 `accessibilityRole/Label/Title/Value/Children/Parent/Window/Frame/ActionNames/accessibilityPerformPress/accessibilityEnabled/accessibilityFocused/setAccessibilityFocused:/accessibilitySelectedTextRange/setAccessibilitySelectedTextRange:/accessibilityNumberOfCharacters/accessibilitySelectedText/setAccessibilityValue:`）；角色映射 heading→AXHeading、paragraph→AXStaticText、link→AXLink、button→AXButton、textbox→AXTextField、searchbox→AXSearchField、checkbox→AXCheckBox、radio→AXRadioButton、slider→AXSlider、combobox→AXPopUpButton、spinbutton→AXIncrementor、img→AXImage、document→AXWebArea；窗口 view 设为 accessibility element，`accessibilityChildren` 指向文档 AXWebArea，Frame 用 `convertRect:toView:nil` + `convertRectToScreen:` 换算屏幕坐标；值/标题/布局/焦点变化发 `NSAccessibilityValueChangedNotification`/`TitleChanged`/`LayoutChanged`/`FocusedUIElementChanged`；AXPress 与写值、选区改写排队，由 `Session::render` 下一帧写回 DOM。
- **macOS 自测**（Mac 上 aarch64 实跑 `PRISM_A11Y_MAC_SELFTEST=quit`）：树 `AXWebArea "Bridge Test"` → `AXHeading "Hello World"`、`AXButton "Click me"`(AXPress)、`AXLink "Link text"`(AXPress)、`AXCheckBox "Agree"`(value=false, AXPress)、`AXTextField "Search"`、`AXTextField "abc"`；`accessibilityPerformPress(AXCheckBox)=true`，按下后重新读回 `AXCheckBox value=true` 并再发布成功。**如实说明**：未在真正开启 VoiceOver 的情况下人工端到端验证；`AXIsProcessTrusted=false`（终端没有辅助功能权限，AXAPI 客户端方向的探测被跳过）；textarea 目前也映射为 AXTextField（A11yNode 不带标签名）。
- **Windows Narrator / UI Automation**（新建 `src/a11y_uia.rs`）：手写 COM 接口表实现 `IRawElementProviderSimple`、`IRawElementProviderFragment`、`IRawElementProviderFragmentRoot`（IID 取自 MinGW-w64 `uiautomationcore.h`：`d6dd68d1-…`、`f7063da8-…`、`620ce2a5-…`）、`IInvokeProvider`、`IToggleProvider`、`IValueProvider`（`SetValue` 写回 DOM）、`ISelectionItemProvider`；窗口过程处理 `WM_GETOBJECT`（`UiaRootObjectId=-25` 与 `OBJID_CLIENT=-4`）并调用 `UiaReturnRawElementProvider` 交出根元素；`ElementProviderFromPoint` 做屏幕坐标命中测试，`GetFocus` 返回当前焦点节点，`Navigate` 支持 Parent/NextSibling/PreviousSibling/FirstChild/LastChild，`GetRuntimeId` 返回 `[42, node+1]`；每帧发布快照，值/名称/开关状态变化用 `UiaRaiseAutomationPropertyChangedEvent`，焦点用 `UiaRaiseAutomationEvent(UIA_AutomationFocusChangedEventId)`，子节点变化用 `UiaRaiseStructureChangedEvent`；Narrator 的 Invoke/Toggle/Select/SetValue 入队，由 `Session::render` 下一帧执行；`GetPropertyValue` 返回 ControlType、Name、BoundingRectangle(VT_ARRAY|VT_R8)、IsEnabled、IsKeyboardFocusable、HasKeyboardFocus、Value.Value、Value.IsReadOnly、IsInvokePatternAvailable、IsTogglePatternAvailable、IsValuePatternAvailable、IsSelectionItemPatternAvailable、Toggle.ToggleState、SelectionItem.IsSelected。**如实说明**：未实现 `ITextProvider`（Narrator 读文本走 Name/Value）；只在本机交叉编译并确认导入表链接了 `UIAutomationCore.dll` 的 `UiaReturnRawElementProvider`/`UiaRaiseAutomationEvent`/`UiaRaiseAutomationPropertyChangedEvent`/`UiaRaiseStructureChangedEvent`（x86_64 与 aarch64 两个 Windows 目标），**没有在真实 Windows 上运行过，Narrator 也没有实测**。

**本轮 P11 Linux AT-SPI 无障碍桥能力**（`src/a11y_atspi.rs`）：
- 把 Onyx 的无障碍树（角色、可访问名称、值/描述、checked/expanded/disabled 状态）发布到 Linux 无障碍总线：应用根 `/org/a11y/atspi/accessible/root`、文档框架 `/org/a11y/atspi/accessible/1`、其后每个节点一条对象路径，并通过 `org.a11y.atspi.Socket.Embed` 向 `org.a11y.atspi.Registry` 注册。libdbus 运行时 `dlopen` 加载（无编译期依赖）；总线地址依次取 `AT_SPI_BUS_ADDRESS`、会话总线上 `org.a11y.Bus.GetAddress`、`DBUS_SESSION_BUS_ADDRESS`。
- 已实现接口：`org.a11y.atspi.Accessible`（`GetChildAtIndex`/`GetChildren`/`GetRole`/`GetRoleName`/`GetLocalizedRoleName`/`GetState`/`GetAttributes`/`GetInterfaces`，属性 `Name`/`Description`/`Parent`/`Children`/`Role`/`Interfaces`/`ChildCount`）、`org.a11y.atspi.Action`（交互控件：`GetActions`/`DoAction`/`GetActionName`/`GetLocalizedActionName`/`GetActionDescription`/`GetKeyBinding`，属性 `NActions`；`DoAction(0)` 把 DOM 节点入队，GUI 会话下一帧调 `activate_a11y_node` 真正激活）、`org.a11y.atspi.Text`（文本类节点：标题/段落/链接/按钮/输入框/标签/表格单元格；`GetText`/`GetCharacterCount`/`GetCharacterAtOffset`/`GetTextAtOffset`/`GetSelectionCount`/`GetCaretOffset`，`SetCaretOffset` 只读返回 false，`GetAttributes`；文本取自节点可访问名称/值，只读）、`org.freedesktop.DBus.Properties`（`Get`/`GetAll`，`Set` 返回只读错误）、`Introspect`。GUI 每次渲染刷新快照；`PRISM_A11Y_BRIDGE=1 prism page.html` 可无窗口常驻供测试。
- 实测：`dbus-run-session` 内用 D-Bus 客户端逐层查询通过：应用 → 文档框架 `Bridge Test` → heading `Hello World`、push button `Click me`、link `Link text`、check box `Agree`（含状态字）。
- **P11 时仍未做、已在下一轮 P12 补齐**：AT-SPI 的 `Component` 接口与变更事件信号、Text 的光标/选区与可编辑、macOS VoiceOver（NSAccessibility）桥、Windows Narrator（UIA）桥（详见下面 P12）。仍然没做的：GPU 硬件光栅合成、内置 H.264/HEVC/VP9/AV1 解码器、Linux/Windows 内置 AVIF/HEIF/JPEG XL 解码。

**本轮 P10 HTTP/3（QUIC v1）能力**：
- **HTTP/3 客户端**（新建 `src/http3.rs` 约 1500 行，图/表数据在 `src/hpack_tables.rs`）：传输层 QUIC v1 全部自研——变长整数、Initial/Handshake/1-RTT 包加解密与包头保护（只有 TLS 1.3 握手与密钥派生交给 `rustls::quic`）、CRYPTO/STREAM/ACK/MAX_DATA/MAX_STREAMS/NEW_CONNECTION_ID/PATH_CHALLENGE/HANDSHAKE_DONE/CONNECTION_CLOSE 帧、按加密级别重组的 CRYPTO 与多流按偏移+FIN 重组、PTO 重传（300ms 起翻倍至 3s，最多 5 次）；HTTP/3 层有控制流 + SETTINGS（QPACK 动态表容量 0）、两条单向 QPACK 流、请求流上的 HEADERS/DATA/trailers/GOAWAY，QPACK 静态表 99 项（RFC 9204）+ 字面量名字/值编解码 + 自建 Huffman 解码树（RFC 7541 码表）。
- **接入 `src/net.rs`**：任何响应带 `alt-svc: h3=…` 就按主机缓存（认 `ma=`，上限 7 天），下次同主机请求优先走 HTTP/3；`PRISM_HTTP3=1` 对所有 HTTPS 强制先试 H3，`PRISM_HTTP3_HOSTS=host[:port],…` 显式指定主机，`PRISM_HTTP3=0` 关闭；任何失败（含 60 秒失败负缓存）自动回退 TCP 的 HTTP/2 / HTTP/1.1，Cookie、gzip/deflate 解压与 TCP 路径一致。
- **实测**：本机起 `aioquic` HTTP/3 服务器联调通过：`GET /`（200）、`GET /hdr`（自定义响应头，含 Huffman 编码的名字/值与 Set-Cookie）、`GET /big`（64 KiB 正文跨包重组）、`POST /echo`（请求体与请求头回显），另加一条走 `net::fetch` 的端到端集成测试。
- **这一轮清单里仍然没做的（如实说明）**：GPU 硬件光栅合成、内置 H.264/HEVC/VP9/AV1 解码器、Linux/Windows 内置 AVIF/HEIF/JPEG XL 解码。（平台读屏桥已在 P12 完成。）

**本轮 P8 能力**：
- **WebExtension 收口**（`extensions.rs`、`extwe.rs`、`js.rs`、`main.rs`）：自己写的小 JSON 解析器读 MV3/MV2 manifest，权限拆成 API 权限与主机权限（MV2 写在 `permissions` 里的主机匹配会挪进主机权限）；`content_scripts` 支持 `matches`、`exclude_matches`、多条 `js`/`css` 和三个注入时机（`document_start` 在页面脚本前、`document_end` 在页面脚本后 load 前、`document_idle` 在 load 事件后）；旧的平铺 `matches/js/css` 写法继续可用（按完全信任处理，自动授予 `storage`/`tabs`/`action`）。每个扩展的后台页 / service worker 跑在独立的 Onyx JS 解释器线程（支持 `background.service_worker`、`background.scripts`、`background.page` 及页面里的本地 `<script src>` 列表）；兼容层提供 `chrome.runtime`（`id`、`getManifest`、`getURL`、`getPlatformInfo`、`sendMessage`、`onMessage`、`onInstalled`、`connect` 桩）、`chrome.storage.local/sync/session`（`get/set/remove/clear`，按扩展落盘成 JSON：`PRISM_EXT_STORAGE_DIR` 或 `~/.prism-ext-storage/<id>.json`）、`chrome.tabs.query/get`（当前标签）、`chrome.action`/`chrome.browserAction`（`setBadgeText`、`setBadgeBackgroundColor`、`setTitle`、`setPopup` 及读取方法、`onClicked`）、`chrome.permissions.contains/getAll/request/remove`、`chrome.i18n.getMessage/getUILanguage`；API 调用按声明的权限放行。内容脚本 `runtime.sendMessage` 能到后台 `onMessage` 并把 `sendResponse` 的值带回来；后台首次启动会派发一次 `onInstalled`。**没做的**：`runtime.connect` 端口、`tabs.sendMessage` 发给内容脚本、跨上下文的 `storage.onChanged` 通知、`scripting`、`webRequest`、`webNavigation`、`alarms`、`notifications`、`declarativeNetRequest`、扩展 popup 页面渲染 / `web_accessible_resources`、Chrome 商店 CRX 打包。
- **内置视频解码器**（`vidnative.rs`）：自研 AVI（RIFF）解复用（扫 `hdrl`/`strl`/`movi`，读 `avih`/`strh`/`strf`，支持 `rec ` 列表）+ Motion-JPEG（`MJPG`/`JPEG`/`dmb1`）帧解码，复用自研 JPEG 解码器；另支持裸 MJPEG 文件（按 SOI..EOI 切帧）；按流 scale/rate 选帧、内置时长解析（不用 ffprobe）、双线性缩到 320×180。AVI/MJPEG 视频不再需要系统 `ffmpeg`；H.264/HEVC/VP9/AV1 仍回退 ffmpeg。
- **P8 这一轮之后仍然没做的（如实说明，后续 P9/P10/P12 已补上字体、HTTP/3 与三平台读屏桥）**：GPU 硬件光栅合成、内置 H.264/HEVC/VP9/AV1 解码器、Linux/Windows 内置 AVIF/HEIF/JPEG XL 解码。

**本轮 P7 能力**：
- **WebGL 1.0 软件实现**：`<canvas>.getContext('webgl')` 可用，新建 `src/webgl.rs`：自研 GLSL ES 1.0 子集解释器（attribute/uniform/varying、vec/mat 类型与 swizzle、常用内置函数含 `texture2D`、用户函数、if/for/while/三目/复合赋值）+ 纯 Rust 软件光栅器（TRIANGLES / STRIP / FAN / POINTS、深度测试 8 种函数、裁剪框、剔除面、混合因子表、NEAREST/LINEAR 采样与 3 种 wrap、`readPixels`、`drawArrays`/`drawElements`、类型化数组、约 200 个 GL 常量）；画好的位图与 Canvas 2D 一样交给布局/绘制层上屏。P13 已补：FBO/renderbuffer、模板缓冲与模板测试、mipmap 生成与 LOD 采样、LINES/LINE_STRIP/LINE_LOOP、`OES_element_index_uint`/`WEBGL_debug_renderer_info` 扩展对象。仍缺：立方体/3D/压缩纹理、变换反馈、GLSL 预处理器宏（`#define` 除外）、多渲染目标、深度/模板纹理附件、MSAA；片元是逐像素解释执行，没有 GPU 加速，所以慢。
- **Service Worker 与 Cache Storage**：新建 `src/sw.rs`：`navigator.serviceWorker.register(脚本[, {scope}])` 把本地或 HTTP 的 worker 脚本装进独立的 Onyx JS 解释器线程；`self.addEventListener('fetch', ...)` / `onfetch` 收到 `FetchEvent`（`request.url/method/headers/text()`、`respondWith`、`waitUntil`、`passThroughOnException`），`self.skipWaiting()` / `clients.claim()` 可调用（不派发 install/activate 生命周期事件）；页面 `fetch()` 命中已注册作用域（最长前缀优先）时交给 worker，`respondWith` 给的响应（支持多级 then 链）返回给页面，没给就走网络。Cache Storage（`caches.open/has/delete/keys/match`，`cache.put/match/matchAll/add/addAll/delete/keys`）落盘到 `PRISM_SW_CACHE`（默认 `~/.prism-sw-cache.bin`）；新增 `Response` / `Headers` / `Request` 构造器，`response.text()/json()/arrayBuffer()/clone()` 返回 Promise。顺带修了 Promise：`then` 会等前驱 Promise 落定、会沿嵌套 then 链继续取值（之前嵌套链会提前拿到 undefined）。

**本轮 P6 能力**：
- **HTTP/2 客户端**：TLS 上通过 ALPN 协商 `h2`（服务器或中间网络不允许时自动回退 HTTP/1.1，`PRISM_HTTP2=0` 可强制关闭）；自研 HPACK 编解码（静态表 + 动态表 + RFC 7541 Huffman 解码）；处理 SETTINGS / HEADERS / CONTINUATION / DATA / WINDOW_UPDATE / PING / RST_STREAM / GOAWAY 帧，连接级与流级流控窗口更新，响应 gzip/deflate 解压，Cookie 读写照常。限制：每个请求一条连接，不做同连接多路复用与服务器推送，也不支持 HTTP/3（QUIC）。
- **自安装自动更新**：主菜单新增可见按钮「安装更新」，CLI 新增 `prism --update`；检查 GitHub Release → 下载本平台安装包（private 仓库支持 `PRISM_UPDATE_TOKEN`，跨主机重定向自动去掉 Authorization）→ 用自研解析器直接从 `.pkg`（xar → cpio）或 `.deb`（ar → tar）里取出新二进制 → 校验平台魔数 → 原子替换当前可执行文件（Windows 走安装包的 `/S` 静默模式，先把正在运行的 `prism.exe` 改名为 `prism.exe.old` 再写入新版本）；没有写权限时明确报错提示用管理员权限或手动安装。

**本轮 P5 能力**：
- **ES Modules**：`<script type="module">` 生效，支持静态 `import`/`export`（默认/具名/重导出/命名空间/`export *`）、动态 `import()`、`import.meta`、模块独立作用域、循环依赖先登记后执行；自研 JS 词法器（`src/jsmod.rs`）把顶层声明改写成运行时调用，本地/`file://`/HTTP 路径都能解析（裸模块名报错）。限制：导入绑定是按值快照而非实时绑定，不支持 import map 和顶层 await。
- **Shadow DOM 完整 slot 与选择器**：`<slot>` 投影（默认槽/具名槽/fallback）、`assignedNodes`/`assignedElements`/`assignedSlot`、`::part()` 与 `::slotted()` 选择器、`element.part.add/remove/toggle/contains`，以及 `display: contents`。投影方式是把 light DOM 节点物理移进槽里（近似实现，`{flatten:true}` 不展平嵌套槽）；声明式 Shadow DOM（`<template shadowrootmode="open|closed">`）已在 P13 实现（解析期升级、`shadowRoot` 可读、`attachShadow` 复用、closed 对 JS 隐藏）。
- **CSS**：`mask-image`（线性/径向渐变 alpha 遮罩图层）、`backdrop-filter`（对元素背后已画像素做滤镜；P13 起按 `border-radius` 圆角裁剪）、`grid-template-columns: subgrid`（继承父网格列轨道，行方向按自动行）、多列布局的 `column-span: all`（P13，跨栏元素把内容切段各自分栏）与 `break-before`/`break-after: column`（强制换栏）、`break-inside` 解析（块不拆栏，等价于整体 avoid），并修正 `gap` 对网格不生效的问题。

**本轮 P4 能力**：
- **EventSource / SSE**：流式 HTTP 读取与 `text/event-stream` 解析（`event`/`data`/`id`、多行 data 拼接、注释行忽略）；JS 暴露 `EventSource`（`readyState`、`onopen`/`onmessage`/`onerror`、`close`、`addEventListener`）。
- **Web Worker 基础版**：`new Worker(url)` 支持本地与 HTTP 脚本，在独立 OS 线程中拥有独立 Onyx JS 运行时；支持 `postMessage`/`onmessage`/`onerror`/`terminate` 与 `addEventListener` 消息回传（暂无 `importScripts`、结构化克隆与嵌套 Worker）。
- **图片系统兜底**：非内置图片格式（AVIF/HEIF/JPEG XL 等）在 Linux/Windows 上可通过系统 `ffmpeg`/`ffprobe` 解码（`<picture><source type="image/avif">` 在 ffmpeg 可用时不再被跳过）；macOS 继续走 ImageIO，ffmpeg 作为后备。

**本轮 P3 能力**：
- **网络与 JS**：自研 RFC 6455 WebSocket 客户端（`ws://`/`wss://` 握手校验、客户端掩码帧、文本/二进制/关闭/ping-pong、分片重组、后台读线程），JS 暴露 `WebSocket`（常量、`readyState`、`send`/`close`、`onopen`/`onmessage`/`onclose`/`onerror`、`addEventListener`）；Navigation API 基础（`navigation.entries()`/`currentEntry`/`navigate(url,{history,state})`/`back`/`forward`/`canGoBack`/`canGoForward`）与可写 `history.scrollRestoration`。
- **CSS 媒体偏好**：`prefers-color-scheme: light`、`prefers-reduced-motion: no-preference`、`hover`、`pointer`、`orientation`、`color-gamut`、`scripting`、`display-mode` 与原有宽高查询组合求值。
- **密码加密**：凭据改用 AES-256-GCM 加密落盘（每条随机 nonce，机器密钥 `~/.prism-key` / `PRISM_KEY_FILE`，权限 0600）；旧版十六进制记录仍可读取，下次保存自动改成密文。
- **扩展兼容层**：内容脚本可用 `chrome`/`browser` 的 `runtime.id`、`runtime.getManifest()` 与基于 localStorage 的 `storage.local.get/set/remove/clear`。
- **视频解码**：检测到系统 `ffmpeg`/`ffprobe` 时解码视频帧（H.264/VP9/AV1 等取决于本机 ffmpeg 编译的编码器，320×180 RGBA，250ms 节流抽帧，ffprobe 读容器时长）；未安装 ffmpeg 时回退到 poster/占位控制条。
- **更新检查**：`prism --check-update` 与主菜单可见的“检查更新”，读取 GitHub Release 元数据（`PRISM_UPDATE_URL` 可覆盖，private 仓库需 `PRISM_UPDATE_TOKEN`），匹配当前平台安装包名；只检查提示，不替换运行中的二进制。

**本轮 P2 能力**：
- **合成与局部重绘**：页面位图缓存 + 仅 chrome 变化时复用页面位图的局部重绘（打开/关闭菜单、面板、地址栏输入等不再重跑样式/布局/光栅化；`PRISM_COMPOSITOR=1` 可打印 hits/partials/misses）。仍是软件光栅，窗口后端把成品帧交给系统合成器，不是硬件 GPU 光栅化。
- **后台标签休眠**：非活动标签 30 秒后休眠（`PRISM_SLEEP_MS` 可覆盖），释放 DOM/JS/图片只留地址/历史/滚动；切回时按原地址重载并恢复滚动位置与历史栈。
- **无痕模式**：工具栏新增可见的无痕按钮（帽檐眼镜图标，当前状态高亮，地址栏显示“无痕”徽标），也支持 `--private`；无痕下使用独立内存 Cookie 罐、不写 `~/.prism-session.json`、不保存密码与 localStorage，退出无痕时清空内存罐。
- **密码管理**：登录表单自动填充在页面脚本执行前完成；提交表单保存用户名/密码到 `~/.prism-passwords`（`PRISM_PASSWORD_FILE` 可覆盖，Unix 0600；P3 起 AES-256-GCM 加密）；主菜单“密码管理”面板可查看/删除条目。
- **轻量扩展**：`~/.prism-extensions/<id>/manifest.json` 支持 `name`、`matches`（glob）、`js`、`css`；匹配页面的 CSS 在样式计算前注入、JS 在页面脚本之后 load 事件之前执行；“扩展管理”面板可启用/禁用（`PRISM_EXTENSIONS_DIR` 可覆盖目录）。
- **音视频**：`<audio>`/`<video>` 由引擎自绘原生控制条（播放/暂停按钮、进度条、poster 底图；无 poster 的 video 有渐变占位和中央播放键）；WAV 时长自研探测；音频走系统播放器（macOS `afplay`，Linux `ffplay`/`paplay`/`aplay`，Windows PowerShell `SoundPlayer`/`ffplay`），没有播放器时仍推进时间线并静音；JS 提供 `play`/`pause`/`load`/`canPlayType` 与 `currentTime`/`duration`/`paused`/`ended`/`muted`/`loop`/`volume`/`readyState`/`error`。
- **无障碍**：自研无障碍树（角色/可访问名称/值/选中/禁用/展开/标题层级），`--a11y` 输出 JSON，“无障碍树”面板可视化；无表单焦点时 Tab/Shift+Tab 在链接/按钮/输入框间移动并绘制焦点环，Enter 激活链接/按钮/表单，`aria-label`/`aria-labelledby`/`label`/`alt` 等名称计算可用。
- **Windows/Linux 细节**：Windows 用 `GetDeviceCaps(LOGPIXELSX)/96` 读取系统 DPI 作为初始缩放；Linux 从 `Xft.dpi`（X11 资源管理器字符串）解析缩放，并尊重 `GDK_SCALE`/`QT_SCALE_FACTOR`/`PRISM_SCALE` 优先覆盖。

---

## 2. 渲染流水线

```
URL → HTTP(S) 抓取 → HTML 词法 + 树构建 → DOM
      ↓
   <style> / <link rel=stylesheet> + UA 样式表 → CSS 规则（来源顺序全局递增）
      ↓
   [可选] 自研 JS 引擎执行页面脚本，脚本可以改 DOM 与内联样式
      ↓
   选择器匹配 → 特异性排序 → 继承 → ComputedStyle 树
      ↓
   LayoutBox 树 → 布局：BFC / IFC / 表格(含合并单元格) / Flex(wrap+shrink) / Grid / 浮动 / 绝对定位
      ↓
   光栅化（按行分带，多线程）：背景 → 边框 → 字形(4×4 超采样) → 图片(PNG/JPEG/GIF/SVG/WebP) → opacity/transform 图层合成
      ↓
   行滤波（多线程）+ 自研 DEFLATE（多块并行，按位拼接）→ PNG 分块 → *.png
```

一次完整调用的代码骨架：

```rust
let doc = html::parse(&source);
let sheets = main_stylesheets(&doc, base_url);
let scripts = collect_scripts(&doc, base_url);
let mut it = js::Interp::new(&mut host);      // 自研 JS 引擎
it.run_script(&scripts[0]);
let styles = style::compute_tree(&doc, &sheets, vw, vh);
let mut root = LayoutBox::build(&doc, html_id, &styles, &images, None);
root.layout(0.0, 0.0, vw, &mut ctx);
layout::place_absolutes(&mut root, vw, vh, &mut ctx);
paint::paint_parallel(&root, &mut canvas, &mut fonts, 0.0, threads);
fs::write(path, png::encode_parallel(&canvas, threads))?;
```

`--click x,y` 时还会走一遍 `hit_path` → 事件冒泡 → 派发 `click` → 重新算样式和布局再重绘。

---

## 3. 用法

```
prism <网址 或 本地 HTML 路径> [选项]

  --out <文件>      输出 PNG 路径（默认 prism-shot.png）
  --width <px>      视口宽度（默认 1200）
  --height <px>     视口高度（默认 900）
  --scroll <px>     向下滚动多少像素后再截图
  --threads <n>     光栅化与编码线程数（默认取 CPU 核数）
  --stats           打印 DOM / 布局 / 脚本 / 耗时统计
  --dump-dom        打印序列化后的 DOM
  --dump-layout     打印盒树几何
  --text            打印纯文本（类似 lynx -dump，不含 <script>/<style>）
  --no-images       不下载图片
  --no-scripts      不执行页面脚本
  --click x,y       在 (x,y) 处模拟一次点击，然后按点击后的 DOM 重绘
  --gui / --window  开一个 X11 真窗口：标签页栏、历史栈、滚动条、鼠标点击
```

字体可用环境变量替换，方便换字库对比：`PRISM_FONT_SANS` / `PRISM_FONT_SERIF` / `PRISM_FONT_MONO` / `PRISM_FONT_CJK`（`RUMA_*` 保留为兼容别名）。调试开关：`PRISM_PAINT_DEBUG`（绘制分带）、`PRISM_CFF_DEBUG`（charstring）、`PRISM_LAYER_DEBUG`（图层包围盒）、`PRISM_FLEX_DEBUG`（flex 的 basis 与最终宽度）。

例子：

```bash
# 本地示例页（整页高度自己量）
./target/release/prism examples/showcase.html --width 900 --height 10989 --out out/showcase.png --stats

# 真实站点
./target/release/prism https://example.com --width 900 --height 600 --out out/example.png

# 只点一下按钮，看 DOM 变化
./target/release/prism examples/showcase.html --click 150,6000 --out out/after.png --stats

# 开窗口玩
./target/release/prism examples/showcase.html --width 900 --height 640 --gui
```

`--stats` 的输出示例（release，900×10989 的展示页，2 线程，2 核机器）：

```
Prism 1.0 / Onyx 引擎 —— 自研内核指标
DOM         : 413 元素 / 695 文本节点
样式表      : 2 张（外部 0 张 + UA 1 张）/ 158 条规则
盒子        : 273 个 / 行盒 255 行
文档高度    : 10989 px（视口 900×10989）
图片        : 5 张已解码
脚本        : 已执行 / 1 个监听 / 0 条日志 / 0 个错误
并行        : 2 线程分带绘制 / 多块压缩
耗时        : 样式 30.4ms / 布局 1.8ms / 绘制 244.7ms / 编码 416.1ms / 总计 768ms
```

---

## 4. 截图（全部由本引擎渲染）

| 文件 | 说明 |
| --- | --- |
| `docs/screenshots/showcase-top.png` | 流水线 + 自研模块清单 |
| `docs/screenshots/showcase-layout.png` | **表格（colspan/rowspan）、Flex（wrap/shrink）、Grid** |
| `docs/screenshots/showcase-effects.png` | **float 绕排、relative/absolute、opacity、rotate/scale、z-index** |
| `docs/screenshots/showcase-media.png` | **PNG / GIF / SVG / JPEG / WebP 五种图片** |
| `docs/screenshots/showcase-script.png` | **JS 引擎与点击交互** |
| `docs/screenshots/showcase-cjk.png` | CID-keyed CFF 中文字体 |
| `docs/screenshots/showcase-shell.png` | **窗口层：标签页栏、历史栈、滚动条（纯 CSS 示意 + 说明）** |
| `docs/screenshots/showcase-limits.png` | 仍然不做的部分（诚实清单） |
| `docs/screenshots/showcase-full.png` | 整页长图（缩略） |
| `docs/screenshots/prism-window.png` | `--gui` 开的真实 X11 窗口：标签栏 + 右侧滚动条 |
| `docs/screenshots/prism-click.png` | 窗口里用鼠标点了三下按钮，计数变 3、进度条变长 |
| `docs/screenshots/prism-tabs.png` | 窗口里 Ctrl+T 开出的三个标签页（第一个是活动标签） |
| `docs/screenshots/example-com.png` | example.com |

`examples/showcase.html` 是自举测试：页面里的名片图 `examples/assets/prism-card.png` 是 Prism 自己渲染、再用自研 PNG 编码器写出来的文件，随后被同一个引擎解码回页面里画出来；旁边的 `prism-motion.gif`（自研 GIF 解码，取首帧）、`prism-logo.svg`（自研 SVG 光栅化）和 `prism-photo.jpg`（自研 JPEG 解码）走的是另外三条解码路径。

---

## 5. 性能（release，900×10989 展示页，2 核机器）

| 线程 | 样式 | 布局 | 绘制 | PNG 编码 | 合计 |
| --- | --- | --- | --- | --- | --- |
| 1 | 1.5 ms | 1.2 ms | 313.2 ms | 581.3 ms | **1025 ms** |
| 2 | 2.1 ms | 1.3 ms | 232.4 ms | 292.1 ms | **648 ms** |

绘制的大头是字形光栅化（4×4 超采样，逐字形缓存），编码的大头是 DEFLATE 的 LZ77 匹配。两线程快 1.58 倍，因为这台机器只有 2 核，而且编码阶段的按位拼接是串行的。

本轮把 PNG 编码器换成了**动态 Huffman**（BTYPE=2）：统计频率建树、对码长表用 16/17/18 做 RLE、Kraft 不满时修正溢出，再和固定 Huffman 的实际代价比大小择优。900×10989 这一页 927 KB（长文本页压缩收益有限），在纯代码/纯文字页上收益更明显（实测 745 KB → 596 KB）。

并行是"真并行"而不是流水线错开：

- **绘制**：画布按行切成横带，每条带一个线程独立光栅化（`Painter` 带 `origin_y/origin_x`，只写自己的行），最后拼回整页。`--threads 1` 与 `--threads 2` 的输出**逐像素一致**（`ImageChops.difference(...).getbbox() is None`）。
- **编码**：行滤波按行分块并行；DEFLATE 把数据切成 n 段各自压成一个独立固定 Huffman 块，再**按位精确拼接**成一条合法 deflate 流（块之间不需要字节对齐），每段用自己的 LZ77 窗口，因此压缩率只略降几个字节。

---

## 6. 能力清单（诚实的版本）

**HTML / DOM**
隐式 `html/head/body`、隐式结束 `p/li/dt/dd/td/tr/option`、空元素、`script/style/title/textarea` 原始文本、字符实体（命名 + 十进制 + 十六进制）、`<script>` 文本保留给 JS 引擎但不进可见文本。

**CSS**
- 选择器：标签、`.class`、`#id`、`[attr]`、`:first-child`、`:last-child`、`:nth-child(n)`、`:root`、`:link`、**`:hover` / `:focus` / `:active`**（由窗口层的鼠标命中测试驱动），后代 / 子 / 相邻兄弟 / 通用兄弟组合符。
- 属性：`display`（block/inline/inline-block/none/table 系列/flex/grid）、`color`、`background(-color)`、`font` 简写、`font-size/weight/style/family`、`line-height`、`text-align`、`white-space`、`text-decoration`、`margin`/`padding`、`border` 一族、`width/height/min/max`、`border-radius`、`list-style-type`、`vertical-align`、`flex-*`（含 `wrap`、`shrink`）、`grid-template-columns/rows`、`grid-template-areas`、`grid-area`、`grid-column/row`、`repeat(auto-fill/auto-fit, …)`、`grid-gap/gap`、**`transition`**、**`border-collapse`**、`position`（relative/absolute/fixed）、`left/right/top/bottom`、`float`、`clear`、`z-index`、`opacity`、`transform`（translate/scale/rotate）、`@media (max-width/min-width)`、`vh/vw`、`light-dark()`。
- **CSS 变量**：`--x` 定义、`var(--x)` / `var(--x, 兜底)` 引用，继承沿 DOM 下传，替换深度上限 16 层。
- **`calc()`**：`+ - * /` 与括号的递归下降求值，混算 px / % / em / rem 时保留成 `CalcSum`，到布局阶段按所在盒的包含块宽度与字号再求值。
- 层叠：特异性排序、继承、`!important`、行内样式、来源顺序。

**布局**
- BFC + IFC、相邻外边距折叠、`margin:auto` 居中、`max-width` 收敛后居中、行内盒左右 margin、`text-align`、行尾空白裁剪、中英文混排与 CJK 逐字断行、`<pre>` 保留换行。
- **`inline-block` 是真正的原子行内盒**：作为 `RunKind::Atomic` 参与行盒排版，按 `vertical-align`（baseline/top/middle/bottom）落位，宽度按 shrink-to-fit 算，可以和文字同排、也能换行。
- **表格**：自动列宽、`width:100%` 等比放大、行高取最高格、`colspan` / `rowspan`（占位网格 + 跨列补差额 + 跨行补高）。**`border-collapse: collapse`** 用「每格只画右/下边、第一行补上边、第一列补左边」的方式消解相邻边框，不再叠成 2px 双线。
- **Flex**：`row/column`、`gap`、`flex-grow`、`flex-shrink`（按 `shrink × basis` 加权，`0` 表示不收缩，外边距计入基尺寸）、`flex-wrap`（按 basis+gap 切行、行内独立分配）、`justify-content`（start/center/end/space-between/space-around）、`align-items`（stretch/start/center/end）。
- **Grid**：**按格位放置**而不是「按顺序填格子」——每项先算起始行/列与跨度（`grid-template-areas` 命名 → 扫同名格取最小/最大行列；否则用 `grid-column/row` 的 `line` / `span`），显式项先占坑，剩下的按行优先找第一个空位。列宽 px / fr / auto 三轨道 + `repeat(auto-fill, 110px)`（保留空轨道）与 `repeat(auto-fit, minmax(min, 1fr))`（空轨道塌陷、释放的宽度连同 gap 一起重分）。跨列宽 = 各列宽之和 + 之间的实际间隙，`row_h` 由单行项定、跨行项不足则均摊补高，`align-items` 支持 stretch / center / end。
- **浮动**：`float:left/right`，浮动块进入父块的浮动列表，后续块的行盒逐行向浮动询问可用区间（`float_insets`），所以是真正的绕排而不是整体右移。
- **定位**：`position:relative`（占位不变、视觉偏移）、`absolute/fixed`（找最近的定位祖先的 padding box 作为包含块，`left/right` 与 `top/bottom` 冲突时先左后右、先上后下）。

**绘制**
- 背景、圆角、四边独立边框、抗锯齿文字、图片缩放、列表标记、下划线。
- `opacity < 1` 或带 `transform` 的盒子先画到离屏图层（纵向不裁横带，避免多线程出现"副本楔形"），再按逆矩阵双线性采样回贴、按 alpha 合成；子盒有非 0 `z-index` 时稳定排序。

**字体**
- TrueType `head/hhea/maxp/cmap(4,12)/hmtx/loca/glyf`（简单 + 复合字形）；**OpenType CFF**（Type1/2 charstring、subr/gsubr、flex 族、FontMatrix、FDArray/FDSelect 的 CID 字形）；TTC 按 face 索引取用。
- 二次/三次贝塞尔展平、非零环绕填充、4×4 超采样抗锯齿、合成粗体/斜体。
- 回退顺序 `无衬线 → CJK → 任意已加载字体`；中文默认 `Noto Sans CJK SC`，退 `wqy-zenhei`、`arphic`。
- 文本盒只继承可继承属性（背景/内边距/边框/定位不跟着走），否则父块底色会被逐行重刷、盖掉上一行的下半截。

**图片**
- PNG（全部颜色类型与位深、五种滤波、非隔行、**动态 Huffman** 解码路径）。
- JPEG：**基线与渐进式**都在（渐进式含 DC 首扫/细化、AC 首扫的 EOBRUN、AC 细化），Huffman、反 zigzag、8×8 IDCT、4:2:0/4:2:2/4:4:4/灰度、双线性色度上采样。渐进式与 jpegio 的系数逐块比对 1050 块全等，与 PIL 的像素 max 差 ≤ 5。
- **GIF**（87a/89a、全局/局部调色板、透明色索引、隔行重排、LZW 变长码、取首帧）。
- **SVG**：`rect/circle/ellipse/line/polyline/polygon/path`，M/L/H/V/C/S/Q/Z **与 `A` 弧**（弧转三次贝塞尔），`translate/scale/rotate/matrix`，`fill/stroke/stroke-width/fill-opacity/opacity`，**线性/径向渐变**（`linearGradient`/`radialGradient` + `stop` 取色），**`<text>`**（复用引擎自己的字形光栅器），**`clipPath`**（裁剪多边形 + 遮罩合成），`viewBox`，4× 纵向超采样 + 横向解析覆盖率、偶奇填充。
- **WebP 无损（VP8L）**：5 位前缀码、LZ77 反向引用（距离码 1..120 走近邻平面表）、颜色缓存、四种变换（predictor / cross-color / subtract-green / palette）、熵图里的多 Huffman 组。
- **CSS 伪元素**：`::before` / `::after` 会被物化成真实的 `<prism-before>` / `<prism-after>` 节点（含 `content: "…"` 与 `attr()`），之后走同一条排版与绘制流水线，盒树里不需要特判。
- **`@keyframes` 动画**：解析整组关键帧，渲染时按页面时间在相邻两帧之间插值（颜色按 rgba 通道、长度/数字按单位），支持 `animation` 简写、`duration`/`delay`/`iteration-count`/`timing-function`。
- **`@font-face`**：`src: url(...)` 会在加载期下载并注册成自定义字族（TrueType/OpenType 轮廓、WOFF1 自研重建 sfnt、WOFF2 解 Brotli 后重建 sfnt）。
- **`repeat(auto-fit, minmax(min, 1fr))`**：列数按容器宽度算，宽度够就多塞一列。
- 格式按魔数分派；**WebP 有损（VP8）** 走自研解码器（默认路径）：5 张真实照片 + 9 张合成图与 libwebp / ImageIO **逐像素一致**（`max diff = 0`），只有自研解码返回错误时才退回 macOS ImageIO 兜底。
- **WebP 动图（ANMF）**：解析 VP8X 画布与每帧的 `x/y/w/h/duration/flags`，逐帧解 VP8/VP8L 并按帧做 alpha 混合（blend）或直接覆盖（no_blend），支持 `dispose`（帧画完清回透明）；`AnimImage::frame_at(t)` 按累计时长取模循环取帧，paint 层 `draw_image` 在绘制图片时按页面时间（GUI 下 `Tab.loaded_at` 起算、离线用 `PRISM_ANIM_MS`）选当前帧；`tick()` 检测到页面含动图时每 33ms 标脏重绘（≈30fps）。
- 放大用最近邻，缩小按源像素足迹做面积平均（≤4×4 子采样、alpha 加权），缩略图里的文字不会被采样成噪点。

**脚本**
自研 JS 引擎：词法 → Pratt 语法分析 → AST → 树遍历求值。基础部分有 `var/let/const/function`（函数声明提升）、`if/while/do/for/switch/return/break/continue`、赋值与复合赋值、三元、逻辑/比较/算术、成员与下标访问、调用（`this` 绑定）、`++/--`、数组/对象字面量、`delete/void/typeof`。
- **`class` / 原型链**：`class A {}`、`extends`、`constructor`、实例方法、`static`、`super()` 与 `super.x`、`new`、`instanceof`、`in`；原型存在 `props["__proto__"]` 里，`get_prop` 沿链最多 32 层查找。
- **箭头函数**：`x => …` 与 `(a, b) => …`，表达式体自动包成 `return`。
- **`try/catch/finally` + `throw`**：异常走 `Err(String)` 通道，`finally` 两条路径都执行。
- **正则**：`/…/flags` 字面量 + 自写引擎（`[]` 区间与取反、`\d\w\s` 及大写、`{n,m}`、`* + ?`、非贪婪 `?`、`(?:`），匹配用「每步返回全部可能结束位置」的集合展开，**尊重贪心/非贪婪的遍历顺序**；暴露 `test/exec/source/flags`，字符串侧有 `match/search/replace/replaceAll/split`。
- **`Promise` / `async` / `await` / `fetch`**：`Promise.resolve/all`、`.then/.catch`；`await` 对已 resolve 的 Promise 直通；`fetch(url)` 走引擎自己的 HTTP 栈，返回带 `text()/json()/status/ok` 的响应对象（相对地址按页面 base 解析）。
- 内建 `console.log`、`alert`、`Math.*`、`parseInt/parseFloat`、`String/Number`、`JSON.parse/stringify`，以及 `document.querySelector(All)/getElementById`、`addEventListener`、`style`/`classList`/`textContent`/`innerHTML`/`getAttribute`/`setAttribute`。步数上限 2e7 防死循环。

**窗口**
`--gui` 用纯 Xlib FFI 开一个真窗口（没有 winit/gtk/sdl，只有 `#[link(name="X11")]` 和手写的 `XEvent` union）。窗口不是"把一张截图贴出去"，而是一个合成画布：页面位图贴到标签栏以下的区域，标签栏与滚动条由引擎自己的 `Painter` 画上去。
- **两行界面（图标按钮 + 快捷键）**：第一行标签栏，每个标签带 `×` 关闭按钮和 `＋` 新建按钮；第二行工具栏，左侧后退 / 前进 / 刷新 / 回顶部，中间地址栏，右侧保存页面 / 下载列表，全部是引擎自绘矢量图标，悬停高亮、不可用时变灰。快捷键同样保留：`Ctrl+T` 新建、`Ctrl+W` 关闭、`Ctrl+Tab` 轮转、`Ctrl+L` 地址栏、`Ctrl+S` 保存、`Ctrl+J` 下载面板；标题按像素估宽截断加省略号。
- **历史栈**：每标签一条（最多 64 条），`Alt+←` / `Backspace` 后退、`Alt+→` 前进，点页面里的 `<a href>` 也会入栈；后退/前进时恢复该页自己的滚动位置。
- **滚动条**：滑块高度按 `视口² / 文档高` 算（下限 26px），点轨道跳转，按住滑块可拖动（记抓取偏移，不跳），滚轮每次 90px，`PageUp/Down` 翻页、`j/k` 微调、`Home/End` 到头尾。
- **点击命中**：先 `hit_path` 找盒子，再找行盒里的文字 run（`Run.node`），所以行内 `<a>`、`<span>` 也能命中；命中链接就导航，命中提交控件或表单里的 `button/input` 就**提交表单**，否则走 JS 事件冒泡；右上角浮一条 4 秒的通知显示命中了什么。
- **表单提交**：`<form>` 后代控件（text / checkbox（含 `checked`）/ radio / textarea / select / submit button）按 `application/x-www-form-urlencoded` 编码（空格 → `+`，RFC3986），`method=get` 拼进查询串后导航，`method=post` 走 `net::post_form`（含 301/302/303/307/308 跟随，最多 5 跳），响应体落到临时文件再当页面加载。
- **下载列表**：`Ctrl+S` 保存当前页原始 HTML 到 `~/Downloads`（同时 push 一条记录，成功或失败都记）；`Ctrl+J` 开合下载面板，列出 名称 / 路径 / 状态，最多 14 条、超宽用省略号截断。
- **`:hover` 与 `transition`**：`MotionNotify` 在没拖动时做命中测试，路径变化就更新 `hovered` 节点集并重置过渡起点；渲染时用 `compute_tree_hover(hovered, t)` 先算一份无 hover 的基准样式，再算一份带 hover 的，对同时声明了 `transition` 的元素按 `min(1, t/时长)` 插值 **background / color / opacity / border-radius / 四边 border-color**（宽度不参与，不重算布局）；缓动认 `linear / ease / ease-in / ease-out / ease-in-out / cubic-bezier(a,b,c,d)`（三次贝塞尔用牛顿迭代解 x(s)=t，8 步收敛）；主循环在过渡未结束时按 30ms 节流补帧。

**Canvas 2D 与本地存储**
- `<canvas width height>` 走 `Kind::Image` 的同一条绘制路径：脚本拿到的 2D 上下文有一块自己的 RGBA 缓冲（透明底，符合规范），`fillRect` / `clearRect` / `beginPath` / `moveTo` / `lineTo` / `rect` / `arc` / `closePath` / `fill` / `stroke` / `fillText` / `measureText` / `drawImage`（canvas 或图片）与 `fillStyle` / `strokeStyle` / `lineWidth` / `font` 都实现了；`fill` 是扫描线 even-odd，`stroke` 把每段扩成四边形再填充（圆点接头），所以折线不会断。渐变 `createLinearGradient` / `createRadialGradient` + `addColorStop`、`clip()`（路径裁剪，扫描线按裁剪区间截断）、`save` / `restore`、`translate` / `scale` / `rotate` / `transform` / `setTransform` / `resetTransform` 均已支持。脚本跑完把位图交给布局层，canvas 元素就按属性宽高贴成图片，缩放/合成与普通图片一致。
- `localStorage`：`getItem / setItem / removeItem / clear`，内存镜像在脚本开始时从 `~/.prism-storage.json` 读、写入即落盘（键排序输出，值按 JSON 转义）。
- `requestAnimationFrame`：回调入队，脚本主体跑完后按注册顺序执行一次（最多 8 个防自递归）。没有真 vsync，但做首帧初始化够用。

**安装包（引擎自己打包自己）**
`src/pkg.rs` 里从零实现了五种归档格式，不调用 `dpkg-deb` / `xar` / `tar` / `cpio`：
- `gzip`（RFC1952）：10 字节头 + raw deflate + CRC32 + ISIZE；
- `tar`（ustar）：512 字节头 + 校验和，长路径走 `prefix` 字段；
- `ar`（`.deb` 外层）：`!<arch>\n` + 60 字节成员头；
- `cpio` odc（`070707`）：macOS `Payload` 的格式，外加一个解析器做往返自检；
- `xar`（macOS `.pkg` 外层）：28 字节头 + zlib(TOC) + heap，TOC 每个文件带 `archived`/`extracted` 双 sha1（`sha1` 也是自己写的）。
- 三条命令：`--make-deb`（真能被 `dpkg-deb -I/-c` 读懂、能 `dpkg -i` 装上）、`--make-pkg`（`xar` 结构完整、`--inspect-pkg` 能逐层读回 Distribution/PackageInfo/Payload 与里面的 cpio 条目）、`--make-tar`（含 `install.sh` / `.desktop` / 128×128 图标，图标也是引擎的 PNG 编码器画出来的）。
- 正式下载全部是单文件安装包：`Prism-1.0.pkg`（macOS 通用）、`prism_1.0_amd64.deb` / `prism_1.0_arm64.deb`（Linux）、`Prism-1.0-windows-x86_64-setup.exe` / `Prism-1.0-windows-arm64-setup.exe`（Windows）。Windows 安装程序是自带 `prism.exe` 载荷的 Win32 单文件安装包，源码在 `installer/windows/`。
- **`.pkg` 缺 `Bom` 文件**：macOS 的 `Installer.app` 会读 Apple 私有的二进制索引 `Bom`，这里不生成（格式没有公开规范，只能在 macOS 上用 `bomutils` 之类补）。所以这个 `.pkg` 目前适合 `xar -tf` / `pkgutil --expand` 检查结构，**真机双击安装还差一个 BOM 生成器**——这条写在「没做的」里，不装作能装。

**没做的（会降级，不会崩）**
- CSS：`mask-image` 只支持线性/径向渐变；`backdrop-filter` 仅支持内置滤镜函数（P13 起已按 `border-radius` 圆角裁剪）；`subgrid` 只做列方向；多列布局支持 `column-span: all`，但只整块换栏、不拆块（`break-inside: auto` 实际等价于 avoid）；媒体查询已支持宽高、`orientation` 与常见 `prefers-*`/指针特性（`prefers-color-scheme` 固定返回 light），但未覆盖所有特性；`background` 渐变只支持最简的线性/径向；多列只按顶层块分栏，不把单个块（或文本行）劈到下一栏，也没有 `break-inside`。
  - `filter` 支持 `brightness() / contrast() / saturate() / grayscale() / sepia() / invert() / opacity() / hue-rotate() / blur() / drop-shadow()`（可串联，走离屏图层：色彩按 CSS Filter Effects 矩阵逐像素算，`blur` 是可分离盒式模糊，`drop-shadow` 用图层 alpha 平移+染色+模糊后垫在内容下面；不支持 `url()` 引用 SVG 滤镜）。
  - 3D：`transform` 支持 `translateZ/translate3d/scaleZ/scale3d/rotateX/rotateY/rotateZ/rotate3d/perspective/matrix3d`，以及 `perspective` 属性（沿祖先链传给 3D 子元素）；z=0 平面合成 3×3 齐次矩阵后逐像素求逆投影采样。
- 布局：没有 `grid` 的 `subgrid`。（`flex order`、`grid` 的 `min-content`/`max-content` 轨道、`table-layout: fixed` 已支持。）
- 图片：Linux/Windows 未内置 AVIF / HEIF / JPEG XL 解码器（macOS 走系统 ImageIO；Linux/Windows 可借助系统 ffmpeg/ffprobe 兜底，未安装 ffmpeg 时仍不支持）；WebP 动图已支持；JPEG 不支持 CMYK / 12 位精度；SVG 没有滤镜与 `mask`。
- 字体：WOFF1/WOFF2 支持 TrueType 与 CFF/CFF2 轮廓，也支持 OpenType 可变字体（`fvar`/`avar`/`gvar`/`HVAR` 与 CFF2 `blend`），由数值 `font-weight` 驱动；尚未解释的变体度量（如 `HVAR`/`MVAR`/`OS/2` 的字形侧边距或光学尺寸）以及轴归一化之外的命名实例。
- Shadow DOM：已做自定义元素、attachShadow/shadowRoot、template.content、宿主/容器级 CSS 作用域、`<slot>` 投影（物理搬移近似，`{flatten:true}` 不展平嵌套槽）与 `::part`/`::slotted`；声明式 Shadow DOM（`<template shadowrootmode>`）已在 P13 实现；`MutationObserver` 覆盖常见变更路径，不是所有属性/字符数据角落用例。
- SPA：已实现 `history.scrollRestoration` 与基础 Navigation API（entries/currentEntry/navigate/back/forward）；未实现预取、`navigate` 事件拦截与服务端路由渲染。
- 合成：光栅化与合成仍是 CPU/软件路线，P2 的合成器是页面位图缓存 + chrome-only 局部重绘，不是 Metal/Vulkan/OpenGL 硬件 GPU 光栅化。
- 音视频：`<video>` 对 AVI（Motion-JPEG）和裸 MJPEG 用内置解码器（`vidnative.rs`，不依赖外部工具）；其它编码（H.264/HEVC/VP9/AV1）仍依赖外部 `ffmpeg`/`ffprobe`（没有内置解码器；未安装 ffmpeg 时回退 poster/占位 + 控制条；无硬件解码、字幕、全屏）；音频播放依赖系统已有播放器，找不到播放器时正确推进时间线但静音，MP3/AAC 等格式支持取决于系统播放器。
- 扩展：MV3/MV2 manifest 的 `content_scripts`（`matches`、`exclude_matches`、`run_at`、多条 `js`/`css`）、旧式平铺 manifest、后台页/service worker 线程、`runtime` 消息（`sendMessage`/`onMessage`/`onInstalled`）、落盘的 `storage.local/sync/session`、`tabs.query/get`、`action` 徽标/标题/popup 状态、`permissions` 与 `i18n`，并按声明权限放行（具体范围见上面 P8 条目）。仍缺：`runtime.connect` 端口、`tabs.sendMessage` 到内容脚本、跨上下文 `storage.onChanged`、`scripting`/`webRequest`/`webNavigation`/`alarms`/`notifications`、声明式内容拦截、popup 页面渲染/`web_accessible_resources`、Chrome 商店打包。
- 无障碍：已有 ARIA 树/角色/名称/值、JSON 导出、可见面板和基础 Tab/Enter 键盘导航；Linux AT-SPI 桥完整（Accessible/Action/Text 选区与光标/EditableText/Component + 变更事件信号，D-Bus 实测通过）；macOS VoiceOver（NSAccessibility）桥已实现并自测（角色/名称/值/Frame/子元素/AXPress/写值/通知；未在真正开启 VoiceOver 下端到端人工验证，textarea 暂映射为 AXTextField）；Windows Narrator（UIA）桥已实现（IRawElementProviderSimple/Fragment/FragmentRoot + Invoke/Toggle/Value/SelectionItem，`WM_GETOBJECT`→`UiaReturnRawElementProvider`），只交叉编译、未在真实 Windows 上运行，未实现 ITextProvider。
- 更新：检查更新与自安装更新均已实现（`--check-update`、`--update`，菜单「检查更新」「安装更新」）；自更新会替换当前正在运行的可执行文件，需要对该文件有写权限，否则请用管理员权限或手动安装下载的安装包（Windows 通过安装包 `/S` 静默安装）；private 仓库需设置 `PRISM_UPDATE_TOKEN`。
- 真机验证：Linux `.deb` 在构建环境内解包/启动校验；Windows 安装包只做交叉编译，未在真实 Windows x64/arm64 机器上安装运行验证。
- DPI：Windows 初始缩放与 Linux `Xft.dpi`/工具包环境变量已接入，尚未实现逐显示器热插拔/实时 DPI 变更。
- JS：WebSocket/EventSource 与 Timer 由帧循环轮询；Web Worker 已支持独立线程与 postMessage/onmessage（无 importScripts、结构化克隆与嵌套 Worker）；ES Modules 已实现（按值快照绑定，无裸模块名/import map/顶层 await）；TLS 连接会在 ALPN 协商出 `h2` 时自动使用自研 HTTP/2 客户端（每请求一条连接，不做多路复用与服务器推送）；服务器通告 `alt-svc: h3`（或 `PRISM_HTTP3=1` 强制）时优先走自研 HTTP/3（QUIC v1，TLS 1.3 由 rustls 完成），任何失败自动回退 TCP 的 HTTP/2/HTTP/1.1（每请求一条 QUIC 连接，不支持 0-RTT、连接迁移，QPACK 动态表关闭）；Service Worker 目前只拦截页面 `fetch()`（不派发 install/activate 事件，不支持 navigation preload、后台同步/推送与 `clients` 枚举，worker 线程活到进程退出或作用域被重新注册为止）；WebGL 1.0 是软件子集实现（见 P7 条目），速度慢；`async` 是「同步执行 + Promise 包装」，不是真事件循环；`Proxy` 只实现了 `get` / `set` 两个陷阱（没有 `apply`/`construct`/`has`/`ownKeys`），`Map` / `Set` / `Symbol` 已支持，正则捕获组与事件捕获/冒泡已支持。
- Canvas：2D 已有矩形/路径/描边/圆弧/渐变/裁剪/变换/save-restore/drawImage/fillText；WebGL 只有上面 P7 的软件 1.0 子集，没有硬件加速。
- **`.pkg` 的 `Bom` 索引**：`Installer.app` 需要它，Linux 侧生成不了；在 macOS 上用 `mkbom` 对定版二进制生成后 `--make-pkg <out.pkg> --bom <bom>` 即可打出能双击装的 flat package（不带 `--bom` 的包只能被 `xar`/`pkgutil` 展开）。
- 压缩只支持 gzip/deflate（不支持 brotli）。

---

## 7. 目录结构

```
src/
  main.rs      CLI、流水线编排、统计输出、JS 宿主桥（DocHost）
  url.rs       URL 解析与相对解析
  net.rs       HTTP/1.1 + TLS + 重定向 + 系统 CA
  html.rs      词法状态机 + 树构建
  dom.rs       arena DOM
  css.rs       规则 / 选择器 / 特异性 / 单位与颜色解析
  style.rs     UA 样式表、层叠、继承、声明应用
  layout.rs    LayoutBox 树、BFC/IFC、表格、Flex、Grid、浮动、绝对定位
  font.rs      TrueType 解析、字形光栅化、字体槽位与回退
  cff.rs       CFF/OpenType：INDEX/DICT、Type2 charstring、CID
  paint.rs     光栅合成、文字/图片/边框、图层合成、分带多线程
  png.rs       PNG 编解码（模 256 反滤波）、并行编码
  jpeg.rs      JPEG 解码（基线 + 渐进式）
  gif.rs       GIF 解码（LZW + 调色板 + 透明色）
  svg.rs       SVG 解析与光栅化（含渐变/<text>/clipPath/弧）
  canvas.rs    Canvas 2D 位图与扫描线填充/描边
  pkg.rs       分发打包：gzip / tar / ar(.deb) / cpio / xar(.pkg) / sha1
  webp.rs      WebP 解容器 + VP8L 无损解码
  vp8.rs       WebP 有损解码（VP8 关键帧，正式路径）
  vp8_tables.rs  VP8 的系数/模式概率表
  js.rs        迷你 JS 引擎 + JsHost 接口
  window.rs    X11 窗口、标签页、历史栈、滚动条、合成画布
examples/      自举测试页（showcase.html、card.html、assets/）
docs/          架构文档与截图
```

实现细节见 [`docs/ARCHITECTURE.md`](docs/ARCHITECTURE.md)。

## 本轮增量（剩余边界再补：3D/perspective、多列、fixed 表格、grid 轨道、Proxy）

- **3D transform + `perspective`**：`style.rs` 新增 `Mat4`（4×4 行主序矩阵）与 `Transform2D.m3`；`parse_transform` 识别 `translateZ/translate3d/scaleZ/scale3d/rotateX/rotateY/rotateZ/rotate3d/perspective/matrix3d` 后把整串函数合成为 4×4 矩阵（`rotate3d` 用 Rodrigues 公式），2D 仍走原快路径；`perspective` 属性解析成 `Option<f32>`，`Painter.persp` 沿祖先链下传。合成时 `Transform2D::homography(persp)` 取 z=0 平面的 3×3 投影矩阵，`paint.rs` 用 `invert_homography` 求逆并逐像素投影采样（等价于透视除法），离屏 `pad` 对 3D 自动放大。
- **多列布局**：`column-count` / `columns` / `column-gap`（复用 gap 字段）；`layout_multicol` 把顶层块/匿名行内块按栏宽量高，再贪心分栏、`shift_box` 摆位（不进单个块内部拆行）。
- **`table-layout: fixed`**：列宽只看首行单列单元格的 `width`，其余列平分剩余宽度，不按内容撑开；auto 宽度时表格不再收缩到自然宽。
- **grid `min-content` / `max-content` 轨道**：`Track::{MinContent, MaxContent}` + 新增 `min_content_width()`（文本取最长不可断词宽，块取子项最大，flex 累加），按内容测出每列宽度。
- **`filter: drop-shadow(dx dy blur color)`**：离屏图层 alpha 平移 + 染色 + 盒式模糊后 source-over 垫在内容下方，`pad` 自动加上偏移与模糊半径。
- **JS `Proxy`**：`new Proxy(target, handler)`，`get` / `set` 陷阱（调用时 `this` 指向 handler，返回后继续走原语义或透传 target）；`ObjKind::Proxy` 参与 `get_prop` / `set_prop`；为 `Value` 补了 `PartialEq`（对象按指针、字符串按内容）。
- **验证**：`cargo test --release` **99 passed / 0 failed**（新增 `layout::tests::table_layout_fixed`、`layout::tests::multicol_two_columns`、`style::tests::transform3d_and_drop_shadow_parse`、`js::tests::proxy_get_and_set_traps`）；离线渲染像素断言：fixed 表格列边界正确（0..40 红 / 40..200 蓝）、多列两栏 x=0..50 与 60..110、`perspective:200px` 下 `rotateY(60deg)` 的绿块呈左高右低的梯形（中段宽约 52px）、`drop-shadow(10px 10px 0 red)` 在偏移区出现纯红影子、黑块本身不受影响。

## 本轮增量（功能边界补齐：WebP 动图 + CSS filter + flex order）

- **WebP 动图（ANMF 多帧）**：`webp.rs` 新增 `AnimImage`（帧位图 + 每帧时长 + 总时长，`frame_at(t)` 循环取帧）与 `decode_animated()`：读 VP8X 动画标志/画布尺寸，逐帧解子块（VP8/VP8L + ALPH），按 flags 做 alpha 混合或覆盖、`dispose` 清帧矩形为透明，最后把每帧压成整幅快照。全局 `ANIMS` 表按首帧位图指针登记（`Arc<AnimImage>` 放静态表），paint 层 `draw_image` 自动取当前动画帧；GUI 的 `session::tick()` 检测 `has_anim` 后每 33ms 重绘，按 `Tab.loaded_at` 计算时间；离线渲染用 `PRISM_ANIM_MS` 指定时刻。
- **CSS `filter`**：`style.rs` 新增 `FilterOp` 与 `parse_filter()`，支持 brightness/contrast/saturate/grayscale/sepia/invert/opacity/hue-rotate/blur（百分比、deg/rad/turn、px），`paint.rs` 对 `opacity/transform/filter` 元素走离屏图层并在合成前 `apply_filter_ops`：逐像素色彩矩阵 + 可分离盒式模糊（滑动窗口 O(w·h)），`pad` 自动加模糊半径避免裁边。
- **flex `order`**：`layout_flex` 收集完 items 后若有非 0 `order` 则 `sort_by_key` 稳定排序。
- **验证**：`cargo test --release` **94 passed / 0 failed**（新增 `webp::tests::animated_webp_frames` 与 `style::tests::filter_ops_parse_and_apply`）；离线渲染断言：3 帧动画在 t=0/250/550 的像素与偏移、dispose 透明清空均正确；`grayscale(1)` 红→(54,54,54)、`invert(1)` 红→(0,255,255)、`brightness(50%)` 红→(128,0,0)、`filter:blur(6px)` 边缘呈 0→18→55→91→128→164→201→237 渐变、flex order 左右颜色互换均通过。

## 本轮增量（VP8 收口：自研解码器默认启用）

- **VP8 有损解码彻底对齐**：一口气修掉 5 个 bug——skip 宏块的 Y2 nz 上下文（跳过的 i4x4 宏块不该把 `nz_dc` 清零）、UV AC 反量化多乘了 1.45、行末整块拷贝把上一行的环路滤波冲掉、色度上采样从最近邻改成 libwebp 同款 fancy 双线性。导出的 Y/U/V 与 libwebp **逐字节一致**，最终 RGB 与 ImageIO **逐像素一致（max diff = 0）**。
- **默认路径切换**：`decode_vp8` 不再需要 `PRISM_VP8=1`，自研解码器就是正式路径；只有自研返回错误时才退回 macOS ImageIO 兜底（`PRISM_VP8_SYS=1` 可强制系统解码做对照，`PRISM_VP8_MAE=1` 打印与系统解码的逐宏块误差）。
- **实测**：5 张真实照片（gstatic gallery 1–5，550×368 ~ 1280×720）+ 9 张合成图（奇数尺寸、1×1、2×2、400×1、简单/强滤波、多 token 分区）全部 `[mae] 平均 0.00，最差 0.0`。
- **回归测试**：新增 `vp8_fixtures_exact`（5 张样本的 RGBA 校验和，跨平台）与 `vp8_fixtures_match_imageio`（macOS 上与系统解码逐像素比），`cargo test --release` 从 91 个变 **93 passed / 0 failed**。

## 1.0 崩溃修复（macOS 窗口 hover 时堆损坏）

- **现象**：macOS 双击 `Prism.app` 后窗口还没显示就报 "Prism quit unexpectedly"，崩溃栈在
  `Session::render → render_page_full → compute_tree_hover → style::compute`，
  系统报 `EXC_BREAKPOINT / SIGTRAP`，ASI 为 libmalloc 的 `memory corruption of free block`。
- **根因**：分带多线程绘制把 `LayoutBox` 只读共享给多个线程（`unsafe impl Send/Sync RO`），
  但绘制列表项 marker 时会 `(*b.style).clone()`，而 `ComputedStyle::vars` 当时是 `Rc<HashMap>`——
  多线程同时 clone/drop 同一个 `Rc` 会把非原子引用计数写坏，导致重复释放 / 悬空引用。
  堆在首帧绘制时被写坏，下一帧 hover 做样式计算、第一次 `malloc` 时才被 libmalloc 检测到。
  另外行盒里的 `inline-block` 用 `Rc<RefCell<LayoutBox>>` 保存，多线程同时 `borrow()` 也在改
  非原子借用计数（同样是数据竞争）。
- **修复**：
  - `ComputedStyle::vars` 改为 `Arc<HashMap<..>>`，跨线程克隆/释放走原子引用计数；
  - 绘制线程访问 `inline-block` 时不再调 `RefCell::borrow()`，直接按只读引用解引用（布局已结束，
    不存在 `RefMut`）；
  - 新增 4 个回归测试：`rc_stress_many_markers`（80 个列表项 × 多线程，旧 `Rc` 版会稳定复现
    SIGTRAP，`Arc` 版通过）、`gui_session_hover_start_page_stable`（模拟 Retina 2× 会话
    hover 横扫起始页）、`hover_parallel_paint_stable_with_list_markers`（多线程与单线程逐像素一致）、
    `hover_every_start_page_node`（对起始页每个元素逐一 hover）；
  - macOS 窗口层加调试钩子 `PRISM_GUI_SWEEP=<n>`：向事件队列投递 n 个合成 `mouseMoved` 事件，
    可在没有辅助功能权限的环境里端到端复现真实 hover 重绘路径。
- **实测**：`cargo test --release` **103 passed / 0 failed**；`PRISM_GUI_SWEEP=1500` 连续
  1500 次合成鼠标移动 + hover 重绘，退出码 0、无新崩溃报告。

## 1.0 无响应修复（macOS 窗口没上屏 + Application Not Responding）

- **现象**：用新 pkg 覆盖安装后打开 Prism，Dock / 强制退出里显示 "Application Not Responding"，
  屏幕上没有浏览器窗口。
- **定位**：
  - `CGWindowListCopyWindowInfo` 显示 Prism 的 `NSWindow` 在 WindowServer 里 **bounds 0×0、不在屏上**
    （但 AppKit 侧 `frame=(120,90,1200,780)`、`isVisible=true`）；
  - 最小对照实验：Swift 用 `NSApp.run()` 创建同参数 `NSWindow`，窗口 `onscreen=1`、bounds 600×432；
    Rust 用同样 FFI 参数却手动 `nextEventMatchingMask` 自旋、从不 `sendEvent:`，窗口同样 0×0；
  - 根因：窗口层自己写的事件循环绕开了 `-[NSApplication run]`，把队列里的系统事件
    （`NSAppKitDefined` 等）取走后直接丢掉，窗口没有真正提交给 WindowServer，
    AppKit 的激活 / 菜单 / 关闭事件也无人处理，系统因此判为无响应。
- **修复**：
  - 事件循环改为标准 `-[NSApp run]`；渲染心跳用 `NSTimer` 每 8ms（挂 `kCFRunLoopCommonModes`）回调
    `view_tick`：灌输入 → 查询窗口状态/尺寸/缩放 → `Session::tick/render` → CGImage 贴 `layer.contents`；
  - 运行期创建的 `PrismView` 新增 `mouseDown:` / `mouseUp:` / `mouseDragged:` / `mouseMoved:` /
    `scrollWheel:` / `tick:`，鼠标与滚轮经输入队列入 Session；窗口打开 `acceptsMouseMovedEvents`；
  - `keyDown:` 补齐组合键：带 Cmd/Ctrl/Alt 时不再交给输入法，按 `keyCode` /
    `charactersIgnoringModifiers` 转成带修饰位的 `Key`（Cmd+L、Cmd+T、Cmd+←、Cmd+Q 等可用）；
    普通按键仍走 `interpretKeyEvents:` → `insertText:` / `doCommandBySelector:`；
  - `PRISM_GUI_SWEEP=<n>` 改为首帧之后每拍投递一个合成 `mouseMoved`，端到端走
    AppKit 派发 → `mouseMoved:` → `:hover` 重绘；`PRISM_IME_KEYTEST` 支持 `cmd-l` / `cmd-t` /
    `cmd-w` / `cmd-q` / `down` / `up` / `enter` / `tab` 等演练名。
- **实测**：
  - 启动后 `CGWindowList`：Prism 窗口 `onscreen=1`、bounds **1200×780 @ (120,30)**，与 AppKit frame 一致；
  - `PRISM_GUI_SWEEP=120` + 2.2s 自动退出：26 次 `mouseMoved`、渲染 **25 帧**（hover 重绘正常），退出码 0；
    6 秒连续 hover 压力运行退出码 0，无新崩溃报告；
  - `PRISM_IME_KEYTEST=a`：`keyDown → interpretKeyEvents → insertText → 入队 Text "a"`；
    `PRISM_IME_KEYTEST=cmd-l`：`组合键 keyCode=37 ctrl=true → 入队 Key Char('l') ctrl=true`（地址栏聚焦）；
  - `cargo test --release` **103 passed / 0 failed**。

## 本轮增量（1.0 收口）

- **Canvas `fillText` / `measureText` / `save` / `restore`**：走引擎自带字体光栅（含 CJK），
  `measureText` 返回真实字宽；`save/restore` 保存 `fillStyle/strokeStyle/lineWidth/font`。
- **CSS 动画补齐**：`animation-direction`（normal/reverse/alternate/alternate-reverse）、
  `animation-fill-mode`（none/forwards/backwards/both）、`steps(n)` 均已解析并参与关键帧进度计算。
- **关键帧插值修复**：`transform` 这类函数式值（`translateX(20px)`）此前无法插值、只在首末帧跳变，
  现在按括号内数值线性插值；离屏图层留白按平移量放大，大位移不再被裁掉。
- **`position: sticky`**：在滚动容器内按 `top` 吸附，并受父容器下边界约束；
  绘制阶段把 sticky 盒子排在普通流之后（吸附后会压在后续兄弟之上，和浏览器一致）。
- **macOS `.pkg` 完整打通**：`--make-pkg` 现在产出的是 macOS 真正能装的 flat package。
  - Payload 内部格式为 **odc（070707）cpio + gzip**，与 `pkgbuild` 的产物逐字节同构：
    76 字节全八进制头、名字含 NUL 且按偶数长度补齐、数据后不补齐、整包补到 512 边界。
  - 条目必须带文件类型位（目录 `040000` / 普通文件 `100000`）并先列 `.`、`./usr` 等目录条目，
    否则 `pkgutil` 报 `cpio read error: bad file format`。
  - xar 里 `prism.pkg` 是目录条目，`Bom/PackageInfo/Payload` 为其子条目（相对名）；
    所有条目原样存放，**不要再套一层 gzip**；heap 前 20 字节是压缩后 TOC 的 sha1。
  - `Bom` 由 macOS 的 `/usr/bin/mkbom` 针对**定版二进制**生成（BOM 里的文件大小必须与 payload 一致），
    构建顺序：定版代码 → 重编译 → 上传二进制到 Mac → `mkbom` → 把 BOM 传回 → `--make-pkg ... --bom`。
  - **实测**：`installer -pkg Prism-1.0.pkg -target /` 在 macOS 上返回
    `The install was successful.`，装出的 `/usr/local/bin/prism` 与构建产物 sha256 完全一致，
    `pkgutil --files com.onyx.prism` 收据正确（测试后已卸载清理）。

## 1.0 · macOS（Darwin）移植：真的能开窗户

同一份引擎代码，新增两个平台分支，`window.rs` 那 1198 行 X11 绑定不再是唯一出路：

| 层 | Linux | macOS |
| --- | --- | --- |
| 交互逻辑 | `src/session.rs`（共用：标签页、历史栈、地址栏、滚动、命中测试、JS 事件派发、逐帧合成） | 同左 |
| 窗口后端 | `src/window.rs`（libX11 薄 FFI，XImage + XPutImage） | `src/window_mac.rs`（AppKit + CoreGraphics 薄 FFI，CALayer.contents） |
| 字体 | DejaVu / Liberation / Noto CJK | Arial / Times New Roman / Courier New / 冬青黑体简体（`/System/Library/Fonts`） |
| 分发 | deb / tar.gz / 自写 xar+pkg | `--make-app` 出 `Prism.app`，`pkgbuild` 出装到 `/Applications` 的 pkg |

关键设计：**平台无关的 `Session` + 抽象事件 `Ev`**。后端只做三件事——开窗、把系统事件翻译成
`Ev`（`Expose / Resize / Wheel / MouseDown / MouseUp / MouseMove / Key / Quit`）、把 `Bitmap` 贴上去。
移植到第三个平台只需要再写 ~300 行后端，浏览器行为零改动。

macOS 侧的实测（MacBook Air，arm64，macOS 27.3.1，Xcode 27.3）：

```bash
cargo build --release            # 44s，0 error
cargo test  --release            # 71 passed / 0 failed
./target/release/prism examples/showcase.html --width 900 --height 900 --out /tmp/p1.png
PRISM_SELFTEST=1 ./target/release/prism /tmp/uit/a.html --width 800 --height 600
# [selftest] wheel/hover/click/back/newtab/closetab/typing/keyscroll 全部通过
./target/release/prism --make-app /tmp/Prism.app     # 生成 .app
codesign --force --deep --sign - /tmp/Prism.app      # ad-hoc 签名
```

窗口后端实现要点（踩过的坑）：

1. `objc_msgSend` 必须逐个 `#[link_name = "objc_msgSend"]` 声明成不同签名的函数类型，
   否则链接期会去找 `msg0` 这种自造符号；arm64 上靠调用点决定寄存器布局。
2. `NSEvent.keyCode` 是 **unsigned short**，按 8 字节读会拿到高 32 位垃圾，随机映射成 Backspace → 页面莫名后退。
3. 不走 `[NSApp run]`，自己 `nextEventMatchingMask:untilDate:inMode:dequeue:` 配 8ms 节拍，
   渲染循环和事件循环就能合在一个线程里；标题栏上的点击交给 `[NSApp sendEvent:]`，窗口照样能拖能缩放。
4. 贴图用 `CFData → CGDataProvider → CGImage → CALayer.contents`，比自建 `NSView` 子类省掉一整套 ObjC 运行时把戏。
5. 没有命令行参数（Finder 双击）时打开内置起始页，地址栏显示 `prism://start`，
   并把「已加载字体」列出来，方便一眼看出字体没掉。

已知边界：中文输入法已接（运行期造 `NSView` 子类实现 `NSTextInputClient`，地址栏拼音组字/上屏实测过）；
Retina 跟窗口的 `backingScaleFactor` 走 2x 光栅（`PRISM_SCALE=2` 可强制）；
磁盘镜像 pkg / app 只有 ad-hoc 签名（本机 0 张 Apple 开发者证书，真 Developer ID 签名与公证做不到），首次打开要右键「打开」或 `xattr -d com.apple.quarantine`。

## 许可证

Onyx 采用双许可证，任选其一即可：

- **BSD 2-Clause License**：见 `LICENSE-BSD-2-Clause`
- **GNU Lesser General Public License v2.1**：见 `COPYING.LESSER`（配合 `COPYING` 中的 GNU GPL v2 使用）

SPDX 表达式：`BSD-2-Clause OR LGPL-2.1-only`
