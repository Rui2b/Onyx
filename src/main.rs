//! Prism Browser —— 基于 Onyx 引擎的纯 Rust 自研浏览器（渲染内核 + 网络层 + 字体光栅）。
//!
//! 流水线：抓取 → HTML 解析 → CSS 层叠 → 布局 → 绘制 → PNG

mod canvas;
mod css;
mod deflate;
mod dom;
mod font;
mod gif;
mod js;
mod html;
mod jpeg;
mod cff;
mod layout;
mod net;
mod paint;
mod pkg;
mod png;
mod style;
mod svg;
mod session;
mod url;
mod vp8;
mod webp;
#[cfg(target_os = "linux")]
mod window;
/// macOS 上把系统解不了的格式交给 ImageIO（WebP 有损等）
#[cfg(target_os = "macos")]
mod imageio;
#[cfg(target_os = "macos")]
mod window_mac;

use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::rc::Rc;
use std::time::Instant;

use crate::css::Stylesheet;
use crate::dom::{Doc, NodeId};
use crate::png::Bitmap;
use crate::url::Url;

#[derive(Clone)]
struct Opts {
    width: f32,
    height: f32,
    out: String,
    scroll: f32,
    dump_dom: bool,
    dump_layout: bool,
    stats: bool,
    text: bool,
    images: bool,
    threads: usize,
    /// 渲染完成后在该点模拟一次点击（会重新跑样式/布局/绘制）
    click: Option<(f32, f32)>,
    base_url: Option<Url>,
    base_dir: Option<PathBuf>,
    /// 执行页面脚本
    scripts: bool,
    /// 开真实窗口（X11）而不是只存图
    gui: bool,
    /// 设备像素比：1.0 普通屏，2.0 Retina（位图按 device px 出）
    scale: f32,
}

fn usage() {
    eprintln!(
        "Prism 1.0 —— Onyx 引擎（纯 Rust 自研）\n\
         用法: prism <网址或本地HTML> [选项]\n\
         \n\
         选项:\n  \
         --out <文件.png>   输出图片（默认 prism-shot.png）\n  \
         --width <px>       视口宽（默认 1200）\n  \
         --height <px>      视口高（默认 900）\n  \
         --scroll <px>      渲染时纵向滚动偏移\n  \
         --stats            打印引擎指标\n  \
         --dump-dom         打印解析后的 DOM\n  \
         --dump-layout      打印盒子树\n  \
         --text             打印页面纯文本\n  \
         --no-images        不加载图片\n  \
         --threads <n>      光栅化/编码线程数（默认自动取 CPU 核数）\n  \
         --click <x,y>      渲染后在该坐标点一次鼠标左键，再重新渲染\n  \
         --no-scripts       不执行页面 JavaScript\n  \
         --gui              开一个真实窗口显示（需 X11），可点击交互\n\
         \n\
         分发（引擎自己打包自己，不借助 dpkg-deb / xar / tar）:\n  \
         --make-deb <out.deb>     生成 Debian 安装包\n  \
         --make-pkg <out.pkg>     生成 macOS flat package（xar + cpio.gz）\n  \
         --bom <bom>              配合 --make-pkg：把 mkbom 生成的 Bom 一起打进包（macOS 上不给会自动生成）\n  \
         --make-tar <out.tar.gz>  生成便携包（含 install.sh / .desktop / 图标）\n  \
         --inspect-pkg <file.pkg> 读回并校验一个 .pkg（xar 解析 + gunzip）\n  \
         --make-app <Prism.app>   生成 macOS 应用包（Contents/MacOS + Info.plist）"
    );
}

/// 分发子命令：`--make-deb/--make-pkg/--make-tar/--inspect-pkg`
fn dist_cli(args: &[String]) {
    let what = args[0].as_str();
    let out = args.get(1).cloned().unwrap_or_else(|| match what {
        "--make-deb" => "prism.deb".to_string(),
        "--make-pkg" => "prism.pkg".to_string(),
        "--make-tar" => "prism.tar.gz".to_string(),
        "--make-app" => "Prism.app".to_string(),
        _ => String::new(),
    });
    if what == "--inspect-pkg" {
        let path = if out.is_empty() { args.get(1).cloned().unwrap_or_default() } else { out };
        match std::fs::read(&path) {
            Ok(data) => match pkg::xar_list(&data) {
                Ok((files, xml)) => {
                    println!("xar 容器: {} 字节", data.len());
                    println!("TOC: {} 字节 XML", xml.len());
                    for (name, body) in &files {
                        println!("  {name:32} {} 字节  sha1={}", body.len(), &pkg::hex(&pkg::sha1(body))[..12]);
                    }
                    // Payload 是 cpio.gz：展开看里面的文件
                    for (name, body) in &files {
                        if !name.ends_with("Payload") {
                            continue;
                        }
                        if std::env::var("PRISM_PKG_DEBUG").is_ok() {
                            let g = pkg::gunzip(body);
                            match &g {
                                Ok(c) => eprintln!("[pkgdbg] gunzip ok len={} head={:?}", c.len(), &c[..6.min(c.len())]),
                                Err(e) => eprintln!("[pkgdbg] gunzip err {e}"),
                            }
                        }
                        match pkg::gunzip(body).and_then(|c| pkg::cpio_list(&c)) {
                            Ok(items) => {
                                println!("Payload 内 {} 个条目:", items.len());
                                for (n, mode, d) in items {
                                    println!("  {mode:06o} {n:40} {} 字节", d.len());
                                }
                            }
                            Err(e) => eprintln!("Payload 解析失败: {e}"),
                        }
                    }
                }
                Err(e) => eprintln!("不是可读的 xar: {e}"),
            },
            Err(e) => eprintln!("读不到 {path}: {e}"),
        }
        return;
    }
    let me = std::env::current_exe().unwrap_or_else(|_| std::path::PathBuf::from("prism"));
    let binary = std::fs::read(&me).unwrap_or_default();
    if binary.is_empty() {
        eprintln!("读不到当前可执行文件 {:?}", me);
        return;
    }
    if what == "--make-app" {
        match pkg::build_app(std::path::Path::new(&out), &binary, pkg::VERSION) {
            Ok(()) => println!("app -> {out}（{}）", out),
            Err(e) => eprintln!("生成 .app 失败: {e}"),
        }
        return;
    }
    let built = match what {
        "--make-deb" => pkg::build_deb(&binary, pkg::VERSION),
        "--make-pkg" => {
            let mut bom = args
                .windows(2)
                .find(|w| w[0] == "--bom")
                .and_then(|w| std::fs::read(&w[1]).ok());
            // 没给 --bom 时，在 macOS 上自动用 /usr/bin/mkbom 生成：临时目录还原 payload
            // 文件 → mkbom root bom → 读回字节 → 立刻清理临时目录与临时 bom
            #[cfg(target_os = "macos")]
            if bom.is_none() {
                let root = std::env::temp_dir().join(format!("prism-bom-{}", std::process::id()));
                let bom_tmp = std::env::temp_dir().join(format!("prism-bom-{}.bom", std::process::id()));
                let _ = std::fs::remove_dir_all(&root);
                if pkg::write_payload_root(&root, &binary).is_ok()
                    && std::process::Command::new("/usr/bin/mkbom")
                        .arg(&root)
                        .arg(&bom_tmp)
                        .status()
                        .map(|s| s.success())
                        .unwrap_or(false)
                {
                    bom = std::fs::read(&bom_tmp).ok();
                }
                let _ = std::fs::remove_dir_all(&root);
                let _ = std::fs::remove_file(&bom_tmp);
            }
            if bom.is_none() {
                eprintln!("note: 没有 --bom <file>（且自动 mkbom 未成功），包内不含 Bom，只能 pkgutil --expand 展开，不能在 Installer 里安装");
            }
            pkg::build_pkg(&binary, pkg::VERSION, bom.as_deref())
        }
        _ => {
            let readme = std::fs::read_to_string("README.md").unwrap_or_default();
            pkg::build_tarball(&binary, &readme)
        }
    };
    match std::fs::write(&out, &built) {
        Ok(()) => println!("{} -> {out}（{} 字节）", what.trim_start_matches("--make-"), built.len()),
        Err(e) => eprintln!("写 {out} 失败: {e}"),
    }
}

/// 打开 .app（没有命令行参数）时显示的内置起始页
fn start_page_html() -> String {
    let fonts = crate::font::Fonts::load_default();
    let face = fonts
        .loaded
        .iter()
        .map(|s| s.split('=').nth(1).unwrap_or(s).to_string())
        .collect::<Vec<_>>()
        .join("、");
    format!(
        r#"<!doctype html><html><head><meta charset="utf-8"><title>Prism 起始页</title>
<style>
body {{ margin:0; padding:48px 40px; background:#f7f8fb; color:#1b2130;
  font-family: sans-serif; }}
h1 {{ font-size:34px; margin:0 0 6px; letter-spacing:-.5px; }}
.sub {{ color:#5a6478; font-size:15px; margin:0 0 30px; }}
.card {{ background:#fff; border:1px solid #dfe4ee; border-radius:12px; padding:20px 22px;
  margin:0 0 14px; }}
.card h2 {{ font-size:16px; margin:0 0 10px; color:#3a60b4; }}
p {{ font-size:14px; line-height:1.65; margin:0 0 8px; }}
code {{ font-family: monospace; background:#eef1f8; padding:1px 5px; border-radius:4px; font-size:13px; }}
.small {{ color:#6c7688; font-size:12.5px; }}
ul {{ margin:6px 0 0 18px; padding:0; font-size:14px; line-height:1.8; }}
</style></head><body>
<h1>Prism 1.0</h1>
<p class="sub">基于 Onyx 引擎的纯 Rust 浏览器 · 渲染、排版、字体、解码、网络全部自研</p>
<div class="card"><h2>开始用</h2>
<ul>
<li><b>Cmd+L</b> 聚焦地址栏，输入网址或本地 HTML 路径回车</li>
<li><b>Cmd+T</b> 新标签页 / <b>Cmd+W</b> 关闭 / <b>Cmd+Tab</b> 或 <b>Cmd+1..9</b> 切换</li>
<li><b>Cmd+←</b> 后退 / <b>Cmd+→</b> 前进；滚轮、右侧滚动条、空格、PgUp/PgDn、j/k 都能滚</li>
<li><b>Cmd+D</b> 加书签 / <b>Cmd+B</b> 跳到下一个书签 / <b>Cmd+S</b> 保存当前页 / <b>Cmd+J</b> 下载列表</li>
<li>用 <b>Cmd+Q</b> 或 <b>Esc</b> 退出</li>
</ul></div>
<div class="card"><h2>这个窗口是怎么来的</h2>
<p>窗口层没有用 winit / glutin / sdl / Electron 任何框架：macOS 上是薄薄一层 AppKit + CoreGraphics FFI，
Linux 上是薄薄一层 X11 FFI。引擎把整帧画成一张 RGBA 位图，窗口只负责「贴上去 + 收键鼠」。</p>
<p class="small">引擎模块：html 解析 · css 层叠 · 布局（块/行内/flex/grid）· 绘制（含圆角、渐变、阴影）·
字体（TrueType/CFF 自研光栅器，中文走系统 CJK 字体）· PNG/JPEG/GIF/WebP/SVG 解码 · 自研 JS 解释器 · TLS 走 rustls</p>
<p class="small">已加载字体：{face}</p>
</div>
<div class="card"><h2>已知边界</h2>
<p class="small">中文输入法（IME）还没接，中文只能从别处复制粘贴进来；VP8 有损复杂图案仍有偏差（默认关闭）；
Canvas 缺 transform/clip/渐变/drawImage；JS 层没有 Map/Set/Symbol、正则捕获组、真异步。</p>
</div>
</body></html>"#
    )
}

fn main() {
    let mut args: Vec<String> = std::env::args().skip(1).collect();
    // 没有任何参数 = 被 Finder 双击启动：开窗口看内置起始页
    if args.is_empty() {
        let path = std::env::temp_dir().join("prism-start.html");
        if std::fs::write(&path, start_page_html()).is_ok() {
            args = vec![path.to_string_lossy().to_string(), "--gui".into()];
        }
    }
    if args.is_empty() || args[0] == "-h" || args[0] == "--help" {
        usage();
        return;
    }
    // 分发命令：不带 URL，直接用引擎自己生成的打包器
    if args[0].starts_with("--make-") || args[0] == "--inspect-pkg" {
        dist_cli(&args);
        return;
    }
    let target = args[0].clone();
    let mut o = Opts {
        width: 1200.0,
        height: 900.0,
        out: "prism-shot.png".to_string(),
        scroll: 0.0,
        dump_dom: false,
        dump_layout: false,
        stats: false,
        threads: std::thread::available_parallelism().map(|n| n.get()).unwrap_or(1),
        text: false,
        images: true,
        click: None,
        scripts: true,
        base_url: None,
        base_dir: None,
        gui: false,
        scale: std::env::var("PRISM_SCALE")
            .ok()
            .and_then(|v| v.parse().ok())
            .unwrap_or(1.0),
    };
    let mut i = 1;
    let mut scale_explicit = std::env::var("PRISM_SCALE").is_ok();
    while i < args.len() {
        match args[i].as_str() {
            "--out" | "-o" => {
                i += 1;
                o.out = args.get(i).cloned().unwrap_or(o.out.clone());
            }
            "--width" | "-w" => {
                i += 1;
                o.width = args.get(i).and_then(|s| s.parse().ok()).unwrap_or(o.width);
            }
            "--height" | "-H" => {
                i += 1;
                o.height = args.get(i).and_then(|s| s.parse().ok()).unwrap_or(o.height);
            }
            "--scroll" => {
                i += 1;
                o.scroll = args.get(i).and_then(|s| s.parse().ok()).unwrap_or(0.0);
            }
            "--stats" => o.stats = true,
            "--dump-dom" => o.dump_dom = true,
            "--dump-layout" => o.dump_layout = true,
            "--text" => o.text = true,
            "--no-images" => o.images = false,
            "--no-scripts" => o.scripts = false,
            "--gui" | "--window" => o.gui = true,
            "--scale" | "--dpr" => {
                i += 1;
                o.scale = args.get(i).and_then(|s| s.parse().ok()).unwrap_or(o.scale);
                if o.scale <= 0.1 {
                    o.scale = 1.0;
                }
                scale_explicit = true;
            }
            "--click" => {
                i += 1;
                if let Some(v) = args.get(i) {
                    let nums: Vec<f32> =
                        v.split(',').filter_map(|t| t.trim().parse::<f32>().ok()).collect();
                    if nums.len() == 2 {
                        o.click = Some((nums[0], nums[1]));
                    }
                }
            }
            "--threads" => {
                i += 1;
                o.threads = args.get(i).and_then(|s| s.parse().ok()).unwrap_or(o.threads).max(1);
            }
            other => {
                eprintln!("未知参数: {other}");
                usage();
                std::process::exit(2);
            }
        }
        i += 1;
    }
    // macOS GUI：页面在开窗前加载，此时还不知道屏幕 backingScaleFactor。
    // 默认按 Retina 2x 选图（srcset 2x / 高分辨率图），避免 M1 笔记本上图片发虚。
    if o.gui && cfg!(target_os = "macos") && !scale_explicit && o.scale <= 1.0 {
        o.scale = 2.0;
    }
    if let Err(e) = run(&target, &o) {
        eprintln!("prism: {e}");
        std::process::exit(1);
    }
}

fn load_source(target: &str) -> Result<(String, Option<Url>, Option<PathBuf>), String> {
    let lower = target.to_ascii_lowercase();
    if lower.starts_with("http://") || lower.starts_with("https://") {
        let u = Url::parse(target)?;
        let t = Instant::now();
        let resp = net::fetch(&u)?;
        if resp.status != 200 {
            return Err(format!("HTTP {} {}", resp.status, resp.url.display()));
        }
        eprintln!("[net] {} → {} B in {:?}", u.display(), resp.body.len(), t.elapsed());
        Ok((String::from_utf8_lossy(&resp.body).to_string(), Some(resp.url), None))
    } else {
        let path = target.trim_start_matches("file://");
        let data = std::fs::read(path).map_err(|e| format!("读取 {path} 失败: {e}"))?;
        let base = PathBuf::from(path);
        let dir = base
            .parent()
            .map(|p| p.to_path_buf())
            .unwrap_or_else(|| PathBuf::from("."));
        Ok((String::from_utf8_lossy(&data).to_string(), None, Some(dir)))
    }
}

fn main_stylesheets(doc: &Doc, base: Option<&Url>, dir: Option<&Path>) -> (Vec<Stylesheet>, usize) {
    let mut sheets = vec![Stylesheet::parse(style::UA_CSS)];
    for id in elements_with_tag(doc, "style") {
        let text = doc.own_text(id);
        if !text.trim().is_empty() {
            sheets.push(Stylesheet::parse(&text));
        }
    }
    let mut external = 0;
    let mut links: Vec<(String, Asset)> = Vec::new();
    for id in elements_with_tag(doc, "link") {
        let rel = doc.attr(id, "rel").unwrap_or("").to_ascii_lowercase();
        if !rel.split_whitespace().any(|r| r == "stylesheet") {
            continue;
        }
        let Some(href) = doc.attr(id, "href") else { continue };
        let Some(asset) = resolve_asset(base, dir, href) else { continue };
        links.push((href.to_string(), asset));
    }
    let assets: Vec<Asset> = links.iter().map(|(_, a)| a.clone()).collect();
    let fetched = fetch_all(&assets, 6);
    for ((href, _), result) in links.into_iter().zip(fetched) {
        match result {
            Ok(bytes) => {
                let text = String::from_utf8_lossy(&bytes).to_string();
                if !text.trim().is_empty() {
                    sheets.push(Stylesheet::parse(&text));
                    external += 1;
                }
            }
            Err(e) => eprintln!("[css] {href}: {e}"),
        }
    }
    // 跨样式表统一层叠序号：UA 在前，作者样式在后
    let mut counter = 0usize;
    for sheet in sheets.iter_mut() {
        for r in sheet.rules.iter_mut() {
            r.order = counter;
            counter += 1;
        }
    }
    (sheets, external)
}

/// 下载/读取 `@font-face` 声明的字体并注册到字体栈。
///
/// 只支持 TrueType/OpenType 轮廓（`.ttf` / `.otf` / `.ttc`）。WOFF/WOFF2 需要额外解压
/// （Brotli + 字形表重排），不在本轮范围内，遇到会明确报出来。
fn load_font_faces(fonts: &mut font::Fonts, sheets: &[Stylesheet], o: &Opts) {
    let mut seen: Vec<String> = Vec::new();
    for sheet in sheets {
        for ff in &sheet.fonts {
            if let Some(m) = &ff.media {
                if !css::media_matches(m, o.width) {
                    continue;
                }
            }
            let src = ff.src.clone();
            if seen.iter().any(|s| s == &src) {
                continue;
            }
            seen.push(src.clone());
            // 字体栈跨帧复用时，同一份 @font-face 只抓取/解析一次
            let marker = format!("face-src:{src}");
            if fonts.loaded.iter().any(|l| l == &marker) {
                continue;
            }
            fonts.loaded.push(marker);
            let lower = src.to_ascii_lowercase();
            if !(lower.ends_with(".ttf") || lower.ends_with(".otf") || lower.ends_with(".ttc")) {
                eprintln!("[font-face] 跳过不支持的格式（需要 ttf/otf/ttc）：{src}");
                continue;
            }
            let Some(asset) = resolve_asset(o.base_url.as_ref(), o.base_dir.as_deref(), &src) else {
                eprintln!("[font-face] 无法解析地址：{src}");
                continue;
            };
            match asset.fetch() {
                Ok(bytes) => match font::Face::from_bytes(bytes) {
                    Some(face) => {
                        let idx = fonts.add_custom_face(
                            face,
                            format!("@font-face {} = {}", ff.family, src),
                        );
                        crate::style::register_font_family(&ff.family, idx as u16);
                    }
                    None => eprintln!("[font-face] 不是可用的 TrueType/OpenType 字体：{src}"),
                },
                Err(e) => eprintln!("[font-face] 读取失败 {src}: {e}"),
            }
        }
    }
}

/// 解析 srcset 候选，按当前 DPR/视口宽挑最合适的一张。
/// 支持 `a.jpg 1x, a@2x.jpg 2x` 与 `a-800.jpg 800w, a-1600.jpg 1600w` 两种描述符。
fn pick_srcset(srcset: &str, dpr: f32, vw: f32) -> Option<String> {
    let mut cands: Vec<(String, f32, bool)> = Vec::new(); // (url, value, is_width)
    for part in srcset.split(',') {
        let mut it = part.split_whitespace();
        let Some(url) = it.next() else { continue };
        if url.is_empty() {
            continue;
        }
        let desc = it.next().unwrap_or("1x");
        let d = desc.trim().to_ascii_lowercase();
        if let Some(v) = d.strip_suffix('w') {
            if let Ok(w) = v.parse::<f32>() {
                cands.push((url.to_string(), w, true));
                continue;
            }
        }
        let x = d.strip_suffix('x').and_then(|v| v.parse::<f32>().ok()).unwrap_or(1.0);
        cands.push((url.to_string(), x.max(0.1), false));
    }
    if cands.is_empty() {
        return None;
    }
    if cands.iter().any(|c| c.2) {
        let target = (vw * dpr).max(1.0);
        let mut width_c: Vec<&(String, f32, bool)> = cands.iter().filter(|c| c.2).collect();
        width_c.sort_by(|a, b| a.1.partial_cmp(&b.1).unwrap_or(std::cmp::Ordering::Equal));
        let pick = width_c
            .iter()
            .find(|c| c.1 >= target)
            .copied()
            .unwrap_or_else(|| *width_c.last().unwrap());
        return Some(pick.0.clone());
    }
    let mut density: Vec<&(String, f32, bool)> = cands.iter().collect();
    density.sort_by(|a, b| a.1.partial_cmp(&b.1).unwrap_or(std::cmp::Ordering::Equal));
    let pick = density
        .iter()
        .find(|c| c.1 >= dpr - 0.05)
        .copied()
        .unwrap_or_else(|| *density.last().unwrap());
    Some(pick.0.clone())
}

/// 选 `<img>` 实际要加载的地址：优先看父级 `<picture>` 里条件匹配的 `<source>`，
/// 其次 img 自己的 srcset，最后才是 src（不再永远只读 src 拿到 1x 小图）。
fn resolve_img_asset(
    doc: &Doc,
    id: NodeId,
    base: Option<&Url>,
    dir: Option<&Path>,
    vw: f32,
    vh: f32,
    dpr: f32,
) -> Option<(String, Asset)> {
    let unsupported_type = |t: &str| {
        let t = t.to_ascii_lowercase();
        t.contains("avif") || t.contains("heic") || t.contains("heif") || t.contains("jxl")
    };
    if let Some(parent) = doc.nodes[id].parent {
        if doc.tag(parent) == Some("picture") {
            for &c in doc.children(parent) {
                if doc.tag(c) != Some("source") {
                    continue;
                }
                if let Some(t) = doc.attr(c, "type") {
                    if unsupported_type(t) {
                        continue;
                    }
                }
                if let Some(m) = doc.attr(c, "media") {
                    if !m.trim().is_empty() && !css::media_matches_viewport(m, vw, vh) {
                        continue;
                    }
                }
                let Some(ss) = doc.attr(c, "srcset") else { continue };
                if ss.contains("data:") { continue; }
                let Some(url) = pick_srcset(ss, dpr, vw) else { continue };
                let Some(asset) = resolve_asset(base, dir, &url) else { continue };
                return Some((url, asset));
            }
        }
    }
    if let Some(ss) = doc.attr(id, "srcset") {
        if !ss.contains("data:") {
            if let Some(url) = pick_srcset(ss, dpr, vw) {
                if let Some(asset) = resolve_asset(base, dir, &url) {
                    return Some((url, asset));
                }
            }
        }
    }
    let src = doc.attr(id, "src")?;
    if src.starts_with("data:") {
        return None;
    }
    let asset = resolve_asset(base, dir, src)?;
    Some((src.to_string(), asset))
}

enum DecodedAsset {
    Plain(Bitmap),
    Anim(std::sync::Arc<webp::AnimImage>),
}

fn decode_asset_image(asset: &Asset) -> Result<DecodedAsset, String> {
    let tf = std::time::Instant::now();
    let bytes = asset.fetch()?;
    let fetch_ms = tf.elapsed().as_millis();
    let td = std::time::Instant::now();
    // 动画 WebP：整组帧登记到全局表，页面里放首帧位图，绘制层拿它反查当前帧
    if bytes.len() >= 12 && &bytes[..4] == b"RIFF" && &bytes[8..12] == b"WEBP" {
        if let Ok(Some(anim)) = webp::decode_animated(&bytes) {
            if std::env::var("PRISM_PROFILE").is_ok() {
                eprintln!("[load] 抓取 {} ms / 解码 {} ms (webp anim)", fetch_ms, td.elapsed().as_millis());
            }
            return Ok(DecodedAsset::Anim(std::sync::Arc::new(anim)));
        }
    }
    let bmp = decode_image(&bytes)?;
    if std::env::var("PRISM_PROFILE").is_ok() && fetch_ms + td.elapsed().as_millis() >= 400 {
        eprintln!("[load] 抓取 {} ms / 解码 {} ms / {} B {}x{}", fetch_ms, td.elapsed().as_millis(), bytes.len(), bmp.w, bmp.h);
    }
    Ok(DecodedAsset::Plain(bmp))
}

/// 并发抓取 + 解码页面图片：apple.com 首页 100 多张 <img>（实际 44 个不同 URL）串行要几分钟，
/// 这里按 URL 去重后多线程抓取/解码，一次页面加载可以压到几秒。
fn load_images(
    doc: &Doc,
    base: Option<&Url>,
    dir: Option<&Path>,
    vw: f32,
    vh: f32,
    dpr: f32,
) -> HashMap<NodeId, Rc<Bitmap>> {
    let mut unique: Vec<(String, Asset)> = Vec::new();
    let mut key_idx: HashMap<String, usize> = HashMap::new();
    let mut node_key: Vec<(NodeId, usize)> = Vec::new();
    for id in elements_with_tag(doc, "img") {
        if let Some((src, asset)) = resolve_img_asset(doc, id, base, dir, vw, vh, dpr) {
            let idx = if let Some(&i) = key_idx.get(&src) {
                i
            } else {
                let i = unique.len();
                key_idx.insert(src.clone(), i);
                unique.push((src, asset));
                i
            };
            node_key.push((id, idx));
        }
    }
    if unique.is_empty() {
        return HashMap::new();
    }
    let next = std::sync::atomic::AtomicUsize::new(0);
    let results: std::sync::Mutex<Vec<(usize, Result<DecodedAsset, String>)>> =
        std::sync::Mutex::new(Vec::new());
    let workers = std::thread::available_parallelism().map(|n| n.get()).unwrap_or(4).clamp(4, 8).min(unique.len());
    let profile = std::env::var("PRISM_PROFILE").is_ok();
    std::thread::scope(|sc| {
        for _ in 0..workers {
            sc.spawn(|| loop {
                let i = next.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
                if i >= unique.len() {
                    break;
                }
                let t = std::time::Instant::now();
                let res = decode_asset_image(&unique[i].1);
                let ms = t.elapsed().as_millis();
                if profile && ms >= 300 {
                    eprintln!("[load] {} ms {} ({})", ms, if res.is_ok() { "ok" } else { "失败" }, unique[i].0);
                }
                results.lock().unwrap().push((i, res));
            });
        }
    });
    let mut decoded: HashMap<usize, Rc<Bitmap>> = HashMap::new();
    for (i, res) in results.into_inner().unwrap() {
        let (src, _) = &unique[i];
        match res {
            Ok(DecodedAsset::Plain(b)) => {
                decoded.insert(i, Rc::new(b));
            }
            Ok(DecodedAsset::Anim(anim)) => {
                let rc = Rc::new(anim.frames[0].clone());
                webp::register_anim(&rc, anim);
                decoded.insert(i, rc);
            }
            Err(e) => eprintln!("[img] {src}: {e}"),
        }
    }
    if std::env::var("PRISM_PROFILE").is_ok() {
        eprintln!("[load] 图片节点 {} 个 / 去重后 {} 个 URL", node_key.len(), unique.len());
    }
    let mut out = HashMap::new();
    for (id, idx) in node_key {
        if let Some(b) = decoded.get(&idx) {
            out.insert(id, b.clone());
        }
    }
    out
}

/// 按魔数判断图片格式并解码：PNG / JPEG / GIF / SVG
fn decode_image(bytes: &[u8]) -> Result<Bitmap, String> {
    if bytes.len() >= 8 && bytes[..8] == *b"\x89PNG\r\n\x1a\n" {
        return png::decode(bytes);
    }
    if bytes.len() >= 3 && bytes[0] == 0xFF && bytes[1] == 0xD8 && bytes[2] == 0xFF {
        return jpeg::decode(bytes);
    }
    if bytes.len() >= 6 && (&bytes[..6] == b"GIF87a" || &bytes[..6] == b"GIF89a") {
        return gif::decode(bytes);
    }
    // SVG：文本开头可能是 XML 声明、注释或 <svg
    let head = &bytes[..bytes.len().min(512)];
    let text = String::from_utf8_lossy(head);
    if text.trim_start().starts_with("<svg") || (text.contains("<svg") && text.trim_start().starts_with("<?xml")) {
        let src = String::from_utf8_lossy(bytes);
        return svg::rasterize(&src, None);
    }
    if bytes.len() >= 12 && &bytes[..4] == b"RIFF" && &bytes[8..12] == b"WEBP" {
        return webp::decode(bytes);
    }
    Err("无法识别的图片格式（支持 PNG / JPEG / GIF / WebP / SVG）".to_string())
}

/// 渲染一次页面（样式 → 图片 → 布局 → 绘制），点击后可以再调用一次
pub(crate) struct Rendered {
    bmp: Bitmap,
    root: layout::LayoutBox,
    fonts: font::Fonts,
    doc_height: f32,
    boxes: usize,
    lines: usize,
    style_ms: std::time::Duration,
    layout_ms: std::time::Duration,
    paint_ms: std::time::Duration,
}

pub(crate) fn render_page(
    doc: &Doc,
    sheets: &[Stylesheet],
    o: &Opts,
) -> Result<(Rendered, HashMap<NodeId, Rc<Bitmap>>), String> {
    render_page_hover(doc, sheets, o, &[], 0.0)
}

/// CLI 用：加载阶段已经抓取/解码过图片，直接复用，不再二次下载
pub(crate) fn render_page_loaded(
    doc: &Doc,
    sheets: &[Stylesheet],
    o: &Opts,
    loaded: &HashMap<NodeId, Rc<Bitmap>>,
) -> Result<(Rendered, HashMap<NodeId, Rc<Bitmap>>), String> {
    let mut fonts = font::Fonts::load_default();
    let (p, images) = render_page_into(doc, sheets, o, &[], 0.0, Some((0.0, loaded)), &mut fonts)?;
    Ok((
        Rendered {
            bmp: p.bmp,
            root: p.root,
            fonts,
            doc_height: p.doc_height,
            boxes: p.boxes,
            lines: p.lines,
            style_ms: p.style_ms,
            layout_ms: p.layout_ms,
            paint_ms: p.paint_ms,
        },
        images,
    ))
}

/// 带 `:hover` 与 transition 时间的渲染入口；hovered 为空时等价于 render_page
pub(crate) fn render_page_hover(
    doc: &Doc,
    sheets: &[Stylesheet],
    o: &Opts,
    hovered: &[NodeId],
    hover_ms: f32,
) -> Result<(Rendered, HashMap<NodeId, Rc<Bitmap>>), String> {
    render_page_full(doc, sheets, o, hovered, hover_ms, None)
}

/// 会话（GUI）用的入口：图片在加载页面时已解码并缓存（动画 WebP 连全部帧一起登记），
/// 每帧直接把页面存活时长 `anim_ms` 交给绘制层挑动画帧，不再重复解码图片。
/// `fonts` 由会话长期持有并复用：系统字库解析、@font-face 抓取、字形缓存都不用每帧重来。
#[allow(clippy::too_many_arguments)]
pub(crate) fn render_page_session_cached(
    doc: &Doc,
    sheets: &[Stylesheet],
    o: &Opts,
    hovered: &[NodeId],
    hover_ms: f32,
    anim_ms: f32,
    images: &HashMap<NodeId, Rc<Bitmap>>,
    fonts: &mut font::Fonts,
) -> Result<(RenderParts, HashMap<NodeId, Rc<Bitmap>>), String> {
    render_page_into(doc, sheets, o, hovered, hover_ms, Some((anim_ms, images)), fonts)
}

/// 渲染结果（不带字体栈，供会话复用自有的 Fonts）
pub(crate) struct RenderParts {
    pub bmp: Bitmap,
    pub root: layout::LayoutBox,
    pub doc_height: f32,
    pub boxes: usize,
    pub lines: usize,
    pub style_ms: std::time::Duration,
    pub layout_ms: std::time::Duration,
    pub paint_ms: std::time::Duration,
}

#[allow(clippy::too_many_arguments)]
fn render_page_full(
    doc: &Doc,
    sheets: &[Stylesheet],
    o: &Opts,
    hovered: &[NodeId],
    hover_ms: f32,
    pre: Option<(f32, &HashMap<NodeId, Rc<Bitmap>>)>,
) -> Result<(Rendered, HashMap<NodeId, Rc<Bitmap>>), String> {
    let mut fonts = font::Fonts::load_default();
    let (p, images) = render_page_into(doc, sheets, o, hovered, hover_ms, pre, &mut fonts)?;
    Ok((
        Rendered {
            bmp: p.bmp,
            root: p.root,
            fonts,
            doc_height: p.doc_height,
            boxes: p.boxes,
            lines: p.lines,
            style_ms: p.style_ms,
            layout_ms: p.layout_ms,
            paint_ms: p.paint_ms,
        },
        images,
    ))
}

#[allow(clippy::too_many_arguments)]
fn render_page_into(
    doc: &Doc,
    sheets: &[Stylesheet],
    o: &Opts,
    hovered: &[NodeId],
    hover_ms: f32,
    pre: Option<(f32, &HashMap<NodeId, Rc<Bitmap>>)>,
    fonts: &mut font::Fonts,
) -> Result<(RenderParts, HashMap<NodeId, Rc<Bitmap>>), String> {
    let t_style = Instant::now();
    if fonts.is_empty() {
        eprintln!("[warn] 未找到系统字体，文字将以占位宽度排版");
    }
    load_font_faces(fonts, sheets, o);
    let anim_ms: f32 = std::env::var("PRISM_ANIM_MS")
        .ok()
        .and_then(|v| v.parse().ok())
        .unwrap_or(0.0);
    if std::env::var("PRISM_HOVER_DEBUG").is_ok() {
        eprintln!("[hover] {} 个节点 t={hover_ms:.0}ms", hovered.len());
        for id in hovered.iter().take(3) {
            if let Some(st) = doc.nodes.get(*id) {
                let _ = st;
            }
        }
    }
    let styles = if hovered.is_empty() {
        style::compute_tree_at(doc, sheets, o.width, o.height, anim_ms)
    } else {
        style::compute_tree_hover(doc, sheets, o.width, o.height, hover_ms, hovered)
    };
    if std::env::var("PRISM_HOVER_DEBUG").is_ok() {
        for id in hovered.iter().take(3) {
            if let Some(Some(st)) = styles.get(*id) {
                eprintln!(
                    "[hover] #{id} <{}> bg=({},{},{}) color=({},{},{}) radius={}",
                    doc.tag(*id).unwrap_or("?"),
                    st.background.r,
                    st.background.g,
                    st.background.b,
                    st.color.r,
                    st.color.g,
                    st.color.b,
                    st.border_radius
                );
            }
        }
    }
    let style_ms = t_style.elapsed();

    let images = match pre {
        Some((_, m)) => m.clone(),
        None => {
            crate::webp::clear_anims();
            if o.images {
                let dpr = if o.scale > 0.1 { o.scale } else { 1.0 };
                load_images(doc, o.base_url.as_ref(), o.base_dir.as_deref(), o.width, o.height, dpr)
            } else {
                HashMap::new()
            }
        }
    };
    // 图片动画时钟：会话传实时毫秒；离线渲染可用 PRISM_ANIM_MS 指定某一帧（默认第 0 帧）
    let img_anim_ms = pre.map(|(t, _)| t).unwrap_or(anim_ms);
    crate::paint::set_anim_time(img_anim_ms);

    let root_node = doc
        .find_tag("html")
        .or_else(|| doc.find_tag("body"))
        .unwrap_or_else(|| doc.root());
    let mut root = layout::LayoutBox::build(doc, root_node, &styles, &images, None)
        .ok_or_else(|| "页面没有任何可渲染内容（display:none？）".to_string())?;

    let root_font = styles
        .get(root_node)
        .and_then(|s| s.as_ref())
        .map(|s| s.font_size)
        .unwrap_or(16.0);

    let t_layout = Instant::now();
    let mut ctx = layout::LayoutCtx { fonts, root_font, floats: Vec::new(), cb_h: None };
    let mut doc_height = root.layout(0.0, 0.0, o.width, &mut ctx);
    layout::place_absolutes(&mut root, o.width, o.height, &mut ctx);
    if std::env::var("PRISM_BOX_DEBUG").is_ok() {
        fn walk_b(b: &layout::LayoutBox, doc: &Doc, depth: usize) {
            if b.kind == layout::Kind::Image {
                eprintln!(
                    "[box] {}<{}> rect=({:.0},{:.0} {:.0}x{:.0}) nat={:?} pos={:?} off={:?} tr={:?}",
                    " ".repeat(depth),
                    b.node.and_then(|n| doc.tag(n)).unwrap_or("?"),
                    b.rect.x, b.rect.y, b.rect.w, b.rect.h,
                    b.image.as_ref().map(|i| (i.w, i.h)),
                    b.style.position, b.style.offset, b.style.transform
                );
            }
            for f in &b.children {
                match f {
                    layout::Flow::Box(c) => walk_b(c, doc, depth + 1),
                    layout::Flow::Line(l) => {
                        for run in &l.runs {
                            if let layout::RunKind::Atomic(a) = &run.kind {
                                let ab: &layout::LayoutBox = unsafe { &*a.as_ptr() };
                                walk_b(ab, doc, depth + 1);
                            }
                        }
                    }
                    _ => {}
                }
            }
        }
        walk_b(&root, &doc, 0);
    }
    doc_height = doc_height.max(root.rect.bottom());
    let layout_ms = t_layout.elapsed();

    // 画布 + 页面底色（Retina：位图按 device px 分配，布局仍是 CSS px）
    let scale = if o.scale > 0.1 { o.scale } else { 1.0 };
    let mut bmp = Bitmap::new(
        (o.width * scale).round() as usize,
        (o.height * scale).round() as usize,
        [255, 255, 255, 255],
    );
    let mut page_bg = None;
    for tag in ["body", "html"] {
        if let Some(id) = doc.find_tag(tag) {
            if let Some(s) = styles.get(id).and_then(|s| s.as_ref()) {
                if s.background.a > 0 {
                    page_bg = Some(s.background);
                    break;
                }
            }
        }
    }
    if let Some(bg) = page_bg {
        for px in bmp.data.chunks_exact_mut(4) {
            px.copy_from_slice(&[bg.r, bg.g, bg.b, 255]);
        }
    }

    // sticky 需要在滚动偏移确定后再吸附
    layout::apply_sticky(&mut root, o.scroll);
    let t_paint = Instant::now();
    paint::paint_parallel_scaled(&root, &mut bmp, fonts, o.scroll, o.threads, scale);
    let paint_ms = t_paint.elapsed();
    let (boxes, lines) = layout::count_boxes(&root);

    Ok((
        RenderParts { bmp, root, doc_height, boxes, lines, style_ms, layout_ms, paint_ms },
        images,
    ))
}

fn elements_with_tag(doc: &Doc, tag: &str) -> Vec<NodeId> {
    let mut out = Vec::new();
    let mut stack = vec![doc.root()];
    while let Some(id) = stack.pop() {
        if doc.tag(id) == Some(tag) {
            out.push(id);
        }
        for &c in doc.children(id).iter().rev() {
            stack.push(c);
        }
    }
    out
}

#[derive(Clone)]
enum Asset {
    Net(Url),
    File(PathBuf),
}

/// 并发抓取一批资源（样式表/脚本/图片共用），结果顺序与输入一致。
/// 上限 `max_threads`，避免一次把几十张图同时打出去。
fn fetch_all(assets: &[Asset], max_threads: usize) -> Vec<Result<Vec<u8>, String>> {
    let n = assets.len();
    if n == 0 {
        return Vec::new();
    }
    let workers = max_threads.clamp(1, n);
    let mut out: Vec<Result<Vec<u8>, String>> = Vec::new();
    out.resize_with(n, || Err("未抓取".to_string()));
    if workers <= 1 {
        for (i, a) in assets.iter().enumerate() {
            out[i] = a.fetch();
        }
        return out;
    }
    let next = std::sync::atomic::AtomicUsize::new(0);
    let results: Vec<(usize, Result<Vec<u8>, String>)> = std::thread::scope(|sc| {
        let mut handles = Vec::new();
        for _ in 0..workers {
            handles.push(sc.spawn(|| {
                let mut local = Vec::new();
                loop {
                    let i = next.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
                    if i >= n {
                        break;
                    }
                    local.push((i, assets[i].fetch()));
                }
                local
            }));
        }
        let mut all = Vec::new();
        for h in handles {
            if let Ok(mut v) = h.join() {
                all.append(&mut v);
            }
        }
        all
    });
    for (i, r) in results {
        out[i] = r;
    }
    out
}

impl Asset {
    fn fetch(&self) -> Result<Vec<u8>, String> {
        match self {
            Asset::Net(u) => {
                let r = net::fetch_with(u, 5, Some("*/*"))?;
                Ok(r.body)
            }
            Asset::File(p) => {
                std::fs::read(p).map_err(|e| format!("读取 {} 失败: {e}", p.display()))
            }
        }
    }
}

fn resolve_asset(base: Option<&Url>, dir: Option<&Path>, rel: &str) -> Option<Asset> {
    if let Some(u) = base {
        u.resolve(rel).map(Asset::Net)
    } else {
        let p = Path::new(rel);
        let full = if p.is_absolute() { p.to_path_buf() } else { dir?.join(p) };
        Some(Asset::File(full))
    }
}

/// 一个「已加载的页面」：DOM + 样式表 + 事件监听 + 基地址
/// 窗口层的多标签页就是靠它来整页替换的
pub(crate) struct Page {
    pub doc: Doc,
    pub sheets: Vec<Stylesheet>,
    pub listeners: Vec<js::Listener>,
    pub base_url: Option<Url>,
    pub base_dir: Option<PathBuf>,
    pub external_css: usize,
    pub title: String,
    pub src_len: usize,
    /// 页面原始字节（用于「保存页面」）
    pub source: String,
    pub logs: usize,
    pub errors: usize,
    /// 加载期解码好的图片（动画 WebP 是首帧，整组帧登记在 webp 的动画表里）
    pub images: HashMap<NodeId, Rc<Bitmap>>,
    /// 页面里有没有动画图片（会话据此持续申请重绘）
    pub has_anim: bool,
}

fn urlencode(s: &str) -> String {
    let mut out = String::new();
    for b in s.bytes() {
        match b {
            b'A'..=b'Z' | b'a'..=b'z' | b'0'..=b'9' | b'-' | b'_' | b'.' | b'~' => {
                out.push(b as char)
            }
            b' ' => out.push('+'),
            _ => out.push_str(&format!("%{b:02X}")),
        }
    }
    out
}

fn collect_controls(doc: &Doc, id: NodeId, out: &mut Vec<(String, String)>) {
    for &c in doc.children(id) {
        if let Some(tag) = doc.tag(c) {
            match tag {
                "input" => {
                    let ty = doc.attr(c, "type").unwrap_or("text").to_lowercase();
                    let skip = matches!(
                        ty.as_str(),
                        "submit" | "button" | "reset" | "image" | "file"
                    );
                    if !skip {
                        if let Some(name) = doc.attr(c, "name") {
                            let checked = doc.attr(c, "checked").is_some();
                            let is_toggle = ty == "checkbox" || ty == "radio";
                            if !(is_toggle && !checked) {
                                let val = doc.attr(c, "value").unwrap_or("").to_string();
                                out.push((name.to_string(), val));
                            }
                        }
                    }
                }
                "textarea" => {
                    if let Some(name) = doc.attr(c, "name") {
                        out.push((name.to_string(), doc.text_content(c)));
                    }
                }
                "select" => {
                    if let Some(name) = doc.attr(c, "name") {
                        let mut chosen: Option<String> = None;
                        let mut first: Option<String> = None;
                        for &o in doc.children(c) {
                            if doc.tag(o) == Some("option") {
                                let v = doc
                                    .attr(o, "value")
                                    .map(|x| x.to_string())
                                    .unwrap_or_else(|| doc.text_content(o));
                                if doc.attr(o, "selected").is_some() && chosen.is_none() {
                                    chosen = Some(v.clone());
                                }
                                if first.is_none() {
                                    first = Some(v);
                                }
                            }
                        }
                        if let Some(v) = chosen.or(first) {
                            out.push((name.to_string(), v));
                        }
                    }
                }
                "button" => {
                    let ty = doc.attr(c, "type").unwrap_or("submit").to_lowercase();
                    if ty == "submit" {
                        if let Some(name) = doc.attr(c, "name") {
                            out.push((name.to_string(), doc.attr(c, "value").unwrap_or("").into()));
                        }
                    }
                }
                _ => {}
            }
        }
        collect_controls(doc, c, out);
    }
}

/// 判断这个节点是不是「会触发表单提交」的控件
pub(crate) fn is_submit_control(doc: &Doc, id: NodeId) -> bool {
    match doc.tag(id) {
        Some("input") => {
            let ty = doc.attr(id, "type").unwrap_or("").to_lowercase();
            ty == "submit" || ty == "image"
        }
        Some("button") => {
            let ty = doc.attr(id, "type").unwrap_or("submit").to_lowercase();
            ty == "submit"
        }
        _ => false,
    }
}

/// 找到最近的 `<form>` 并收集控件，返回 (action, method, 编码后的 body)
pub(crate) fn form_submit(doc: &Doc, start: NodeId) -> Option<(String, String, String)> {
    let mut cur = Some(start);
    let mut form = None;
    while let Some(id) = cur {
        if doc.tag(id) == Some("form") {
            form = Some(id);
            break;
        }
        cur = doc.nodes[id].parent;
    }
    let form = form?;
    let action = doc.attr(form, "action").unwrap_or("").trim().to_string();
    let method = doc.attr(form, "method").unwrap_or("get").to_lowercase();
    let mut pairs: Vec<(String, String)> = Vec::new();
    collect_controls(doc, form, &mut pairs);
    // 被点击的那个 submit 控件如果带 name，也要带上
    if let Some(tag) = doc.tag(start) {
        if (tag == "input" || tag == "button") && doc.attr(start, "name").is_some() {
            let n = doc.attr(start, "name").unwrap_or_default().to_string();
            let v = doc.attr(start, "value").unwrap_or("").to_string();
            if !pairs.iter().any(|(k, _)| *k == n) {
                pairs.push((n, v));
            }
        }
    }
    let body = pairs
        .iter()
        .map(|(k, v)| format!("{}={}", urlencode(k), urlencode(v)))
        .collect::<Vec<_>>()
        .join("&");
    Some((action, method, body))
}

/// 从网址或本地文件加载一个页面：抓取 → 解析 → 样式表 → 跑脚本 → 收集监听
pub(crate) fn load_page(target: &str, o: &Opts) -> Result<Page, String> {
    let profile = std::env::var("PRISM_PROFILE").is_ok();
    let t0 = Instant::now();
    let (source, base_url, base_dir) = load_source(target)?;
    if profile { eprintln!("[prof] 抓取 HTML {:?}", t0.elapsed()); }
    let mut doc = html::parse(&source);
    if profile { eprintln!("[prof] 解析 HTML {:?}", t0.elapsed()); }
    let (mut sheets, external_css) = main_stylesheets(&doc, base_url.as_ref(), base_dir.as_deref());
    if profile { eprintln!("[prof] 样式表 {:?}", t0.elapsed()); }
    css::materialize_pseudo(&mut doc, &sheets, o.width);
    if profile { eprintln!("[prof] 伪元素 {:?}", t0.elapsed()); }
    let mut listeners: Vec<js::Listener> = Vec::new();
    let mut logs = 0usize;
    let mut errors = 0usize;
    if o.scripts {
        let scripts = collect_scripts(&doc, base_url.as_ref(), base_dir.as_deref());
        if !scripts.is_empty() {
            let mut host = DocHost { doc: &mut doc, logs: Vec::new(), errors: Vec::new() };
            {
                let mut it = js::Interp::new(&mut host);
                for src in &scripts {
                    it.run_script(src);
                }
                listeners = it.listeners.clone();
                errors = it.errors.len();
                for e in &it.errors {
                    eprintln!("[js] 错误: {e}");
                }
            }
            logs = host.logs.len();
            eprintln!(
                "[js] {} 段脚本 / {} 个事件监听 / {} 条日志{}",
                scripts.len(),
                listeners.len(),
                logs,
                if errors == 0 { String::new() } else { format!(" / {errors} 个错误") }
            );
            for l in host.logs.iter().take(20) {
                eprintln!("[js] 日志: {l}");
            }
        }
    }
    if profile { eprintln!("[prof] 脚本 {:?}", t0.elapsed()); }
    let title = doc.document_title().unwrap_or_else(|| target.to_string());
    let src_len = source.len();
    let source = source;
    // 图片在加载期一次解码完（动画 WebP 连全部帧一起登记），后续重绘直接复用
    crate::webp::clear_anims();
    let images = if o.images {
        let dpr = if o.scale > 0.1 { o.scale } else { 1.0 };
        load_images(&doc, base_url.as_ref(), base_dir.as_deref(), o.width, o.height, dpr)
    } else {
        HashMap::new()
    };
    if profile { eprintln!("[prof] 图片 {:?}", t0.elapsed()); }
    let has_anim = crate::webp::has_anim();
    Ok(Page {
        doc,
        sheets,
        listeners,
        base_url,
        base_dir,
        external_css,
        title,
        src_len,
        source,
        logs,
        errors,
        images,
        has_anim,
    })
}

fn run(target: &str, o: &Opts) -> Result<(), String> {
    let wall = Instant::now();
    let Page {
        mut doc,
        sheets,
        listeners,
        base_url,
        base_dir,
        external_css,
        src_len,
        title,
        source: page_source,
        images,
        has_anim,
        ..
    } = load_page(target, o)?;
    let o = Opts { base_url: base_url.clone(), base_dir: base_dir.clone(), ..(*o).clone() };

    if o.dump_dom {
        let mut s = String::new();
        doc.serialize(doc.root(), 0, &mut s);
        println!("{s}");
    }
    if o.text {
        let body = doc.find_tag("body").unwrap_or_else(|| doc.root());
        println!("{}", doc.text_content(body));
    }

    // 交互自测：不开窗口，直接按脚本灌事件（两个平台的会话逻辑完全一样）
    if std::env::var("PRISM_SELFTEST").is_ok() {
        let page = Page {
            doc,
            sheets,
            listeners,
            base_url: o.base_url.clone(),
            base_dir: o.base_dir.clone(),
            external_css,
            title,
            src_len,
            source: page_source,
            logs: 0,
            errors: 0,
            images,
            has_anim,
        };
        return session::selftest(page, target.to_string(), &o);
    }

    // 真实窗口模式：交给 window 模块（多标签页 / 历史栈 / 滚动条都在里面）
    if o.gui {
        let page = Page {
            doc,
            sheets,
            listeners,
            base_url: o.base_url.clone(),
            base_dir: o.base_dir.clone(),
            external_css,
            title,
            src_len,
            source: page_source,
            logs: 0,
            errors: 0,
            images,
            has_anim,
        };
        #[cfg(target_os = "linux")]
        {
            return window::run_window(page, target.to_string(), &o);
        }
        #[cfg(target_os = "macos")]
        {
            return window_mac::run_window(page, target.to_string(), &o);
        }
        #[cfg(not(any(target_os = "linux", target_os = "macos")))]
        {
            let _ = page;
            return Err("这个平台的窗口后端还没写".into());
        }
    }

    let mut js_notes: Vec<String> = Vec::new();
    let mut js_errors: Vec<String> = Vec::new();
    let (mut rendered, images) = render_page_loaded(&doc, &sheets, &o, &images)?;
    let mut clicked = None;

    // 交互：在指定点按下鼠标左键 → 逐层冒泡派发 click → 重新渲染
    if let Some((cx, cy)) = o.click {
        let path = hit_path(&rendered.root, &doc, cx, cy);
        if path.is_empty() {
            eprintln!("[js] 点击 ({cx:.0},{cy:.0}) 没有命中任何元素");
        } else {
            let target = path[0];
            eprintln!(
                "[js] 点击 ({cx:.0},{cy:.0}) 命中 <{}> #{target}，冒泡链 {} 层",
                doc.tag(target).unwrap_or("?"),
                path.len()
            );
            let mut host = DocHost { doc: &mut doc, logs: Vec::new(), errors: Vec::new() };
            {
                let mut it = js::Interp::new(&mut host);
                it.listeners = listeners.clone();
                it.dispatch(target, "click", &path);
                js_errors.extend(it.errors.clone());
                js_notes.extend(host.logs.clone());
            }
            for l in host.logs.iter() {
                eprintln!("[js] 日志: {l}");
            }
            let (r2, _) = render_page_loaded(&doc, &sheets, &o, &images)?;
            clicked = Some((cx, cy));
            rendered = r2;
        }
    }

    let bmp = &rendered.bmp;
    let root = &rendered.root;
    let fonts = &mut rendered.fonts;
    let doc_height = rendered.doc_height;
    let images = images;

    let t_png = Instant::now();
    let bytes = png::encode_parallel(bmp, o.threads);
    std::fs::write(&o.out, &bytes).map_err(|e| format!("写出 {} 失败: {e}", o.out))?;
    let png_ms = t_png.elapsed();

    if o.dump_layout {
        let mut s = String::new();
        layout::dump(root, &doc, 0, &mut s);
        println!("{s}");
    }

    if o.stats {
        let (els, texts, _) = dom::count_nodes(&doc);
        println!("Prism 1.0 / Onyx 引擎 —— 自研内核指标");
        println!("  页面        : {target}");
        println!("  标题        : {}", doc.document_title().unwrap_or_else(|| "(无)".into()));
        println!("  源码        : {} 字节", src_len);
        println!("  DOM         : {els} 元素 / {texts} 文本节点");
        println!(
            "  样式表      : {} 张（外部 {} 张 + UA 1 张）/ {} 条规则",
            sheets.len(),
            external_css,
            sheets.iter().map(|s| s.rules.len()).sum::<usize>()
        );
        println!(
            "  盒子        : {} 个 / 行盒 {} 行",
            rendered.boxes, rendered.lines
        );
        println!("  文档高度    : {doc_height:.0} px（视口 {:.0}×{:.0}）", o.width, o.height);
        println!("  图片        : {} 张已解码", images.len());
        println!(
            "  脚本        : {} / {} 个监听 / {} 条日志 / {} 个错误",
            if o.scripts { "已执行" } else { "跳过（--no-scripts）" },
            listeners.len(),
            js_notes.len(),
            js_errors.len()
        );
        if let Some((cx, cy)) = clicked {
            println!("  交互        : 在 ({cx:.0},{cy:.0}) 点过一次，已按点击后的 DOM 重绘");
        }
        if o.threads > 1 {
            println!("  并行        : {0} 线程分带绘制 / 多块压缩", o.threads);
        } else {
            println!("  字形缓存    : {} 个", fonts.cache_len());
        }
        println!(
            "  耗时        : 样式 {:?} / 布局 {:?} / 绘制 {:?} / 编码 {:?} / 总计 {:?}",
            rendered.style_ms,
            rendered.layout_ms,
            rendered.paint_ms,
            png_ms,
            wall.elapsed()
        );
        println!("  输出        : {}（{} KB）", o.out, bytes.len() / 1024);
    } else {
        eprintln!(
            "已渲染 {target} → {} ({doc_height:.0} px 高, {} KB)",
            o.out,
            bytes.len() / 1024
        );
    }
    Ok(())
}

// ------------------------------------------------------------- JS ↔ DOM 桥

/// 把 JS 的 DOM 操作翻译成对 Doc 的增删改
pub(crate) struct DocHost<'a> {
    pub doc: &'a mut Doc,
    pub logs: Vec<String>,
    pub errors: Vec<String>,
}

/// 简单选择器的单段匹配：`tag`、`#id`、`.class` 及其组合
fn matches_simple(doc: &Doc, id: NodeId, part: &str) -> bool {
    if !doc.is_element(id) {
        return false;
    }
    if part == "*" {
        return true;
    }
    let tag_end = part.find(['#', '.']).unwrap_or(part.len());
    let tag = &part[..tag_end];
    if !tag.is_empty() && !tag.eq_ignore_ascii_case(doc.tag(id).unwrap_or("")) {
        return false;
    }
    let bytes: Vec<char> = part.chars().collect();
    let mut i = tag_end;
    while i < bytes.len() {
        let kind = bytes[i];
        i += 1;
        let st = i;
        while i < bytes.len() && bytes[i] != '#' && bytes[i] != '.' {
            i += 1;
        }
        let val: String = bytes[st..i].iter().collect();
        match kind {
            '#' => {
                if doc.attr(id, "id") != Some(val.as_str()) {
                    return false;
                }
            }
            '.' => {
                if !doc.classes(id).contains(&val.as_str()) {
                    return false;
                }
            }
            _ => {}
        }
    }
    true
}

fn descendants(doc: &Doc, root: NodeId) -> Vec<NodeId> {
    let mut out = Vec::new();
    let mut stack = vec![root];
    while let Some(id) = stack.pop() {
        for &c in doc.children(id).iter().rev() {
            stack.push(c);
            out.push(c);
        }
    }
    out
}

fn select_nodes(doc: &Doc, selector: &str, scope: Option<NodeId>) -> Vec<NodeId> {
    let parts: Vec<&str> = selector.split_whitespace().collect();
    if parts.is_empty() {
        return Vec::new();
    }
    let mut cur = vec![scope.unwrap_or_else(|| doc.root())];
    for part in parts {
        let mut next = Vec::new();
        for &base in &cur {
            for d in descendants(doc, base) {
                if matches_simple(doc, d, part) {
                    next.push(d);
                }
            }
        }
        next.sort_unstable();
        next.dedup();
        cur = next;
        if cur.is_empty() {
            break;
        }
    }
    cur.sort_unstable();
    cur.dedup();
    cur
}

impl<'a> js::JsHost for DocHost<'a> {
    fn select(&mut self, selector: &str) -> Vec<usize> {
        select_nodes(self.doc, selector, None)
    }
    fn get_attr(&self, node: usize, name: &str) -> Option<String> {
        self.doc.attr(node, name).map(|s| s.to_string())
    }
    fn set_attr(&mut self, node: usize, name: &str, value: &str) {
        self.doc.set_attr(node, name, value);
    }
    fn get_text(&self, node: usize) -> String {
        self.doc.text_content(node)
    }
    fn set_text(&mut self, node: usize, text: &str) {
        for c in self.doc.children(node).to_vec() {
            self.doc.detach(c);
        }
        if !text.is_empty() {
            self.doc.append_text(node, text);
        }
    }
    fn set_html(&mut self, node: usize, html: &str) {
        if !html.contains('<') {
            return self.set_text(node, html);
        }
        let frag = html::parse(&format!("<body>{html}</body>"));
        let Some(body) = frag.find_tag("body") else { return };
        for c in self.doc.children(node).to_vec() {
            self.doc.detach(c);
        }
        copy_children(&frag, body, self.doc, node);
    }
    fn style_set(&mut self, node: usize, prop: &str, value: &str) {
        // 直接改写内联 style 属性，下轮样式计算就会读到新值
        let cur = self.doc.attr(node, "style").unwrap_or("").to_string();
        let mut parts: Vec<String> = Vec::new();
        for decl in cur.split(';') {
            let decl = decl.trim();
            if decl.is_empty() {
                continue;
            }
            let key = decl.split(':').next().unwrap_or("").trim().to_ascii_lowercase();
            if key == prop.to_ascii_lowercase() {
                continue;
            }
            parts.push(decl.to_string());
        }
        if !value.trim().is_empty() {
            parts.push(format!("{prop}: {value}"));
        }
        let joined = parts.join("; ");
        self.doc.set_attr(node, "style", &joined);
    }
    fn style_get(&self, node: usize, prop: &str) -> String {
        let cur = self.doc.attr(node, "style").unwrap_or("");
        for decl in cur.split(';') {
            let mut kv = decl.splitn(2, ':');
            let k = kv.next().unwrap_or("").trim().to_ascii_lowercase();
            if k == prop.to_ascii_lowercase() {
                return kv.next().unwrap_or("").trim().to_string();
            }
        }
        String::new()
    }
    fn tag(&self, node: usize) -> String {
        self.doc.tag(node).unwrap_or("").to_string()
    }
    fn log(&mut self, msg: &str) {
        self.logs.push(msg.to_string());
    }
    fn fail(&mut self, msg: &str) {
        self.errors.push(msg.to_string());
    }
}

/// 把 src 文档中某个节点的子结构深拷贝到 dst 的 parent 下
fn copy_children(src: &Doc, from: NodeId, dst: &mut Doc, to: NodeId) {
    for &c in src.children(from) {
        if let Some(t) = src.text(c) {
            let t = t.to_string();
            dst.append_text(to, &t);
        } else if let Some(tag) = src.tag(c) {
            let tag = tag.to_string();
            let id = dst.create(dom::NodeKind::Element(dom::Element {
                name: tag.clone(),
                attrs: src.element_attrs(c).to_vec(),
            }));
            dst.append(to, id);
            copy_children(src, c, dst, id);
        }
    }
}

/// 收集页面里的脚本：内联文本 + 外部 src
fn collect_scripts(doc: &Doc, base: Option<&Url>, dir: Option<&Path>) -> Vec<String> {
    // 先把外链脚本地址收集出来并发抓取，再按文档顺序与内联脚本拼回去
    let mut items: Vec<Result<String, (String, Asset)>> = Vec::new();
    let mut assets: Vec<Asset> = Vec::new();
    let mut asset_slots: Vec<usize> = Vec::new();
    for id in elements_with_tag(doc, "script") {
        if let Some(t) = doc.attr(id, "type") {
            let t = t.trim().to_ascii_lowercase();
            if !t.is_empty() && !t.contains("javascript") && !t.contains("ecmascript") {
                continue;
            }
        }
        if let Some(src) = doc.attr(id, "src") {
            if let Some(asset) = resolve_asset(base, dir, src) {
                let slot = assets.len();
                assets.push(asset);
                asset_slots.push(slot);
                items.push(Err((src.to_string(), Asset::File(PathBuf::new()))));
            }
            continue;
        }
        let text = doc.own_text(id);
        if !text.trim().is_empty() {
            items.push(Ok(text));
        }
    }
    let fetched = fetch_all(&assets, 6);
    let mut out = Vec::new();
    let mut slot_iter = asset_slots.into_iter();
    for item in items {
        match item {
            Ok(text) => out.push(text),
            Err((src, _)) => {
                let slot = slot_iter.next().unwrap_or(usize::MAX);
                match fetched.get(slot) {
                    Some(Ok(b)) => out.push(String::from_utf8_lossy(b).to_string()),
                    Some(Err(e)) => eprintln!("[js] {src}: {e}"),
                    None => eprintln!("[js] {src}: 未抓取"),
                }
            }
        }
    }
    out
}

/// 点击命中的节点链：从最深的盒子上溯到 <html>，用于事件冒泡
pub(crate) fn hit_path(root: &layout::LayoutBox, doc: &Doc, x: f32, y: f32) -> Vec<NodeId> {
    fn walk(b: &layout::LayoutBox, x: f32, y: f32, best: &mut Option<(f32, NodeId)>) {
        let r = b.border_box();
        let inside = x >= r.x && x < r.right() && y >= r.y && y < r.bottom();
        if !inside {
            return;
        }
        if let Some(n) = b.node {
            // 面积越小越"深"
            let area = r.w * r.h;
            if best.map(|(a, _)| area <= a).unwrap_or(true) {
                *best = Some((area, n));
            }
        }
        for f in &b.children {
            if let layout::Flow::Box(c) = f {
                walk(c, x, y, best);
            }
        }
    }
    // 行内文本 / 行内元素没有自己的盒，得单独扫行盒里的 run
    fn walk_runs(
        b: &layout::LayoutBox,
        x: f32,
        y: f32,
        best: &mut Option<(f32, NodeId)>,
    ) {
        let r = b.border_box();
        if x < r.x || x >= r.right() || y < r.y || y >= r.bottom() {
            return;
        }
        for f in &b.children {
            match f {
                layout::Flow::Line(line) => {
                    if y < line.y || y >= line.y + line.height {
                        continue;
                    }
                    for run in &line.runs {
                        if x >= run.x && x < run.x + run.width {
                            if let Some(n) = run.node {
                                // 用 run 宽度当作"深度"，越小越精确
                                if best.map(|(a, _)| run.width <= a).unwrap_or(true) {
                                    *best = Some((run.width, n));
                                }
                            }
                        }
                    }
                }
                layout::Flow::Box(c) => walk_runs(c, x, y, best),
                _ => {}
            }
        }
    }
    let mut best = None;
    walk(root, x, y, &mut best);
    let mut best_run: Option<(f32, NodeId)> = None;
    walk_runs(root, x, y, &mut best_run);
    // 行盒命中优先：它是页面上最"贴近"用户看到的那一行字的东西
    let node = match (best_run, best) {
        (Some((_, n)), _) => n,
        (None, Some((_, n))) => n,
        (None, None) => return Vec::new(),
    };
    let mut path = Vec::new();
    let mut cur = Some(node);
    while let Some(n) = cur {
        if doc.is_element(n) {
            path.push(n);
        }
        cur = doc.nodes[n].parent;
    }
    path
}

#[cfg(test)]
mod form_tests {
    use super::*;
    use crate::html;

    #[test]
    fn form_collects_fields() {
        let doc = html::parse(
            "<html><body><form action='/search' method='get'>\
             <input name='q' value='rust lang'>\
             <input name='page' type='hidden' value='2'>\
             <input name='skip' type='checkbox' value='1'>\
             <input name='yes' type='checkbox' checked value='1'>\
             <input type='submit' value='go'>\
             <textarea name='note'>hi there</textarea>\
             <select name='sort'><option value='a'>A</option><option selected value='b'>B</option></select>\
             </form></body></html>",
        );
        let form = doc.find_tag("form").unwrap();
        let (action, method, body) = form_submit(&doc, form).unwrap();
        assert_eq!(action, "/search");
        assert_eq!(method, "get");
        // 字段按 DOM 顺序、未勾选的 checkbox 被跳过、textarea/select 都进查询串
        assert_eq!(
            body,
            "q=rust+lang&page=2&yes=1&note=hi+there&sort=b"
        );
    }

    #[test]
    fn submit_control_detection() {
        let doc = html::parse(
            "<html><body><form><input type='submit' id='s'><input type='text' id='t'>\
             <button id='b'>go</button><button type='button' id='x'>no</button></form></body></html>",
        );
        let mut hit = Vec::new();
        for (id, node) in doc.nodes.iter().enumerate() {
            if let Some(name) = doc.attr(id, "id") {
                hit.push((name.to_string(), is_submit_control(&doc, id)));
                let _ = node;
            }
        }
        let get = |k: &str| hit.iter().find(|(n, _)| n == k).map(|(_, v)| *v).unwrap();
        assert!(get("s"));
        assert!(!get("t"));
        assert!(get("b"));
        assert!(!get("x"));
    }
}

#[cfg(test)]
mod render_race_tests {
    use super::*;

    fn opts(threads: usize) -> Opts {
        Opts {
            width: 900.0,
            height: 700.0,
            out: String::new(),
            scroll: 0.0,
            dump_dom: false,
            dump_layout: false,
            stats: false,
            threads,
            text: false,
            images: false,
            click: None,
            scripts: false,
            base_url: None,
            base_dir: None,
            gui: false,
            scale: 1.0,
        }
    }

    fn start_page() -> Page {
        let html = start_page_html();
        let mut doc = html::parse(&html);
        let (sheets, external_css) = main_stylesheets(&doc, None, None);
        css::materialize_pseudo(&mut doc, &sheets, 1200.0);
        Page {
            doc,
            sheets,
            listeners: Vec::new(),
            base_url: None,
            base_dir: None,
            external_css,
            title: "Prism".to_string(),
            src_len: html.len(),
            source: html,
            logs: 0,
            errors: 0,
            images: HashMap::new(),
            has_anim: false,
        }
    }

    /// 回归：模拟真实窗口会话（Retina scale=2、多线程绘制、合成画布、chrome 绘制），
    /// 鼠标在起始页上横扫一遍触发 hover 重绘；旧版会在这里堆损坏崩溃。
    #[test]
    fn gui_session_hover_start_page_stable() {
        let o = Opts { width: 1200.0, height: 900.0, scale: 2.0, ..opts(8) };
        let mut s = crate::session::Session::new(start_page(), "prism://start".into(), &o);
        s.render().unwrap();
        for (i, y) in (80..1500).step_by(14).enumerate() {
            for x in [130.0f32, 320.0, 560.0, 820.0] {
                s.handle(crate::session::Ev::MouseMove(x, y as f32)).unwrap();
                s.render().unwrap();
                if i % 8 == 0 {
                    let b = s.canvas().expect("画布");
                    assert_eq!(b.w, 2400);
                }
            }
        }
    }

    /// 回归：大量列表项 × 多线程绘制会放大跨线程样式克隆的引用计数竞态。
    /// 旧版 vars 用 Rc 时这里会以 SIGTRAP（libmalloc 堆损坏）崩溃；改成 Arc 后稳定通过。
    #[test]
    fn rc_stress_many_markers() {
        let mut html = String::from("<html><body><ul>");
        for i in 0..80 {
            html.push_str(&format!("<li>item {i} <b>bold</b></li>"));
        }
        html.push_str("</ul></body></html>");
        let doc = html::parse(&html);
        let (sheets, _) = main_stylesheets(&doc, None, None);
        let o = Opts { width: 1200.0, height: 900.0, scale: 2.0, ..opts(8) };
        let li = doc.find_tag("li").unwrap();
        let path = vec![li];
        for i in 0..40 {
            let (r, _) = render_page_hover(&doc, &sheets, &o, &path, 1.0 + i as f32).unwrap();
            assert_eq!(r.bmp.w, 2400);
        }
    }

    /// 对起始页每个元素都 hover 一遍（含 <li> 里的 <b>、卡片 div 等），多线程 + Retina。
    #[test]
    fn hover_every_start_page_node() {
        let html = start_page_html();
        let doc = html::parse(&html);
        let (sheets, _) = main_stylesheets(&doc, None, None);
        let o = Opts { width: 1200.0, height: 900.0, scale: 2.0, ..opts(8) };
        let mut nodes = Vec::new();
        for id in 0..doc.nodes.len() {
            if doc.tag(id).is_some() {
                let mut path = Vec::new();
                let mut cur = Some(id);
                while let Some(c) = cur {
                    path.push(c);
                    cur = doc.nodes[c].parent;
                }
                nodes.push(path);
            }
        }
        assert!(nodes.len() > 8);
        for round in 0..3 {
            for path in &nodes {
                let (r, _) = render_page_hover(&doc, &sheets, &o, path, 30.0 + round as f32 * 100.0).unwrap();
                assert_eq!(r.bmp.w, 2400);
            }
        }
    }

    /// 回归：起始页含 <ul><li>，多线程绘制时每个线程都会 clone 列表项的 ComputedStyle。
    /// 其 `vars` 曾用 Rc，跨线程 clone 会把引用计数写坏，导致堆损坏、hover 时崩溃。
    /// 现在 vars 改为 Arc，多线程 hover 绘制应稳定并与单线程结果一致。
    #[test]
    fn hover_parallel_paint_stable_with_list_markers() {
        let doc = html::parse(&start_page_html());
        let (sheets, _) = main_stylesheets(&doc, None, None);
        let (r0, _) = render_page(&doc, &sheets, &opts(8)).unwrap();
        let mut pts = Vec::new();
        fn find_li(b: &layout::LayoutBox, doc: &Doc, out: &mut Vec<(f32, f32)>) {
            if let Some(n) = b.node {
                if doc.tag(n) == Some("li") {
                    let r = b.border_box();
                    out.push((r.x + r.w * 0.5, r.y + r.h * 0.5));
                }
            }
            for f in &b.children {
                if let layout::Flow::Box(c) = f {
                    find_li(c, doc, out);
                }
            }
        }
        find_li(&r0.root, &doc, &mut pts);
        assert!(!pts.is_empty(), "起始页应能布局出列表项");
        let path = hit_path(&r0.root, &doc, pts[0].0, pts[0].1);
        assert!(!path.is_empty(), "列表项上应能命中 hover 路径");
        let (base, _) = render_page_hover(&doc, &sheets, &opts(1), &path, 60.0).unwrap();
        for i in 0..24 {
            let (r, _) = render_page_hover(
                &doc,
                &sheets,
                &opts(8),
                &path,
                40.0 + i as f32 * 15.0,
            )
            .unwrap();
            assert_eq!(r.bmp.w, base.bmp.w);
            assert_eq!(r.bmp.data.len(), base.bmp.data.len());
            assert_eq!(r.bmp.data, base.bmp.data, "第 {i} 轮多线程 hover 绘制与单线程不一致");
        }
    }
}
