//! Prism Browser —— 基于 Onyx 引擎的纯 Rust 自研浏览器（渲染内核 + 网络层 + 字体光栅）。
//!
//! 流水线：抓取 → HTML 解析 → CSS 层叠 → 布局 → 绘制 → PNG

mod a11y;
#[cfg(target_os = "linux")]
mod a11y_atspi;
mod canvas;
mod clipboard;
mod css;
mod deflate;
mod dom;
mod font;
mod fontweb;
mod gif;
mod js;
mod jsmod;
mod html;
#[cfg(feature = "tls")]
mod hpack_tables;
#[cfg(feature = "tls")]
mod http3;
mod http2;
mod jpeg;
mod cff;
mod layout;
mod extensions;
mod extwe;
mod vidnative;
mod varfont;
mod media;
mod net;
mod paint;
mod passwords;
mod update;
mod pkg;
mod png;
mod style;
mod sw;
mod svg;
mod session;
mod url;
mod vp8;
mod webgl;
mod webp;
#[cfg(target_os = "linux")]
mod window;
#[cfg(target_os = "windows")]
mod window_win;
mod imgmore;
/// macOS 上把系统解不了的格式交给 ImageIO（WebP 有损等）
#[cfg(target_os = "macos")]
mod imageio;
#[cfg(target_os = "macos")]
mod window_mac;
/// P12：macOS 读屏桥（NSAccessibility / VoiceOver）
#[cfg(target_os = "macos")]
mod a11y_mac;
/// P12：Windows 读屏桥（UI Automation / Narrator）
#[cfg(target_os = "windows")]
mod a11y_uia;

/// 测试间共享进程全局状态（环境变量 / 无痕开关 / Cookie 罐）的串行锁。
#[cfg(test)]
pub(crate) static TEST_GLOBAL_LOCK: std::sync::Mutex<()> = std::sync::Mutex::new(());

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
         --gui              开一个真实窗口显示（需 X11 / Win32），可点击交互\n  \
         --private          以无痕模式启动（不写 Cookie / 会话 / 密码 / localStorage）\n  \
         --a11y             打印无障碍树 JSON（角色/名称/值/状态/子节点）\n  \
         --check-update     检查 GitHub Release 是否有新版本\n\
         --update           检查并自动下载安装更新（替换当前可执行文件）\n  \
         \n\
         分发（引擎自己打包自己，不借助 dpkg-deb / xar / tar）:\n  \
         --make-deb <out.deb>     生成 Debian 安装包\n  \
         --make-pkg <out.pkg>     生成 macOS flat package（xar + cpio.gz）\n  \
         --bom <bom>              配合 --make-pkg：把 mkbom 生成的 Bom 一起打进包（macOS 上不给会自动生成）\n  \
         --make-tar <out.tar.gz>  生成便携包（含 install.sh / .desktop / 图标）\n  \
         --make-win <out.zip>     生成 Windows 便携包（prism.exe / 图标 / 安装脚本）\n  \
         --binary <file>          配合 --make-*：指定要打包的二进制（跨架构打包用）\n  \
         --arch <arch>            配合 --make-deb/--make-win：指定目标架构（amd64/arm64/x86_64）\n  \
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
        "--make-win" => "prism-windows.zip".to_string(),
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
    let binary_arg = args
        .windows(2)
        .find(|w| w[0] == "--binary")
        .and_then(|w| w.get(1))
        .cloned();
    let binary = if let Some(p) = binary_arg {
        match std::fs::read(&p) {
            Ok(b) => b,
            Err(e) => {
                eprintln!("读不到 {p}: {e}");
                return;
            }
        }
    } else {
        let me = std::env::current_exe().unwrap_or_else(|_| std::path::PathBuf::from("prism"));
        let b = std::fs::read(&me).unwrap_or_default();
        if b.is_empty() {
            eprintln!("读不到当前可执行文件 {:?}", me);
            return;
        }
        b
    };
    let arch_arg = args
        .windows(2)
        .find(|w| w[0] == "--arch")
        .and_then(|w| w.get(1))
        .cloned();
    let deb_arch = match arch_arg.as_deref() {
        Some("amd64") | Some("x86_64") => "amd64",
        Some("arm64") | Some("aarch64") => "arm64",
        Some(other) => other,
        None => pkg::host_deb_arch(),
    };
    let win_arch = match arch_arg.as_deref() {
        Some("amd64") | Some("x86_64") => "x86_64",
        Some("arm64") | Some("aarch64") => "arm64",
        Some(other) => other,
        None => match std::env::consts::ARCH {
            "x86_64" => "x86_64",
            "aarch64" => "arm64",
            other => other,
        },
    };
    if what == "--make-app" {
        match pkg::build_app(std::path::Path::new(&out), &binary, pkg::VERSION) {
            Ok(()) => println!("app -> {out}（{}）", out),
            Err(e) => eprintln!("生成 .app 失败: {e}"),
        }
        return;
    }
    let built = match what {
        "--make-deb" => pkg::build_deb_arch(&binary, pkg::VERSION, deb_arch),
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
        "--make-win" => {
            let readme = std::fs::read_to_string("README.md").unwrap_or_default();
            pkg::build_win_zip(&binary, pkg::VERSION, win_arch, &readme)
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
Linux 上是薄薄一层 X11 FFI，Windows 上是薄薄一层 Win32/GDI FFI。引擎把整帧画成一张 RGBA 位图，窗口只负责「贴上去 + 收键鼠」。</p>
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
    // 没有任何参数 = 被 Finder / 资源管理器双击启动：开窗口看内置起始页
    let bare_launch = args.is_empty();
    #[cfg(target_os = "windows")]
    if bare_launch {
        window_win::hide_console();
    }
    if bare_launch {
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
    if args[0] == "--check-update" {
        let r = update::check_now();
        println!("{}", update::format_result(&r));
        if matches!(r, update::CheckResult::UpdateAvailable { .. }) {
            std::process::exit(2);
        }
        return;
    }
    if args[0] == "--update" {
        let msg = update::download_and_install();
        println!("{msg}");
        if msg.contains("失败") || msg.contains("无法") || msg.contains("没有匹配") {
            std::process::exit(1);
        }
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
            "--private" | "--incognito" => crate::net::set_private_mode(true),
            "--a11y" => std::env::set_var("PRISM_A11Y", "1"),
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

/// P8：按 `run_at` 阶段执行扩展内容脚本（先前导再脚本）
fn run_extension_js(it: &mut js::Interp<'_>, injections: &[crate::extensions::Injection], stage: crate::extensions::RunAt) {
    for inj in injections {
        if inj.run_at != stage || inj.js.trim().is_empty() {
            continue;
        }
        it.set_current_script(Some(crate::extensions::script_url(&inj.id)));
        if !inj.preamble.is_empty() {
            it.run_script(&inj.preamble);
        }
        it.run_script(&inj.js);
    }
}

fn main_stylesheets(doc: &Doc, base: Option<&Url>, dir: Option<&Path>) -> (Vec<Stylesheet>, usize) {
    let mut sheets = vec![Stylesheet::parse_ua(style::UA_CSS)];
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

/// Shadow DOM 内的 <style> 做作用域改写：普通规则加上影子容器祖先约束，
/// `:host` / `:host(.cls)` 改写成宿主元素匹配。
fn scope_shadow_stylesheet(sheet: &mut Stylesheet, scope_id: &str) {
    use css::{Combinator, CompoundSelector, Selector};
    for rule in sheet.rules.iter_mut() {
        let mut out: Vec<Selector> = Vec::new();
        for sel in rule.selectors.iter() {
            let mut sel = sel.clone();
            let is_host = sel.parts.first().map(|p| {
                p.pseudos.iter().any(|x| x == "host" || x.starts_with("host("))
            }).unwrap_or(false);
            if is_host {
                let first = &mut sel.parts[0];
                let mut host_classes: Vec<String> = Vec::new();
                first.pseudos.retain(|p| {
                    if p == "host" { return false; }
                    if let Some(rest) = p.strip_prefix("host(").and_then(|x| x.strip_suffix(')')) {
                        for part in rest.split('.') {
                            let c = part.trim();
                            if !c.is_empty() { host_classes.push(c.to_string()); }
                        }
                        return false;
                    }
                    true
                });
                first.attrs.push(("data-prism-shadow-host".into(), Some(scope_id.to_string())));
                first.classes.extend(host_classes);
                sel.specificity.1 += 1;
            } else {
                let scope = CompoundSelector {
                    attrs: vec![("data-prism-shadow".into(), Some(scope_id.to_string()))],
                    ..Default::default()
                };
                sel.parts.insert(0, scope);
                sel.combinators.insert(0, Combinator::Descendant);
                sel.specificity.1 += 1;
            }
            out.push(sel);
        }
        rule.selectors = out;
    }
}

/// P5：Shadow DOM 槽位投影 —— 把宿主的 light DOM 子节点按 `slot` 名字搬进影子树里的 `<slot>`。
/// 槽位元素上用 `data-prism-assigned-ids` 记录被分配的节点 id（布局只画这些节点；
/// 没有分配时 `<slot>` 渲染自己的 fallback 内容）。`assignedNodes()` / `assignedSlot` /
/// `::slotted()` 都基于这份分配表。
pub(crate) fn project_slots(doc: &mut Doc) {
    let hosts: Vec<NodeId> = (0..doc.nodes.len())
        .filter(|&i| doc.is_element(i) && doc.attr(i, "data-prism-shadow-host").is_some())
        .collect();
    for host in hosts {
        let shadow_root = doc
            .children(host)
            .iter()
            .copied()
            .find(|&c| doc.attr(c, "data-prism-shadow").is_some());
        let Some(root) = shadow_root else { continue };
        let mut slots: Vec<NodeId> = Vec::new();
        collect_shadow_slots(doc, root, &mut slots);
        if slots.is_empty() {
            continue;
        }
        // 候选 light 节点：宿主的直接子节点（影子根除外）+ 之前已经分配过的节点
        let mut candidates: Vec<NodeId> = Vec::new();
        for &c in doc.children(host) {
            if c == root {
                continue;
            }
            candidates.push(c);
        }
        for &slot in &slots {
            if let Some(ids) = doc.attr(slot, "data-prism-assigned-ids").map(|v| v.to_string()) {
                for part in ids.split(',').filter_map(|x| x.trim().parse::<usize>().ok()) {
                    if part < doc.nodes.len() && !candidates.contains(&part) && is_dom_descendant(doc, part, host) {
                        candidates.push(part);
                    }
                }
            }
        }
        // 同名槽位只认第一个
        let mut name_map: Vec<(String, NodeId)> = Vec::new();
        for &slot in &slots {
            let name = doc.attr(slot, "name").unwrap_or("").to_string();
            if !name_map.iter().any(|(n, _)| *n == name) {
                name_map.push((name, slot));
            }
        }
        let mut per_slot: HashMap<NodeId, Vec<NodeId>> = HashMap::new();
        for c in candidates {
            let want = if doc.is_element(c) {
                doc.attr(c, "slot").unwrap_or("").to_string()
            } else {
                String::new()
            };
            if let Some(&(_, slot)) = name_map.iter().find(|(n, _)| *n == want) {
                per_slot.entry(slot).or_default().push(c);
            }
        }
        for &slot in &slots {
            let assigned = per_slot.remove(&slot).unwrap_or_default();
            for &node in &assigned {
                if doc.parent(node) != Some(slot) {
                    doc.detach(node);
                    doc.append(slot, node);
                }
            }
            if assigned.is_empty() {
                doc.remove_attr(slot, "data-prism-assigned-ids");
            } else {
                let ids: Vec<String> = assigned.iter().map(|i| i.to_string()).collect();
                doc.set_attr(slot, "data-prism-assigned-ids", &ids.join(","));
            }
        }
    }
}

fn collect_shadow_slots(doc: &Doc, node: NodeId, out: &mut Vec<NodeId>) {
    for &c in doc.children(node) {
        if doc.attr(c, "data-prism-shadow").is_some() {
            continue; // 嵌套的影子树不归本层
        }
        if doc.tag(c) == Some("slot") {
            out.push(c);
        }
        collect_shadow_slots(doc, c, out);
    }
}

fn is_dom_descendant(doc: &Doc, node: NodeId, anc: NodeId) -> bool {
    let mut cur = doc.parent(node);
    let mut depth = 0;
    while let Some(p) = cur {
        if p == anc {
            return true;
        }
        cur = doc.parent(p);
        depth += 1;
        if depth > 512 {
            break;
        }
    }
    false
}

/// 下载/读取 `@font-face` 声明的字体并注册到字体栈。
///
/// 支持 TrueType/OpenType（`.ttf` / `.otf` / `.ttc`）、WOFF1（自研 sfnt 重建）
/// 与 WOFF2（Brotli 解压后重建），统一经 `fontweb::normalize_font` 规范化。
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
            let Some(asset) = resolve_asset(o.base_url.as_ref(), o.base_dir.as_deref(), &src) else {
                eprintln!("[font-face] 无法解析地址：{src}");
                continue;
            };
            match asset.fetch() {
                Ok(bytes) => match fontweb::normalize_font(bytes).ok().and_then(font::Face::from_bytes) {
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
        let exotic = t.contains("avif") || t.contains("heic") || t.contains("heif") || t.contains("jxl");
        exotic && !cfg!(target_os = "macos") && !crate::imgmore::ffmpeg_available()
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
    // P2：<video poster="..."> 按视频节点 id 预加载封面图（作为媒体控件底图）
    for id in elements_with_tag(doc, "video") {
        if let Some(poster) = doc.attr(id, "poster") {
            let poster = poster.trim();
            if poster.is_empty() { continue; }
            let key = format!("poster:{poster}");
            if let Some(&idx) = key_idx.get(&key) {
                node_key.push((id, idx));
            } else if let Some(asset) = resolve_asset(base, dir, poster) {
                let idx = unique.len();
                key_idx.insert(key.clone(), idx);
                unique.push((key, asset));
                node_key.push((id, idx));
            }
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
    // BMP / ICO / TIFF — 自研解码器
    if bytes.len() >= 2 && &bytes[0..2] == b"BM" {
        return imgmore::decode_bmp(bytes);
    }
    if bytes.len() >= 6 && bytes[0] == 0 && bytes[1] == 0 && (bytes[2] == 1 || bytes[2] == 2) && bytes[3] == 0 {
        return imgmore::decode_ico(bytes);
    }
    if bytes.len() >= 4 && ((&bytes[0..4] == b"II*\0") || (&bytes[0..4] == b"MM\0*")) {
        return imgmore::decode_tiff(bytes);
    }
    // macOS: let the system ImageIO handle additional formats (AVIF / HEIF / other)
    #[cfg(target_os = "macos")]
    if let Some(b) = imageio::decode(bytes) {
        return Ok(b);
    }
    // P4: system ffmpeg fallback (AVIF / HEIF / JPEG XL / other formats) when installed
    if let Some(b) = imgmore::ffmpeg_decode_image(bytes) {
        return Ok(b);
    }
    Err("无法识别的图片格式（支持 PNG / JPEG / GIF / WebP / SVG / BMP / ICO / TIFF；安装 ffmpeg 可扩展 AVIF/HEIF/JXL）".to_string())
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

/// 最近一次 load_page 中带 autoplay 属性的媒体 uid（会话首次激活标签时开始播放）
pub(crate) static media_autoplay: std::sync::Mutex<Vec<String>> = std::sync::Mutex::new(Vec::new());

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
    /// 持久 JS 运行时（全局变量/事件监听/定时器跨事件、跨帧保留）
    pub js: Option<js::JsState>,
    /// P1：加载时的样式表快照（动态 <style> / Shadow DOM <style> 在其上增补）
    pub(crate) base_sheets: Vec<Stylesheet>,
    pub(crate) initial_style_ids: Vec<NodeId>,
    pub(crate) style_sig: Vec<(NodeId, String, String)>,
}

impl Page {
    /// P2：后台标签休眠用的空白页（不持有 DOM / JS / 图片，释放内存）。
    pub fn blank() -> Page {
        Page {
            doc: html::parse("<!doctype html><html><head><title></title></head><body></body></html>"),
            sheets: Vec::new(),
            listeners: Vec::new(),
            base_url: None,
            base_dir: None,
            external_css: 0,
            title: String::new(),
            src_len: 0,
            source: String::new(),
            logs: 0,
            errors: 0,
            images: HashMap::new(),
            has_anim: false,
            js: None,
            base_sheets: Vec::new(),
            initial_style_ids: Vec::new(),
            style_sig: Vec::new(),
        }
    }

    /// P1：动态样式表刷新（JS 插入/修改/删除 <style>、Shadow DOM 内 <style>）
    pub fn refresh_styles(&mut self) -> bool {
        // P5：JS 可能改了 shadow 内容或 light DOM 的 slot 属性，先重算槽位分配
        project_slots(&mut self.doc);
        if self.base_sheets.is_empty() && self.sheets.is_empty() { return false; }
        let mut sig: Vec<(NodeId, String, String)> = Vec::new();
        for id in elements_with_tag(&self.doc, "style") {
            if self.initial_style_ids.contains(&id) { continue; }
            let text = self.doc.own_text(id);
            let mut scope = String::new();
            let mut cur = self.doc.parent(id);
            while let Some(p) = cur {
                if let Some(v) = self.doc.attr(p, "data-prism-shadow") {
                    scope = v.to_string();
                    break;
                }
                cur = self.doc.parent(p);
            }
            sig.push((id, scope, text));
        }
        if sig == self.style_sig { return false; }
        self.style_sig = sig.clone();
        let mut sheets = self.base_sheets.clone();
        let mut order = sheets.iter().flat_map(|s| s.rules.iter().map(|r| r.order)).max().map(|m| m + 1).unwrap_or(0);
        for (_id, scope, text) in &sig {
            if text.trim().is_empty() { continue; }
            let mut sheet = Stylesheet::parse(text);
            if !scope.is_empty() {
                scope_shadow_stylesheet(&mut sheet, scope);
            }
            for r in sheet.rules.iter_mut() {
                r.order = order;
                order += 1;
            }
            sheets.push(sheet);
        }
        self.sheets = sheets;
        true
    }

    /// 在当前页面的持久 JS 运行时里派发一个 DOM 事件；返回是否被 preventDefault
    pub fn js_dispatch(
        &mut self,
        node: usize,
        event: &str,
        path: &[usize],
        extra: Vec<(&str, js::Value)>,
    ) -> bool {
        let Some(state) = self.js.take() else { return false };
        let mut host = DocHost { doc: &mut self.doc, logs: Vec::new(), errors: Vec::new() };
        let (prevented, next_state) = {
            let mut it = js::Interp::with_state(&mut host, state);
            let p = it.dispatch_with(node, event, path, extra);
            it.drain_microtasks();
            it.flush_mutations();
            (p, it.take_state())
        };
        for l in host.logs.iter() {
            eprintln!("[js] 日志: {l}");
        }
        for e in host.errors.iter() {
            eprintln!("[js] 错误: {e}");
        }
        self.js = Some(next_state);
        self.logs += host.logs.len();
        self.errors += host.errors.len();
        prevented
    }

    /// 推进页面 JS 事件循环：执行到期的定时器，返回执行数量
    pub fn js_tick_timers(&mut self, now: Instant) -> usize {
        if self.js.as_ref().map(|s| !s.has_pending_work()).unwrap_or(true) {
            return 0;
        }
        let Some(state) = self.js.take() else { return 0 };
        let mut host = DocHost { doc: &mut self.doc, logs: Vec::new(), errors: Vec::new() };
        let (ran, next_state) = {
            let mut it = js::Interp::with_state(&mut host, state);
            let ws_n = it.flush_ws_events();
            let n = it.flush_due_timers(now, 256) + ws_n;
            it.flush_mutations();
            (n, it.take_state())
        };
        for l in host.logs.iter() {
            eprintln!("[js] 日志: {l}");
        }
        for e in host.errors.iter() {
            eprintln!("[js] 错误: {e}");
        }
        self.js = Some(next_state);
        self.logs += host.logs.len();
        self.errors += host.errors.len();
        ran
    }

    pub fn js_next_timer_due(&self) -> Option<Instant> {
        self.js.as_ref().and_then(|s| s.next_timer_due())
    }

    /// SPA 下 history.pushState/replaceState 改了地址后，会话层读取并同步地址栏
    pub fn take_spa_url(&mut self) -> Option<String> {
        self.js.as_mut().and_then(|s| s.take_spa_url())
    }

    /// 页面脚本执行完后派发 DOMContentLoaded / load 生命周期事件
    pub fn js_fire_load_events(&mut self) {
        if self.js.is_none() { return; }
        let Some(state) = self.js.take() else { return };
        let mut host = DocHost { doc: &mut self.doc, logs: Vec::new(), errors: Vec::new() };
        let next_state = {
            let mut it = js::Interp::with_state(&mut host, state);
            it.fire_load_events();
            it.flush_mutations();
            it.take_state()
        };
        for l in host.logs.iter() { eprintln!("[js] 日志: {l}"); }
        for e in host.errors.iter() { eprintln!("[js] 错误: {e}"); }
        self.js = Some(next_state);
        self.logs += host.logs.len();
        self.errors += host.errors.len();
    }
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

/// 找到表单里已选择文件的 `<input type=file>`（name + 本地绝对路径）
pub(crate) fn form_input_files(doc: &Doc, start: NodeId) -> Vec<(String, String)> {
    let mut cur = Some(start);
    let mut form = None;
    while let Some(id) = cur {
        if doc.tag(id) == Some("form") { form = Some(id); break; }
        cur = doc.nodes[id].parent;
    }
    let Some(form) = form else { return Vec::new() };
    let mut out = Vec::new();
    fn walk(doc: &Doc, id: NodeId, out: &mut Vec<(String, String)>) {
        if doc.tag(id) == Some("input")
            && doc.attr(id, "type").map(|t| t.eq_ignore_ascii_case("file")).unwrap_or(false)
        {
            if let (Some(name), Some(path)) = (doc.attr(id, "name"), doc.attr(id, "data-prism-file")) {
                if !path.is_empty() { out.push((name.to_string(), path.to_string())); }
            }
        }
        for &c in doc.children(id) { walk(doc, c, out); }
    }
    walk(doc, form, &mut out);
    out
}

/// 渲染一个 <iframe> 的内部文档成位图：抓取/解析/样式/布局/绘制都走同一套引擎。
/// 脚本先不执行（跨源 iframe 本来也拿不到父页面 DOM）；失败返回 None，页面留空框。
fn load_iframe_bitmap(
    src: Option<&str>,
    srcdoc: Option<&str>,
    parent_base: Option<&Url>,
    parent_dir: Option<&Path>,
    w: f32,
    h: f32,
    o: &Opts,
) -> Option<Rc<Bitmap>> {
    let (source, base_url, base_dir) = if let Some(doc_html) = srcdoc {
        (
            doc_html.to_string(),
            parent_base.cloned(),
            parent_dir.map(|p| p.to_path_buf()),
        )
    } else {
        let raw = src?.trim();
        if raw.is_empty() || raw == "about:blank" || raw.starts_with("javascript:") {
            return None;
        }
        let target = if raw.starts_with("http://") || raw.starts_with("https://") {
            raw.to_string()
        } else if raw.starts_with("//") {
            let scheme = parent_base.map(|u| u.scheme.as_str()).unwrap_or("https");
            format!("{scheme}:{raw}")
        } else if let Some(b) = parent_base {
            b.resolve(raw)?.display()
        } else if let Some(d) = parent_dir {
            d.join(raw).to_string_lossy().to_string()
        } else {
            return None;
        };
        match load_source(&target) {
            Ok(v) => v,
            Err(e) => {
                eprintln!("[iframe] 加载失败 {raw}: {e}");
                return None;
            }
        }
    };
    if std::env::var("PRISM_PROFILE").is_ok() {
        eprintln!("[iframe] 渲染 {}x{} src={:?}", w, h, src.unwrap_or("srcdoc"));
    }
    let mut doc = html::parse(&source);
    let (sheets, _) = main_stylesheets(&doc, base_url.as_ref(), base_dir.as_deref());
    css::materialize_pseudo(&mut doc, &sheets, w);
    let dpr = if o.scale > 0.1 { o.scale } else { 1.0 };
    let images = if o.images {
        load_images(&doc, base_url.as_ref(), base_dir.as_deref(), w, h, dpr)
    } else {
        HashMap::new()
    };
    let mut inner = o.clone();
    inner.width = w;
    inner.height = h;
    inner.scroll = 0.0;
    inner.scripts = false;
    inner.gui = false;
    inner.click = None;
    inner.base_url = base_url;
    inner.base_dir = base_dir;
    inner.images = true; // 图片表已经按 o.images 加载好；空表时也只是占位
    match render_page_loaded(&doc, &sheets, &inner, &images) {
        Ok((r, _)) => Some(Rc::new(r.bmp)),
        Err(e) => {
            eprintln!("[iframe] 渲染失败: {e}");
            None
        }
    }
}

/// 加载页面里的所有 <iframe>（最多 8 个，避免恶意页面无限嵌套拖死加载）
fn load_iframes(
    doc: &Doc,
    base: Option<&Url>,
    dir: Option<&Path>,
    o: &Opts,
) -> HashMap<NodeId, Rc<Bitmap>> {
    let mut out = HashMap::new();
    for id in elements_with_tag(doc, "iframe").into_iter().take(8) {
        let aw = doc.attr(id, "width").and_then(|v| v.trim().parse::<f32>().ok()).unwrap_or(300.0).clamp(1.0, 2000.0);
        let ah = doc.attr(id, "height").and_then(|v| v.trim().parse::<f32>().ok()).unwrap_or(150.0).clamp(1.0, 2000.0);
        if let Some(bmp) = load_iframe_bitmap(
            doc.attr(id, "src"),
            doc.attr(id, "srcdoc"),
            base,
            dir,
            aw,
            ah,
            o,
        ) {
            out.insert(id, bmp);
        }
    }
    out
}

/// 从网址或本地文件加载一个页面：抓取 → 解析 → 样式表 → 跑脚本 → 收集监听
pub(crate) fn load_page(target: &str, o: &Opts) -> Result<Page, String> {
    js::reset_dom_objects();
    let profile = std::env::var("PRISM_PROFILE").is_ok();
    let t0 = Instant::now();
    let (source, base_url, base_dir) = load_source(target)?;
    js::set_page_url(&base_url.as_ref().map(|u| format!("{}://{}:{}{}{}", u.scheme, u.host, u.port, u.path, u.query)).unwrap_or_else(|| target.to_string()));
    if profile { eprintln!("[prof] 抓取 HTML {:?}", t0.elapsed()); }
    let mut doc = html::parse(&source);
    if profile { eprintln!("[prof] 解析 HTML {:?}", t0.elapsed()); }
    let page_url = base_url.as_ref().map(|u| format!("{}://{}:{}{}{}", u.scheme, u.host, u.port, u.path, u.query)).unwrap_or_else(|| target.to_string());
    // P2：密码管理器自动填充（在页面脚本执行前填好，脚本也能读到值）
    if let Some(u) = base_url.as_ref() {
        if crate::passwords::autofill_doc(&mut doc, &u.host) > 0 && profile {
            eprintln!("[prof] 密码自动填充完成 {:?}", t0.elapsed());
        }
    }
    // P2：扩展内容脚本的 CSS 样式在样式计算前注入
    let injections = crate::extensions::injections_for(&page_url);
    crate::extensions::inject_css(&mut doc, &injections);
    // P2：注册 audio/video 媒体元素（分配 uid + 探测本地 WAV 时长）
    media_autoplay.lock().unwrap().clear();
    for tag in ["audio", "video"] {
        for id in elements_with_tag(&doc, tag) {
            let src = doc.attr(id, "src").unwrap_or("").to_string();
            let path = if src.starts_with("http://") || src.starts_with("https://") || src.starts_with("data:") {
                None
            } else if let Some(p) = src.strip_prefix("file://") {
                let p = std::path::PathBuf::from(p.split(['?', '#']).next().unwrap_or(p));
                if p.exists() { Some(p) } else { None }
            } else if !src.is_empty() {
                let p = std::path::PathBuf::from(&src);
                if p.is_absolute() && p.exists() { Some(p) }
                else if let Some(ref dir) = base_dir { let c = dir.join(&src); if c.exists() { Some(c) } else { None } }
                else { None }
            } else if tag == "source" { None } else { None };
            let uid = crate::media::register(tag, &src, path);
            doc.set_attr(id, "data-prism-media-uid", &uid);
            let looped = doc.attr(id, "loop").is_some();
            let muted = doc.attr(id, "muted").is_some();
            let autoplay = doc.attr(id, "autoplay").is_some();
            crate::media::set_options(&uid, looped, muted, autoplay);
            if let Some(v) = doc.attr(id, "data-prism-volume") { if let Ok(n) = v.parse::<f64>() { crate::media::set_volume(&uid, n); } }
            if autoplay { media_autoplay.lock().unwrap().push(uid); }
        }
    }
    let (mut sheets, external_css) = main_stylesheets(&doc, base_url.as_ref(), base_dir.as_deref());
    let initial_style_ids = elements_with_tag(&doc, "style");
    let base_sheets = sheets.clone();
    if profile { eprintln!("[prof] 样式表 {:?}", t0.elapsed()); }
    css::materialize_pseudo(&mut doc, &sheets, o.width);
    if profile { eprintln!("[prof] 伪元素 {:?}", t0.elapsed()); }
    let mut listeners: Vec<js::Listener> = Vec::new();
    let mut logs = 0usize;
    let mut errors = 0usize;
    let mut js_state: Option<js::JsState> = None;
    if o.scripts {
        let scripts = collect_scripts(&doc, base_url.as_ref(), base_dir.as_deref());
        let mut host = DocHost { doc: &mut doc, logs: Vec::new(), errors: Vec::new() };
        {
            let mut it = js::Interp::new(&mut host);
            it.base_url = base_url.as_ref().map(|u| format!("{}://{}:{}{}{}", u.scheme, u.host, u.port, u.path, u.query));
            // P8：document_start 的内容脚本先于页面脚本执行
            run_extension_js(&mut it, &injections, crate::extensions::RunAt::DocumentStart);
            for (src, url, is_module) in &scripts {
                if *is_module {
                    it.set_current_script(None);
                    it.run_module(src, url.as_deref());
                } else {
                    it.set_current_script(url.clone());
                    it.run_script(src);
                }
            }
            // P8：document_end（以及旧式平铺 manifest）的内容脚本：页面脚本之后、load 之前
            run_extension_js(&mut it, &injections, crate::extensions::RunAt::DocumentEnd);
            // 解析/脚本执行完毕 → 派发 DOMContentLoaded / load，再跑 document_idle 内容脚本与 0ms 定时器
            it.fire_load_events();
            run_extension_js(&mut it, &injections, crate::extensions::RunAt::DocumentIdle);
            it.flush_mutations();
            it.flush_immediate_timers(64);
            listeners = it.listeners.clone();
            errors = it.errors.len();
            for e in &it.errors {
                eprintln!("[js] 错误: {e}");
            }
            let state = it.take_state();
            logs = host.logs.len();
            if !scripts.is_empty() {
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
            js_state = Some(state);
        }
    }
    if profile { eprintln!("[prof] 脚本 {:?}", t0.elapsed()); }
    let title = doc.document_title().unwrap_or_else(|| target.to_string());
    crate::extwe::set_tab_title(&title);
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
    let mut images = images;
    for (id, bmp) in load_iframes(&doc, base_url.as_ref(), base_dir.as_deref(), o) {
        images.insert(id, bmp);
    }
    if profile { eprintln!("[prof] iframe {:?}", t0.elapsed()); }
    let has_anim = crate::webp::has_anim();
    // P5：脚本跑完后做一次 shadow slot 投影，初始渲染就能看到被分配的内容
    project_slots(&mut doc);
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
        js: js_state,
        base_sheets,
        initial_style_ids,
        style_sig: Vec::new(),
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
        js: js_state,
        ..
    } = load_page(target, o)?;
    let o = Opts { base_url: base_url.clone(), base_dir: base_dir.clone(), ..(*o).clone() };
    let base_sheets = sheets.clone();
    let initial_style_ids = elements_with_tag(&doc, "style");

    if std::env::var("PRISM_A11Y").is_ok() {
        println!("{}", a11y::to_json(&a11y::tree(&doc)));
    }
    // P11：Linux AT-SPI 桥调试/测试模式：载入页面后发布无障碍树并常驻等待读屏器查询。
    // PRISM_A11Y_BRIDGE=gui 时跳过这个无窗口模式，改由 --gui 的 Session 每帧发布（P12 起带布局/焦点/编辑）。
    #[cfg(target_os = "linux")]
    if std::env::var("PRISM_A11Y_BRIDGE").map(|v| v != "gui").unwrap_or(false) {
        a11y_atspi::publish(&doc);
        a11y_atspi::serve_forever();
    }
    if o.dump_dom {
        let mut s = String::new();
        doc.serialize(doc.root(), 0, &mut s);
        println!("{s}");
    }
    if std::env::var("PRISM_DEBUG_NODES").is_ok() {
        eprintln!("[nodes] total={}", doc.nodes.len());
        for i in 960usize..doc.nodes.len() {
            let tag = doc.tag(i).unwrap_or("<text>");
            let par = doc.nodes[i].parent;
            let t: String = doc.text(i).unwrap_or("").chars().take(30).collect();
            eprintln!("[node] {i} <{tag}> parent={par:?} text={t:?}");
        }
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
            js: js_state,
            base_sheets: base_sheets.clone(),
            initial_style_ids: initial_style_ids.clone(),
            style_sig: Vec::new(),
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
            js: js_state,
            base_sheets: base_sheets.clone(),
            initial_style_ids: initial_style_ids.clone(),
            style_sig: Vec::new(),
        };
        #[cfg(target_os = "linux")]
        {
            return window::run_window(page, target.to_string(), &o);
        }
        #[cfg(target_os = "macos")]
        {
            return window_mac::run_window(page, target.to_string(), &o);
        }
        #[cfg(target_os = "windows")]
        {
            return window_win::run_window(page, target.to_string(), &o);
        }
        #[cfg(not(any(target_os = "linux", target_os = "macos", target_os = "windows")))]
        {
            let _ = page;
            return Err("这个平台的窗口后端还没写".into());
        }
    }

    let mut js_notes: Vec<String> = Vec::new();
    let mut js_errors: Vec<String> = Vec::new();
    let (mut rendered, images) = render_page_loaded(&doc, &sheets, &o, &images)?;
    if let Ok(sel) = std::env::var("PRISM_RECT") {
        fn find(b: &layout::LayoutBox, id: usize) -> Option<(f32, f32, f32, f32)> {
            if b.node == Some(id) { let r = b.border_box(); return Some((r.x, r.y, r.w, r.h)); }
            for f in &b.children {
                let r = match f { layout::Flow::Box(c) => find(c, id), _ => None };
                if r.is_some() { return r; }
            }
            None
        }
        let id = doc.find_tag("html").map(|_| (0..doc.nodes.len()).find(|&i| doc.attr(i, "id") == Some(sel.as_str()))).flatten();
        if let Some(id) = id { eprintln!("[rect] #{} id={} -> {:?}", sel, id, find(&rendered.root, id)); }
    }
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
                for e in &it.errors { eprintln!("[click-err] {e}"); }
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
    if std::env::var("PRISM_DEBUG_SEL").is_ok() {
        for i in 0..doc.nodes.len() {
            let tag = doc.tag(i).unwrap_or("");
            if tag == "button" || tag == "div" {
                if let Some(id) = doc.attr(i, "id") {
                    if id.starts_with("prism-tab-") || id.starts_with("prism-panel-") {
                        eprintln!("[dbg] {} {} aria-selected={:?} class={:?} hidden={:?}", id, tag, doc.attr(i,"aria-selected"), doc.attr(i,"class").map(|s| &s[..s.len().min(40)]), doc.attr(i,"hidden"));
                    }
                }
            }
        }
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

fn clone_dom_rec(doc: &mut Doc, node: NodeId, deep: bool) -> NodeId {
    use dom::NodeKind;
    let kind = doc.nodes[node].kind.clone();
    let new_id = match kind {
        NodeKind::Element(el) => doc.create(NodeKind::Element(dom::Element { name: el.name, attrs: el.attrs })),
        NodeKind::Text(t) => doc.create(NodeKind::Text(t)),
        NodeKind::Comment(t) => doc.create(NodeKind::Comment(t)),
        NodeKind::Document => doc.create(NodeKind::Document),
    };
    if deep {
        for c in doc.children(node).to_vec() {
            let nc = clone_dom_rec(doc, c, true);
            doc.append(new_id, nc);
        }
    }
    new_id
}

impl<'a> js::JsHost for DocHost<'a> {
    fn select(&mut self, selector: &str) -> Vec<usize> {
        select_nodes(self.doc, selector, None)
    }
    fn select_in(&mut self, root: usize, selector: &str) -> Vec<usize> {
        select_nodes(self.doc, selector, Some(root))
    }
    fn clone_dom(&mut self, node: usize, deep: bool) -> usize {
        if node == usize::MAX || node >= self.doc.nodes.len() { return usize::MAX; }
        clone_dom_rec(self.doc, node, deep)
    }
    fn all_nodes(&self) -> Vec<usize> {
        descendants(self.doc, self.doc.root())
    }
    fn inner_html(&self, node: usize) -> String {
        let mut out = String::new();
        for c in self.doc.children(node).to_vec() {
            self.doc.serialize(c, 0, &mut out);
        }
        out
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
        let nt = self.doc.node_type(node);
        if nt == 3 || nt == 8 {
            self.doc.set_node_value(node, text);
            return;
        }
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
    fn create_element(&mut self, tag: &str) -> usize {
        self.doc.create(dom::NodeKind::Element(dom::Element {
            name: tag.to_ascii_lowercase(),
            attrs: Vec::new(),
        }))
    }
    fn create_text(&mut self, text: &str) -> usize {
        self.doc.create(dom::NodeKind::Text(text.to_string()))
    }
    fn create_comment(&mut self, text: &str) -> usize {
        self.doc.create(dom::NodeKind::Comment(text.to_string()))
    }
    fn create_fragment(&mut self) -> usize {
        self.doc.create(dom::NodeKind::Element(dom::Element {
            name: "#fragment".into(),
            attrs: Vec::new(),
        }))
    }
    fn parent_node(&self, node: usize) -> Option<usize> {
        self.doc.parent(node)
    }
    fn child_nodes(&self, node: usize) -> Vec<usize> {
        self.doc.children(node).to_vec()
    }
    fn append_child(&mut self, parent: usize, child: usize) -> usize {
        if parent == usize::MAX || child == usize::MAX { return child; }
        if self.doc.tag(child) == Some("#fragment") {
            for c in self.doc.children(child).to_vec() {
                self.doc.detach(c);
                self.doc.append(parent, c);
            }
            return child;
        }
        self.doc.detach(child);
        self.doc.append(parent, child);
        child
    }
    fn insert_before(&mut self, parent: usize, child: usize, reference: Option<usize>) -> usize {
        if parent == usize::MAX || child == usize::MAX { return child; }
        if self.doc.tag(child) == Some("#fragment") {
            for c in self.doc.children(child).to_vec() {
                self.doc.detach(c);
                self.doc.insert_before(parent, c, reference);
            }
            return child;
        }
        self.doc.insert_before(parent, child, reference);
        child
    }
    fn remove_child(&mut self, parent: usize, child: usize) -> usize {
        if parent == usize::MAX || child == usize::MAX { return child; }
        if self.doc.parent(child) == Some(parent) {
            self.doc.detach(child);
        }
        child
    }
    fn remove_node(&mut self, node: usize) {
        if node != usize::MAX {
            self.doc.detach(node);
        }
    }
    fn next_sibling(&self, node: usize) -> Option<usize> {
        self.doc.next_sibling(node)
    }
    fn prev_sibling(&self, node: usize) -> Option<usize> {
        self.doc.prev_sibling(node)
    }
    fn node_type(&self, node: usize) -> u8 {
        self.doc.node_type(node)
    }
    fn node_name(&self, node: usize) -> String {
        self.doc.node_name(node)
    }
    fn node_value(&self, node: usize) -> String {
        self.doc.node_value(node)
    }
    fn set_node_value(&mut self, node: usize, text: &str) {
        self.doc.set_node_value(node, text);
    }
    fn remove_attr(&mut self, node: usize, name: &str) {
        self.doc.remove_attr(node, name);
    }
    fn body_node(&self) -> usize {
        self.doc.find_tag("body").unwrap_or(0)
    }
    fn head_node(&self) -> usize {
        self.doc.find_tag("head").unwrap_or(0)
    }
    fn html_node(&self) -> usize {
        self.doc.find_tag("html").unwrap_or(0)
    }
    fn document_node(&self) -> usize {
        self.doc.root()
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
fn collect_scripts(doc: &Doc, base: Option<&Url>, dir: Option<&Path>) -> Vec<(String, Option<String>, bool)> {
    // 先把外链脚本地址收集出来并发抓取，再按文档顺序与内联脚本拼回去
    // 每项带原始 src 属性（内联脚本为 None），供 document.currentScript 使用
    // (源码, src 原始属性, 是否延迟, 是否 ES module)
    let mut items: Vec<Result<(String, Option<String>, bool, bool), (String, Asset, bool)>> = Vec::new();
    let mut assets: Vec<Asset> = Vec::new();
    let mut asset_slots: Vec<usize> = Vec::new();
    for id in elements_with_tag(doc, "script") {
        // <script nomodule> 是给不支持 ES module 的老浏览器兜底的，现代浏览器直接跳过
        if doc.attr(id, "nomodule").is_some() {
            continue;
        }
        let mut is_module = false;
        if let Some(t) = doc.attr(id, "type") {
            let t = t.trim().to_ascii_lowercase();
            if t == "module" {
                is_module = true;
            } else if !t.is_empty() && !t.contains("javascript") && !t.contains("ecmascript") {
                continue;
            }
        }
        if let Some(src) = doc.attr(id, "src") {
            if let Some(asset) = resolve_asset(base, dir, src) {
                let slot = assets.len();
                assets.push(asset);
                asset_slots.push(slot);
                items.push(Err((src.to_string(), Asset::File(PathBuf::new()), is_module)));
            }
            continue;
        }
        let text = doc.own_text(id);
        if !text.trim().is_empty() {
            // Turbopack 的引导清单（{otherChunks, runtimeModuleIds}）由内联脚本直接 push，
            // 它要等所有 async chunk 都注册完、Next 的 RSC 数据（self.__next_f）都推完才能跑；
            // 浏览器里 async 脚本乱序执行、await 会挂起，这里等价地把清单脚本排到最后。
            let deferred = !is_module && text.contains("otherChunks") && text.contains("runtimeModuleIds");
            items.push(Ok((text, None, deferred, is_module)));
        }
    }
    let fetched = fetch_all(&assets, 6);
    let mut out: Vec<(String, Option<String>, bool)> = Vec::new();
    let mut deferred: Vec<(String, Option<String>, bool)> = Vec::new();
    let mut slot_iter = asset_slots.into_iter();
    let mut asset_modules: Vec<bool> = Vec::new();
    // 记录每个资产槽位是否 module（asset_slots 与 items 中的 Err 顺序一致）
    for it in &items {
        if let Err((_, _, m)) = it {
            asset_modules.push(*m);
        }
    }
    let mut asset_idx = 0usize;
    for item in items {
        match item {
            Ok((text, _, true, m)) => deferred.push((text, None, m)),
            Ok((text, _, false, m)) => out.push((text, None, m)),
            Err((src, _, m)) => {
                let slot = slot_iter.next().unwrap_or(usize::MAX);
                let _ = asset_idx;
                match fetched.get(slot) {
                    Some(Ok(b)) => out.push((String::from_utf8_lossy(b).to_string(), Some(src.clone()), m || asset_modules.get(asset_idx).copied().unwrap_or(false))),
                    Some(Err(e)) => eprintln!("[js] {src}: {e}"),
                    None => eprintln!("[js] {src}: 未抓取"),
                }
                asset_idx += 1;
            }
        }
    }
    out.extend(deferred);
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
        let base_sheets = sheets.clone();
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
            js: None,
            base_sheets,
            initial_style_ids: Vec::new(),
            style_sig: Vec::new(),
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
    #[test]
    fn p13_css_column_span_all() {
        let _guard = crate::TEST_GLOBAL_LOCK.lock().unwrap_or_else(|e| e.into_inner());
        let doc = html::parse(
            r#"<html><head><style>
            html,body{margin:0;padding:0;background:#ffffff}
            #cols{column-count:2;column-gap:20px;width:300px}
            #a{height:60px;background:rgb(255,0,0)}
            #b{height:60px;background:rgb(0,0,255)}
            #span{column-span:all;height:30px;background:rgb(0,255,0)}
            #c{height:60px;background:rgb(255,255,0)}
            #d{height:60px;background:rgb(0,255,255)}
            </style></head><body><div id="cols"><div id="a"></div><div id="b"></div><div id="span"></div><div id="c"></div><div id="d"></div></div></body></html>"#,
        );
        let (sheets, _) = main_stylesheets(&doc, None, None);
        let (r, _) = render_page(&doc, &sheets, &opts(1)).unwrap();
        let px = |x: usize, y: usize| -> [u8; 4] { r.bmp.get(x, y) };
        // 第一段：a / b 分两栏，各高 60
        let a = px(10, 10);
        let b = px(170, 10);
        assert!(a[0] > 220 && a[2] < 40, "左栏应是红色 a：{a:?}");
        assert!(b[2] > 220 && b[0] < 40, "右栏应是蓝色 b：{b:?}");
        // 跨栏元素横跨两栏，包括原本的栏间距位置（x=150）
        for x in [10usize, 150, 290] {
            let g = px(x, 75);
            assert!(g[1] > 220 && g[0] < 40 && g[2] < 40, "column-span:all 应横跨整行（x={x}）：{g:?}");
        }
        // 跨栏元素之后的第二段重新分栏：c 在左栏顶部（y=90 起），d 在右栏顶部
        let c = px(10, 100);
        let d = px(170, 100);
        assert!(c[0] > 220 && c[1] > 220 && c[2] < 40, "左栏应是黄色 c：{c:?}");
        assert!(d[1] > 220 && d[2] > 220 && d[0] < 40, "右栏应是青色 d：{d:?}");
        // 第一段在跨栏元素之前就结束：y=65 处不应有 c/d 的颜色
        let gap_above = px(170, 63);
        assert!(gap_above[1] > 220 && gap_above[0] < 40 && gap_above[2] < 40, "跨栏元素应从 y=60 开始：{gap_above:?}");
    }

    #[test]
    fn p13_css_backdrop_filter_rounded_corner_clip() {
        let _guard = crate::TEST_GLOBAL_LOCK.lock().unwrap_or_else(|e| e.into_inner());
        let html_src = r#"<html><head><style>
        html,body{margin:0;padding:0;background:#ffffff}
        #red{position:absolute;left:0px;top:0px;width:60px;height:100px;background:rgb(255,0,0)}
        #glass{position:absolute;left:0px;top:0px;width:120px;height:100px;background:rgba(0,0,0,0);border-radius:40px;backdrop-filter:blur(6px)}
        </style></head><body><div id="red"></div><div id="glass"></div></body></html>"#;
        let doc = html::parse(html_src);
        let (sheets, _) = main_stylesheets(&doc, None, None);
        let (r, _) = render_page(&doc, &sheets, &opts(1)).unwrap();
        // 圆角外（左上角 (2,2)）：不应被 backdrop-filter 改动，保持红色块原色
        let corner = r.bmp.get(2, 2);
        assert!(corner[0] > 245 && corner[1] < 10 && corner[2] < 10, "圆角外应保持原像素：{corner:?}");
        // 元素内部右侧（x=65 > 红块右边界 60）：模糊把红色晕到白底上
        let inside = r.bmp.get(65, 50);
        assert!(inside[0] > inside[1] + 10, "圆角内 backdrop-filter 应生效并晕染红色：{inside:?}");
        // 圆角边界内侧（圆心附近 (40,40)）同样生效
        let mid = r.bmp.get(62, 40);
        assert!(mid[0] > mid[1] + 10, "中间区域应有模糊晕染：{mid:?}");
    }

    #[test]
    fn p5_css_mask_gradient_hides_layer() {
        let _guard = crate::TEST_GLOBAL_LOCK.lock().unwrap_or_else(|e| e.into_inner());
        let doc = html::parse(
            r#"<html><head><style>
            html,body{margin:0;padding:0;background:#ffffff}
            #m{width:200px;height:60px;background:rgb(255,0,0);mask-image:linear-gradient(to right, rgba(0,0,0,1) 0%, rgba(0,0,0,0) 100%)}
            </style></head><body><div id="m"></div></body></html>"#,
        );
        let (sheets, _) = main_stylesheets(&doc, None, None);
        let o = Opts { threads: 1, ..opts(1) };
        let (r, _) = render_page(&doc, &sheets, &o).unwrap();
        let left = r.bmp.get(4, 30);
        let right = r.bmp.get(197, 30);
        assert!(left[0] > 220 && left[1] < 40 && left[2] < 40, "左侧应几乎不透明红：{left:?}");
        assert!(right[1] > 200 && right[2] > 200, "右侧 mask 透明后应露出白底：{right:?}");
        // 渐变解析：角度/stop 位置/alpha 插值
        let g = crate::style::parse_gradient("linear-gradient(90deg, rgba(0,0,0,1) 0%, rgba(0,0,0,0) 100%)").unwrap();
        let stops = crate::style::resolve_gradient_stops(&g, 200.0);
        let mid = crate::style::gradient_color_at(&g, &stops, 100.0, 10.0, 0.0, 0.0, 200.0, 60.0);
        assert!((mid.a as i32 - 128).abs() <= 3, "中点 alpha 应约 128：{}", mid.a);
    }

    #[test]
    fn p5_css_backdrop_filter_blurs_pixels_behind() {
        let _guard = crate::TEST_GLOBAL_LOCK.lock().unwrap_or_else(|e| e.into_inner());
        let html = r#"<html><head><style>
        html,body{margin:0;padding:0;background:#ffffff}
        #red{position:absolute;left:20px;top:20px;width:20px;height:60px;background:rgb(255,0,0)}
        #glass{position:absolute;left:0px;top:0px;width:120px;height:100px;background:rgba(255,255,255,0.01);backdrop-filter:blur(8px)}
        </style></head><body><div id="red"></div><div id="glass"></div></body></html>"#;
        // 对照组：没有 backdrop-filter
        let plain = html.replace("backdrop-filter:blur(8px)", "");
        let render_px = |src: &str, x: usize, y: usize| -> [u8; 4] {
            let doc = html::parse(src);
            let (sheets, _) = main_stylesheets(&doc, None, None);
            let (r, _) = render_page(&doc, &sheets, &opts(1)).unwrap();
            r.bmp.get(x, y)
        };
        // 玻璃在红块右侧 15px 处：模糊前是白底，模糊后被红色晕染（r 明显大于 g/b）
        let before = render_px(&plain, 55, 50);
        let after = render_px(html, 55, 50);
        assert!(before[1] > 240 && before[2] > 240, "对照组应是白底：{before:?}");
        assert!(after[0] > after[1] + 15, "backdrop-filter 模糊后应把红色晕到旁边：{after:?}");
    }

    #[test]
    fn p5_css_subgrid_uses_parent_tracks() {
        let _guard = crate::TEST_GLOBAL_LOCK.lock().unwrap_or_else(|e| e.into_inner());
        let doc = html::parse(
            r#"<html><head><style>
            html,body{margin:0;padding:0;background:#ffffff}
            #grid{display:grid;grid-template-columns:100px 150px;gap:10px;width:400px}
            #sub{display:grid;grid-template-columns:subgrid;grid-column:1 / 3;background:#eeeeee}
            #a{grid-column:1;height:40px;background:rgb(255,0,0)}
            #b{grid-column:2;height:40px;background:rgb(0,0,255)}
            </style></head><body><div id="grid"><div id="sub"><div id="a"></div><div id="b"></div></div></div></body></html>"#,
        );
        let (sheets, _) = main_stylesheets(&doc, None, None);
        let (r, _) = render_page(&doc, &sheets, &opts(1)).unwrap();
        let a = r.bmp.get(50, 10);
        let gap = r.bmp.get(105, 10);
        let b = r.bmp.get(180, 10);
        assert!(a[0] > 220 && a[2] < 40, "子网格第 1 列应占父网格 100px 轨道：{a:?}");
        assert!(gap[0] > 230 && gap[1] > 230 && gap[2] > 230, "父网格 10px 间隙应保留：{gap:?}");
        assert!(b[2] > 220 && b[0] < 40, "子网格第 2 列应占父网格 150px 轨道：{b:?}");
    }

    #[test]
    fn p5_css_break_before_and_after_column() {
        let _guard = crate::TEST_GLOBAL_LOCK.lock().unwrap_or_else(|e| e.into_inner());
        let doc = html::parse(
            r#"<html><head><style>
            html,body{margin:0;padding:0;background:#ffffff}
            #cols{column-count:2;column-gap:20px;width:300px}
            #a{height:20px;background:rgb(255,0,0)}
            #b{height:20px;background:rgb(0,0,255);break-before:column}
            </style></head><body><div id="cols"><div id="a"></div><div id="b"></div></div></body></html>"#,
        );
        let (sheets, _) = main_stylesheets(&doc, None, None);
        let (r, _) = render_page(&doc, &sheets, &opts(1)).unwrap();
        // 列宽 (300-20)/2 = 140；A 在第 1 栏顶部，B 被 break-before:column 推到第 2 栏顶部（x=160）
        let a = r.bmp.get(10, 8);
        let b = r.bmp.get(170, 8);
        assert!(a[0] > 220 && a[2] < 40, "A 应在第 1 栏：{a:?}");
        assert!(b[2] > 220 && b[0] < 40, "B 应因 break-before:column 落到第 2 栏：{b:?}");
        // 属性解析
        let sheet = crate::css::Stylesheet::parse("#x{break-inside:avoid;break-before:column;break-after:column}");
        let names: Vec<String> = sheet.rules[0].decls.iter().map(|d| d.name.clone()).collect();
        assert!(names.contains(&"break-inside".to_string()) && names.contains(&"break-before".to_string()) && names.contains(&"break-after".to_string()), "{names:?}");
    }
}

#[cfg(test)]
mod p1_tests {
    use super::*;

    fn tmp_page(name: &str, html: &str) -> (std::path::PathBuf, Opts) {
        let dir = std::env::temp_dir().join(format!("prism_p1_{}_{}", std::process::id(), name));
        let _ = std::fs::create_dir_all(&dir);
        let p = dir.join(format!("{name}.html"));
        std::fs::write(&p, html).unwrap();
        let o = Opts {
            width: 800.0, height: 600.0, out: String::new(), scroll: 0.0,
            dump_dom: false, dump_layout: false, stats: false, text: false,
            images: false, threads: 1, click: None, base_url: None, base_dir: None,
            scripts: true, gui: false, scale: 1.0,
        };
        (p, o)
    }

    #[test]
    fn spa_history_lifecycle_and_mutation_observer() {
        let (path, o) = tmp_page("spa", r#"<!doctype html><html><body>
<div id="app"></div>
<script>
  document.addEventListener('DOMContentLoaded', () => console.log('dcl:' + document.readyState));
  window.addEventListener('load', () => console.log('load:' + document.readyState));
  window.addEventListener('popstate', e => console.log('pop:' + location.pathname + ':' + (e.state && e.state.p)));
  history.pushState({p: 1}, '', 'next/page');
  console.log('push:' + location.pathname + ':' + history.length + ':' + (history.state && history.state.p));
  const app = document.querySelector('#app');
  const mo = new MutationObserver((recs) => {
    console.log('mut:' + recs.length + ':' + recs[0].type + ':' + recs[0].addedNodes.length);
  });
  mo.observe(app, {childList: true, subtree: true});
  const el = document.createElement('p');
  el.textContent = 'added-text';
  app.appendChild(el);
  console.log('html:' + app.innerHTML);
</script></body></html>"#);
        let mut page = load_page(path.to_str().unwrap(), &o).expect("load spa page");
        let state = page.js.take().expect("js state");
        let logs = state.logs.clone();
        let mut page2 = page;
        page2.js = Some(state);
        // 新地址已写入地址栏同步通道
        assert!(logs.iter().any(|l| l.starts_with("push:") && l.ends_with("/next/page:2:1")), "logs={logs:?}");
        assert!(logs.iter().any(|l| l == "dcl:interactive"), "logs={logs:?}");
        assert!(logs.iter().any(|l| l == "load:complete"), "logs={logs:?}");
        assert!(logs.iter().any(|l| l == "mut:1:childList:1"), "logs={logs:?}");
        assert!(logs.iter().any(|l| l.contains("added-text") && l.starts_with("html:")), "logs={logs:?}");
        assert!(!logs.iter().any(|l| l.starts_with("ERR")), "logs={logs:?}");
        // history.back 触发 popstate 并把 location 改回原页面
        let state = page2.js.take().unwrap();
        let mut host = DocHost { doc: &mut page2.doc, logs: Vec::new(), errors: Vec::new() };
        let logs2 = {
            let mut it = js::Interp::with_state(&mut host, state);
            it.run_script("history.back(); console.log('back:' + location.pathname + ':' + (history.state && history.state.p));");
            it.logs.clone()
        };
        assert!(logs2.iter().any(|l| l.starts_with("pop:") && l.ends_with("spa.html:null")), "logs2={logs2:?}");
        assert!(logs2.iter().any(|l| l.starts_with("back:") && l.ends_with("spa.html:null")), "logs2={logs2:?}");
        let _ = std::fs::remove_dir_all(path.parent().unwrap());
    }

    #[test]
    fn spa_take_url_and_custom_event_and_onclick() {
        let (path, o) = tmp_page("spaurl", r#"<!doctype html><html><body>
<button id="b">go</button>
<script>
  history.pushState({k: 9}, '', 'detail/42');
  const btn = document.getElementById('b');
  btn.onclick = (ev) => console.log('onclick:' + (ev && ev.type));
  window.addEventListener('ping', (ev) => console.log('ping:' + ev.detail));
  window.dispatchEvent(new CustomEvent('ping', {detail: 7}));
</script></body></html>"#);
        let mut page = load_page(path.to_str().unwrap(), &o).expect("load");
        assert!(page.take_spa_url().unwrap().ends_with("detail/42"));
        let logs = page.js.as_ref().unwrap().logs.clone();
        assert!(logs.iter().any(|l| l == "ping:7"), "logs={logs:?}");
        let bid = page.doc.find_tag("button").unwrap();
        let prevented = page.js_dispatch(bid, "click", &[bid], Vec::new());
        assert!(!prevented);
        let logs = page.js.as_ref().unwrap().logs.clone();
        assert!(logs.iter().any(|l| l == "onclick:click"), "logs={logs:?}");
        let _ = std::fs::remove_dir_all(path.parent().unwrap());
    }

    #[test]
    fn file_input_files_getter_and_upload_metadata() {
        let up = std::env::temp_dir().join(format!("prism_p1_upload_{}.txt", std::process::id()));
        std::fs::write(&up, b"123456789").unwrap();
        let html = format!(r#"<!doctype html><html><body><input id="f" type="file" name="doc">
<script>
  const el = document.getElementById('f');
  el.setAttribute('data-prism-file', '{}');
  console.log('files:' + el.files.length + ':' + el.files[0].name + ':' + el.files[0].size);
</script></body></html>"#, up.to_string_lossy());
        let (path, o) = tmp_page("upload", &html);
        let page = load_page(path.to_str().unwrap(), &o).expect("load");
        let logs = page.js.as_ref().unwrap().logs.clone();
        let name = up.file_name().unwrap().to_string_lossy().to_string();
        assert!(logs.iter().any(|l| *l == format!("files:1:{name}:9")), "logs={logs:?}");
        let _ = std::fs::remove_file(&up);
        let _ = std::fs::remove_dir_all(path.parent().unwrap());
    }

    #[test]
    fn web_components_shadow_dom_and_template() {
        let (path, o) = tmp_page("wc", r#"<!doctype html><html><body>
<div id="host"></div><x-card id="pre"></x-card>
<template id="tpl"><b>tpltext</b></template>
<script>
  class XCard extends HTMLElement {
    constructor() { super(); this.attachShadow({mode: 'open'}); }
    connectedCallback() {
      this.shadowRoot.innerHTML = '<i>shadow-ok</i>';
      this.setAttribute('data-ready', '1');
    }
    hello() { return 'hi:' + this.getAttribute('data-ready'); }
  }
  customElements.define('x-card', XCard);
  const card = document.createElement('x-card');
  document.querySelector('#host').appendChild(card);
  console.log('ce:' + card.hello());
  console.log('root:' + (card.shadowRoot !== null) + ':' + card.shadowRoot.textContent);
  const tpl = document.querySelector('#tpl');
  const frag = tpl.content.cloneNode(true);
  document.querySelector('#host').appendChild(frag);
  console.log('txt:' + document.querySelector('#host').textContent);
  console.log('tplhtml:' + (tpl.content.innerHTML.indexOf('<b>') >= 0));
</script></body></html>"#);
        let page = load_page(path.to_str().unwrap(), &o).expect("load wc page");
        let state = page.js.as_ref().expect("js state");
        let logs = state.logs.clone();
        let errs = state.errors.clone();
        assert!(errs.is_empty(), "errors={errs:?} logs={logs:?}");
        assert!(logs.iter().any(|l| l == "ce:hi:1"), "logs={logs:?}");
        assert!(logs.iter().any(|l| l == "root:true:shadow-ok"), "logs={logs:?}");
        assert!(logs.iter().any(|l| l.contains("tpltext")), "logs={logs:?}");
        assert!(logs.iter().any(|l| l == "tplhtml:true"), "logs={logs:?}");
        let host_id = page.doc.find_tag("div").unwrap();
        let txt = page.doc.text_content(host_id);
        assert!(txt.contains("tpltext"), "dom text={txt:?}");
        // data-ready 属性确实落在自定义元素上（含 define 前已存在的元素升级）
        let card_id = page.doc.find_tag("x-card").unwrap();
        assert_eq!(page.doc.attr(card_id, "data-ready"), Some("1"));
        let pre = page.doc.nodes.iter().enumerate().find_map(|(i, _)| if page.doc.attr(i, "id") == Some("pre") { Some(i) } else { None }).unwrap();
        assert_eq!(page.doc.attr(pre, "data-ready"), Some("1"), "已存在的 x-card 应在 define 时升级并触发 connectedCallback");
        let _ = std::fs::remove_dir_all(path.parent().unwrap());
    }

    #[test]
    fn shadow_root_query_is_scoped() {
        let (path, o) = tmp_page("shadowscope", r#"<!doctype html><html><body>
<div id="outer"><span class="q">outer</span></div>
<script>
  const host = document.querySelector('#outer');
  const sr = host.attachShadow({mode: 'open'});
  sr.innerHTML = '<span class="q">inner</span>';
  const hit = sr.querySelector('.q');
  console.log('scoped:' + hit.textContent);
  console.log('outerfirst:' + document.querySelector('#outer').querySelector('.q').textContent);
</script></body></html>"#);
        let page = load_page(path.to_str().unwrap(), &o).expect("load shadow page");
        let logs = page.js.as_ref().unwrap().logs.clone();
        assert!(logs.iter().any(|l| l == "scoped:inner"), "logs={logs:?}");
        assert!(logs.iter().any(|l| l == "outerfirst:outer"), "logs={logs:?}");
        let _ = std::fs::remove_dir_all(path.parent().unwrap());
    }

    #[test]
    fn p13_declarative_shadow_dom_parsed_and_slotted() {
        let (path, o) = tmp_page("dsd", r#"<!doctype html><html><head></head><body>
<div id="host"><template shadowrootmode="open"><style>:host{display:block} .q{color:rgb(255,0,0)}</style><span class="q">shadow-text</span><slot></slot></template><b id="light">light!</b></div>
<div id="closed-host"><template shadowrootmode="closed"><span>hidden</span></template></div>
<script>
  const h = document.querySelector('#host');
  console.log('root:' + (h.shadowRoot ? 'yes' : 'no'));
  console.log('q:' + h.shadowRoot.querySelector('.q').textContent);
  console.log('tpl:' + document.querySelectorAll('template').length);
  console.log('closed:' + (document.querySelector('#closed-host').shadowRoot === null));
  // 声明式影子根再调用 attachShadow 应返回同一个根，不新建
  const again = h.attachShadow({mode: 'open'});
  console.log('same:' + (again === h.shadowRoot));
  console.log('errs:' + document.querySelectorAll('[data-prism-shadow]').length);
</script></body></html>"#);
        let page = load_page(path.to_str().unwrap(), &o).expect("load dsd page");
        let logs = page.js.as_ref().unwrap().logs.clone();
        assert!(logs.iter().any(|l| l == "root:yes"), "logs={logs:?}");
        assert!(logs.iter().any(|l| l == "q:shadow-text"), "logs={logs:?}");
        assert!(logs.iter().any(|l| l == "tpl:0"), "模板应被升级并从树上移除：logs={logs:?}");
        assert!(logs.iter().any(|l| l == "closed:true"), "closed 影子根对 JS 隐藏：logs={logs:?}");
        assert!(logs.iter().any(|l| l == "same:true"), "attachShadow 应复用声明式影子根：logs={logs:?}");
        assert!(!logs.iter().any(|l| l.starts_with("ERR")), "logs={logs:?}");
        // DOM 结构：宿主有 data-prism-shadow-host，影子根是它的子节点，light 子节点被投影到 <slot>
        let host = page.doc.nodes.iter().enumerate().find_map(|(i, _)| if page.doc.attr(i, "id") == Some("host") { Some(i) } else { None }).unwrap();
        let cid = page.doc.attr(host, "data-prism-shadow-host").expect("宿主应标记影子根").to_string();
        let root: usize = cid.parse().unwrap();
        assert_eq!(page.doc.parent(root), Some(host));
        assert_eq!(page.doc.attr(root, "data-prism-shadow"), Some(cid.as_str()));
        let light = page.doc.nodes.iter().enumerate().find_map(|(i, _)| if page.doc.attr(i, "id") == Some("light") { Some(i) } else { None }).unwrap();
        let slot = page.doc.nodes.iter().enumerate().find_map(|(i, _)| if page.doc.tag(i) == Some("slot") { Some(i) } else { None }).unwrap();
        let assigned = page.doc.attr(slot, "data-prism-assigned-ids").unwrap_or("");
        assert!(assigned.split(',').any(|x| x.trim() == light.to_string()), "light 节点应分配到 <slot>：{assigned:?}");
        // closed 影子根：宿主有 closed 标记，根仍挂在 DOM 里
        let ch = page.doc.nodes.iter().enumerate().find_map(|(i, _)| if page.doc.attr(i, "id") == Some("closed-host") { Some(i) } else { None }).unwrap();
        assert!(page.doc.attr(ch, "data-prism-shadow-host").is_some());
        assert!(page.doc.attr(ch, "data-prism-shadow-closed").is_some());
        let _ = std::fs::remove_dir_all(path.parent().unwrap());
    }

    #[test]
    fn dynamic_style_refresh_and_shadow_style_scoping() {
        let (path, o) = tmp_page("dynstyle", r#"<!doctype html><html><head></head><body>
<div id="outer" class="t">o</div>
<div id="host"></div>
<script>
  const st = document.createElement('style');
  st.textContent = '.t{color:red}';
  document.head.appendChild(st);
  const host = document.querySelector('#host');
  host.setAttribute('class', 'active');
  const sr = host.attachShadow({mode: 'open'});
  const s2 = document.createElement('style');
  s2.textContent = ':host(.active){border:1px solid red} .q{color:blue}';
  sr.appendChild(s2);
  const inner = document.createElement('span');
  inner.className = 'q';
  inner.textContent = 'inside';
  sr.appendChild(inner);
</script></body></html>"#);
        let mut page = load_page(path.to_str().unwrap(), &o).expect("load dynstyle page");
        assert!(page.refresh_styles(), "动态 style 应触发刷新");
        assert!(!page.refresh_styles(), "无变化时不应重复刷新");
        let id_of = |doc: &Doc, id: &str| -> NodeId {
            doc.nodes.iter().enumerate().find_map(|(i, _)| if doc.attr(i, "id") == Some(id) { Some(i) } else { None }).unwrap()
        };
        let outer = id_of(&page.doc, "outer");
        let host = id_of(&page.doc, "host");
        let inner = page.doc.nodes.iter().enumerate().find_map(|(i, _)| if page.doc.tag(i) == Some("span") && page.doc.attr(i, "class") == Some("q") { Some(i) } else { None }).unwrap();
        let mut light_rule = false;
        let mut scoped_rule = false;
        let mut host_rule = false;
        for sheet in &page.sheets {
            for rule in &sheet.rules {
                for sel in &rule.selectors {
                    let has_scope_ancestor = sel.parts.iter().any(|part| part.attrs.iter().any(|(n, v)| n == "data-prism-shadow" && v.is_some()));
                    let has_host_attr = sel.parts.first().map(|part| part.attrs.iter().any(|(n, _)| n == "data-prism-shadow-host")).unwrap_or(false);
                    if has_host_attr {
                        if sel.matches(&page.doc, host) && !sel.matches(&page.doc, inner) { host_rule = true; }
                    } else if has_scope_ancestor {
                        if sel.matches(&page.doc, inner) && !sel.matches(&page.doc, outer) { scoped_rule = true; }
                    } else if sel.matches(&page.doc, outer) {
                        light_rule = true;
                    }
                }
            }
        }
        assert!(light_rule, "动态 <style> 的 .t 规则应匹配外部元素");
        assert!(host_rule, ":host(.active) 应只匹配宿主");
        assert!(scoped_rule, "shadow 内 .q 规则应只作用于 shadow 内部元素");
        let _ = std::fs::remove_dir_all(path.parent().unwrap());
    }

    #[test]
    fn multipart_post_uploads_file_body() {
        use std::io::{Read, Write};
        let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
        let addr = listener.local_addr().unwrap();
        let handle = std::thread::spawn(move || {
            let (mut sock, _) = listener.accept().unwrap();
            let mut buf = Vec::new();
            let mut tmp = [0u8; 4096];
            let mut header_end = None;
            let mut content_len = 0usize;
            loop {
                let n = sock.read(&mut tmp).unwrap();
                if n == 0 { break; }
                buf.extend_from_slice(&tmp[..n]);
                if header_end.is_none() {
                    if let Some(pos) = buf.windows(4).position(|w| w == b"\r\n\r\n") {
                        header_end = Some(pos + 4);
                        let head = String::from_utf8_lossy(&buf[..pos]).to_lowercase();
                        for line in head.lines() {
                            if let Some(v) = line.strip_prefix("content-length:") {
                                content_len = v.trim().parse().unwrap_or(0);
                            }
                        }
                    }
                }
                if let Some(he) = header_end {
                    if buf.len() >= he + content_len { break; }
                }
            }
            sock.write_all(b"HTTP/1.1 200 OK\r\nContent-Length: 2\r\nConnection: close\r\n\r\nok").unwrap();
            buf
        });
        let url = crate::url::Url::parse(&format!("http://{addr}/upload")).unwrap();
        let ct = "multipart/form-data; boundary=----prismtest";
        let body = b"------prismtest\r\nContent-Disposition: form-data; name=\"file\"; filename=\"a.txt\"\r\nContent-Type: application/octet-stream\r\n\r\nHELLO-FILE\r\n------prismtest--\r\n";
        let resp = crate::net::post_multipart(&url, ct, body).expect("POST 应成功");
        assert_eq!(resp.body, b"ok");
        let req = handle.join().unwrap();
        let text = String::from_utf8_lossy(&req);
        assert!(text.starts_with("POST /upload HTTP/1.1"), "{}", &text[..text.len().min(200)]);
        assert!(text.to_lowercase().contains("content-type: multipart/form-data; boundary=----prismtest"));
        assert!(text.contains("HELLO-FILE"));
    }
}

#[cfg(test)]
mod p7_tests {
    use super::*;

    fn tmp_page(name: &str, html: &str) -> (std::path::PathBuf, Opts) {
        let dir = std::env::temp_dir().join(format!("prism_p7_{}_{}", std::process::id(), name));
        let _ = std::fs::create_dir_all(&dir);
        let p = dir.join(format!("{name}.html"));
        std::fs::write(&p, html).unwrap();
        let o = Opts {
            width: 400.0, height: 300.0, out: String::new(), scroll: 0.0,
            dump_dom: false, dump_layout: false, stats: false, text: false,
            images: false, threads: 1, click: None, base_url: None, base_dir: None,
            scripts: true, gui: false, scale: 1.0,
        };
        (p, o)
    }

    #[test]
    fn webgl_context_draws_and_reads_back_pixels() {
        let (path, o) = tmp_page("webgl", r#"<!doctype html><html><body>
<canvas id="c" width="64" height="64"></canvas>
<script>
const c = document.getElementById('c');
const gl = c.getContext('webgl');
console.log('ctx:' + (gl ? 'ok' : 'no'));
const vsSrc = "attribute vec2 aPos; void main() { gl_Position = vec4(aPos, 0.0, 1.0); }";
const fsSrc = "precision mediump float; uniform vec4 uColor; void main() { gl_FragColor = uColor; }";
function mk(type, src) {
  const s = gl.createShader(type);
  gl.shaderSource(s, src);
  gl.compileShader(s);
  if (!gl.getShaderParameter(s, gl.COMPILE_STATUS)) console.log('shader-err:' + gl.getShaderInfoLog(s));
  return s;
}
const prog = gl.createProgram();
gl.attachShader(prog, mk(gl.VERTEX_SHADER, vsSrc));
gl.attachShader(prog, mk(gl.FRAGMENT_SHADER, fsSrc));
gl.linkProgram(prog);
gl.useProgram(prog);
if (!gl.getProgramParameter(prog, gl.LINK_STATUS)) console.log('link-err:' + gl.getProgramInfoLog(prog));
const buf = gl.createBuffer();
gl.bindBuffer(gl.ARRAY_BUFFER, buf);
gl.bufferData(gl.ARRAY_BUFFER, new Float32Array([-1,-1, 1,-1, -1,1, 1,1]), gl.STATIC_DRAW);
const loc = gl.getAttribLocation(prog, 'aPos');
gl.vertexAttribPointer(loc, 2, gl.FLOAT, false, 0, 0);
gl.enableVertexAttribArray(loc);
const uc = gl.getUniformLocation(prog, 'uColor');
gl.uniform4f(uc, 1.0, 0.25, 0.0, 1.0);
gl.clearColor(0.0, 0.0, 0.0, 1.0);
gl.clear(gl.COLOR_BUFFER_BIT);
gl.drawArrays(gl.TRIANGLE_STRIP, 0, 4);
const px = new Uint8Array(4);
gl.readPixels(32, 32, 1, 1, gl.RGBA, gl.UNSIGNED_BYTE, px);
console.log('pix:' + px[0] + ',' + px[1] + ',' + px[2] + ',' + px[3]);
console.log('err:' + gl.getError());
</script></body></html>"#);
        let page = load_page(path.to_str().unwrap(), &o).expect("load webgl page");
        let logs = page.js.as_ref().unwrap().logs.clone();
        assert!(logs.iter().any(|l| l == "ctx:ok"), "logs={logs:?}");
        assert!(logs.iter().any(|l| l == "pix:255,64,0,255"), "logs={logs:?}");
        assert!(logs.iter().any(|l| l == "err:0"), "logs={logs:?}");
        assert!(!logs.iter().any(|l| l.starts_with("ERR") || l.contains("-err:")), "logs={logs:?}");
        // 画布位图已发布给布局层：中心像素应是 WebGL 画出的橙色
        let node = page.doc.find_tag("canvas").expect("canvas node");
        let (w, h, data) = crate::js::canvas_snapshot(node).expect("已发布的 WebGL 画布");
        assert_eq!((w, h), (64, 64));
        let off = (32 * 64 + 32) * 4;
        assert_eq!(&data[off..off + 4], &[255, 64, 0, 255]);
        let _ = std::fs::remove_dir_all(path.parent().unwrap());
    }

    #[test]
    fn webgl_second_get_context_returns_same_kind_and_unknown_is_null() {
        let (path, o) = tmp_page("webgl2", r#"<!doctype html><html><body>
<canvas id="c" width="16" height="16"></canvas>
<script>
const c = document.getElementById('c');
const g1 = c.getContext('webgl');
const g2 = c.getContext('webgl');
const g3 = c.getContext('webgl2');
console.log('same:' + (g1 === g2));
console.log('gl2:' + (g3 === null ? 'null' : 'obj'));
console.log('ext:' + (g1.getExtension('WEBGL_lose_context') === null ? 'null' : 'obj'));
console.log('vendor:' + g1.getParameter(g1.VENDOR));
</script></body></html>"#);
        let page = load_page(path.to_str().unwrap(), &o).expect("load");
        let logs = page.js.as_ref().unwrap().logs.clone();
        assert!(logs.iter().any(|l| l == "same:true"), "logs={logs:?}");
        assert!(logs.iter().any(|l| l == "gl2:null"), "logs={logs:?}");
        assert!(logs.iter().any(|l| l == "ext:null"), "logs={logs:?}");
        assert!(logs.iter().any(|l| l == "vendor:Prism"), "logs={logs:?}");
        let _ = std::fs::remove_dir_all(path.parent().unwrap());
    }
}

#[cfg(test)]
mod p7_sw_tests {
    use super::*;
    use std::io::{Read, Write};

    fn spawn_server() -> u16 {
        let l = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
        let port = l.local_addr().unwrap().port();
        std::thread::spawn(move || {
            for conn in l.incoming() {
                let Ok(mut s) = conn else { continue };
                let _ = s.set_read_timeout(Some(std::time::Duration::from_secs(3)));
                let mut buf = [0u8; 4096];
                let n = s.read(&mut buf).unwrap_or(0);
                let req = String::from_utf8_lossy(&buf[..n]).to_string();
                let path = req.lines().next().unwrap_or("").split_whitespace().nth(1).unwrap_or("/").to_string();
                let (ct, body): (&str, String) = match path.as_str() {
                    "/index.html" => ("text/html", r#"<!doctype html><html><body><p>sw</p><script>
navigator.serviceWorker.register('sw.js').then(function(reg) { console.log('reg:' + reg.scope); });
fetch('data.json').then(function(r) { console.log('st:' + r.status + ':' + r.headers.get('x-sw') + ':' + r.ok); return r.text(); }).then(function(t) { console.log('sw-body:' + t); });
fetch('pass.txt').then(function(r) { return r.text(); }).then(function(t) { console.log('pass-body:' + t); });
fetch('cached').then(function(r) { return r.text(); }).then(function(t) { console.log('cache-body:' + t); });
fetch('data2.json').then(function(r) { return r.text(); }).then(function(t) { console.log('net-body:' + t); });
</script></body></html>"#.to_string()),
                    "/sw.js" => ("text/javascript", r#"const C = 'p7-v1';
self.addEventListener('fetch', function(event) {
  const url = event.request.url;
  if (url.indexOf('/data.json') >= 0) {
    event.respondWith(new Response('{"from":"sw"}', { status: 201, headers: { 'Content-Type': 'application/json', 'X-Sw': 'yes' } }));
    return;
  }
  if (url.indexOf('/cached') >= 0) {
    event.respondWith(caches.open(C).then(function(c) {
      return c.put('virtual/key', new Response('HIT-FROM-CACHE', { status: 200 })).then(function() {
        return c.match('virtual/key');
      });
    }));
    return;
  }
});
"#.to_string()),
                    "/pass.txt" => ("text/plain", "PASSTHROUGH".to_string()),
                    "/data2.json" => ("application/json", r#"{"from":"network"}"#.to_string()),
                    _ => ("text/plain", "NOTFOUND".to_string()),
                };
                let resp = format!("HTTP/1.1 200 OK\r\nContent-Type: {ct}\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}", body.len());
                let _ = s.write_all(resp.as_bytes());
                let _ = s.flush();
            }
        });
        port
    }

    #[test]
    fn service_worker_intercepts_fetch_uses_cache_and_passes_through() {
        let cache = std::env::temp_dir().join(format!("prism_sw_it_{}.bin", std::process::id()));
        std::env::set_var("PRISM_SW_CACHE", &cache);
        let port = spawn_server();
        let o = Opts {
            width: 400.0, height: 300.0, out: String::new(), scroll: 0.0,
            dump_dom: false, dump_layout: false, stats: false, text: false,
            images: false, threads: 1, click: None, base_url: None, base_dir: None,
            scripts: true, gui: false, scale: 1.0,
        };
        let page = load_page(&format!("http://127.0.0.1:{port}/index.html"), &o).expect("load sw page");
        let logs = page.js.as_ref().unwrap().logs.clone();
        let scope = format!("reg:http://127.0.0.1:{port}/");
        assert!(logs.iter().any(|l| l == &scope), "logs={logs:?}");
        assert!(logs.iter().any(|l| l == "st:201:yes:true"), "logs={logs:?}");
        assert!(logs.iter().any(|l| l == r#"sw-body:{"from":"sw"}"#), "logs={logs:?}");
        assert!(logs.iter().any(|l| l == "pass-body:PASSTHROUGH"), "logs={logs:?}");
        assert!(logs.iter().any(|l| l == "cache-body:HIT-FROM-CACHE"), "logs={logs:?}");
        assert!(logs.iter().any(|l| l == r#"net-body:{"from":"network"}"#), "logs={logs:?}");
        // 注销后不再拦截
        assert!(crate::sw::unregister(&scope[4..]));
        let _ = std::fs::remove_file(&cache);
    }
}

#[cfg(test)]
mod p8_ext_tests {
    use super::*;

    #[test]
    fn webextension_background_content_script_messaging_storage_and_permissions() {
        let _guard = crate::TEST_GLOBAL_LOCK.lock().unwrap_or_else(|e| e.into_inner());
        let base = std::env::temp_dir().join(format!("prism_p8_ext_{}", std::process::id()));
        let ext_root = base.join("exts");
        let store = base.join("store");
        let ext_dir = ext_root.join("hub-ext");
        let _ = std::fs::create_dir_all(&ext_dir);
        let _ = std::fs::create_dir_all(&store);
        std::fs::write(
            ext_dir.join("manifest.json"),
            r#"{
              "manifest_version": 3,
              "name": "Hub Ext",
              "version": "1.2.3",
              "description": "p8 test extension",
              "permissions": ["storage", "tabs", "action"],
              "host_permissions": ["*://*/*"],
              "background": { "scripts": ["bg.js"] },
              "action": { "default_title": "Hub" },
              "messages": { "greet": { "message": "Hello from i18n" } },
              "content_scripts": [
                { "matches": ["*://*/*"], "js": ["cs.js"], "run_at": "document_start" }
              ]
            }"#,
        )
        .unwrap();
        std::fs::write(
            ext_dir.join("bg.js"),
            r#"
var seenInstalled = false;
chrome.runtime.onInstalled.addListener(function(d) { seenInstalled = true; });
chrome.runtime.onMessage.addListener(function(msg, sender, sendResponse) {
  if (msg && msg.type === 'ping') {
    chrome.storage.local.set({ pings: msg.n }, function() {});
    chrome.action.setBadgeText({ text: 'P' + msg.n });
    chrome.tabs.query({ active: true }, function(tabs) {
      sendResponse({ pong: msg.n + 1, url: tabs.length ? tabs[0].url : 'none', installed: seenInstalled });
    });
    return true;
  }
  if (msg && msg.type === 'get') {
    chrome.storage.local.get(['pings'], function(r) { sendResponse(r); });
    return true;
  }
});
"#,
        )
        .unwrap();
        std::fs::write(
            ext_dir.join("cs.js"),
            r#"
console.log('cs:' + chrome.runtime.id);
console.log('manifest:' + chrome.runtime.getManifest().name + ':' + chrome.runtime.getManifest().version);
console.log('i18n:' + chrome.i18n.getMessage('greet'));
console.log('before-page-script:' + (typeof window.__page_marker));
chrome.runtime.sendMessage({ type: 'ping', n: 41 }, function(resp) {
  console.log('pong:' + (resp ? resp.pong : 'none') + ':' + (resp ? resp.url : '') + ':' + (resp ? resp.installed : ''));
});
chrome.runtime.sendMessage({ type: 'get' }, function(resp) { console.log('stored:' + (resp && resp.pings)); });
chrome.action.getBadgeText({}, function(t) { console.log('badge:' + t); });
chrome.permissions.contains({ permissions: ['storage'], origins: [] }, function(ok) { console.log('hasStorage:' + ok); });
chrome.permissions.contains({ permissions: ['webRequest'], origins: [] }, function(ok) { console.log('hasWebReq:' + ok); });
chrome.permissions.getAll(function(p) { console.log('allPerms:' + p.permissions.join(',')); });
"#,
        )
        .unwrap();
        std::env::set_var("PRISM_EXTENSIONS_DIR", &ext_root);
        std::env::set_var("PRISM_EXT_STORAGE_DIR", &store);
        let page = base.join("page.html");
        std::fs::write(&page, r#"<!doctype html><html><head><script>window.__page_marker = 1;</script></head><body><p>ext</p></body></html>"#).unwrap();
        let o = Opts {
            width: 400.0, height: 300.0, out: String::new(), scroll: 0.0,
            dump_dom: false, dump_layout: false, stats: false, text: false,
            images: false, threads: 1, click: None, base_url: None, base_dir: None,
            scripts: true, gui: false, scale: 1.0,
        };
        let page = load_page(page.to_str().unwrap(), &o).expect("load ext page");
        let logs = page.js.as_ref().unwrap().logs.clone();
        let has = |pat: &str| logs.iter().any(|l| l.starts_with(pat));
        assert!(has("cs:hub-ext"), "logs={logs:?}");
        assert!(has("manifest:Hub Ext:1.2.3"), "logs={logs:?}");
        assert!(has("i18n:Hello from i18n"), "logs={logs:?}");
        assert!(has("before-page-script:undefined"), "logs={logs:?}");
        assert!(has("pong:42:"), "logs={logs:?}");
        assert!(logs.iter().any(|l| l.starts_with("pong:42:") && l.contains("page.html") && l.ends_with(":true")), "logs={logs:?}");
        assert!(has("stored:41"), "logs={logs:?}");
        assert!(has("badge:P41"), "logs={logs:?}");
        assert!(has("hasStorage:true"), "logs={logs:?}");
        assert!(has("hasWebReq:false"), "logs={logs:?}");
        assert!(has("allPerms:storage,tabs,action"), "logs={logs:?}");
        assert_eq!(crate::extwe::badge_text("hub-ext"), "P41");
        assert!(crate::extwe::background_running("hub-ext"));
        let saved = std::fs::read_to_string(crate::extwe::storage_dir().join("hub-ext.json")).unwrap_or_default();
        assert!(saved.contains("\"pings\": 41") || saved.contains("\"pings\":41"), "saved={saved}");
        std::env::remove_var("PRISM_EXTENSIONS_DIR");
        std::env::remove_var("PRISM_EXT_STORAGE_DIR");
        let _ = std::fs::remove_dir_all(&base);
    }
}
