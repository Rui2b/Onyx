# Prism Browser · Onyx Engine

**English** | [简体中文](README.zh-CN.md)

Prism is a browser written **entirely from scratch in Rust**. Its rendering engine is called **Onyx** and the executable is `prism`. There is no Chromium, no WebKit, no Gecko, and no Servo: every stage from a TCP packet to a pixel on screen is implemented in this repository, including a native window layer for X11 and macOS.

- Browser repository: <https://github.com/Rui2b/Prism>
- Engine repository: <https://github.com/Rui2b/Onyx>
- Download 1.0: <https://github.com/Rui2b/Prism/releases/tag/1.0> (macOS arm64 pkg / zip, Linux deb / tar.gz, source zip)
- Architecture: [docs/ARCHITECTURE.md](docs/ARCHITECTURE.md) · [中文架构文档](docs/ARCHITECTURE.zh-CN.md)

```bash
cargo build --release
./target/release/prism examples/showcase.html --width 900 --height 10989 --out out/showcase.png --stats

# Open a real window; pages can be clicked and run their JavaScript
./target/release/prism examples/showcase.html --width 900 --height 640 --gui

# Self-packaging: Prism builds its own packages without dpkg-deb / xar / tar
./target/release/prism --make-deb dist/prism_1.0_amd64.deb
./target/release/prism --make-pkg dist/Prism-1.0.pkg
./target/release/prism --make-tar dist/prism-1.0-linux-x86_64.tar.gz
./target/release/prism --inspect-pkg dist/Prism-1.0.pkg
```

---

## 1. What is implemented from scratch

| Stage | Implementation | Dependency |
| --- | --- | --- |
| URL parsing / relative resolution / percent encoding | `src/url.rs` | Own code |
| HTTP/1.1 client (chunked, gzip, redirects) | `src/net.rs` | Own code |
| TLS 1.2 / 1.3 handshake and certificate validation | `src/net.rs` | `rustls` + `ring` |
| HTML tokenizer and tree builder | `src/html.rs` | Own code |
| CSS parser (selectors, `@media`, shorthands) | `src/css.rs` | Own code |
| Cascade / inheritance / computed style | `src/style.rs` | Own code |
| Layout (BFC / IFC / table / flex / grid / float / positioning) | `src/layout.rs` | Own code |
| TrueType outlines (`glyf`) + anti-aliased rasterizer | `src/font.rs` | Own code |
| OpenType CFF outlines (Type 2 charstrings, including CID) | `src/cff.rs` | Own code |
| Painting (backgrounds, radii, borders, text, images, layer compositing) | `src/paint.rs` | Own code |
| DEFLATE compression / decompression (LZ77 + Huffman) | `src/deflate.rs` | Own code |
| PNG encoder / decoder (adaptive filters) | `src/png.rs` | Own code |
| JPEG decoder (baseline + progressive, Huffman + IDCT) | `src/jpeg.rs` | Own code |
| GIF decoder (LZW, palettes, transparency, interlacing) | `src/gif.rs` | Own code |
| WebP lossless decoder (VP8L) | `src/webp.rs` | Own code |
| WebP lossy decoder (VP8 key frames) | `src/vp8.rs` | Own code |
| SVG rasterizer (paths, shapes, transforms, gradients, text, clipPath) | `src/svg.rs` | Own code |
| JavaScript engine (classes, prototypes, regex, Promise, async/fetch) | `src/js.rs` | Own code |
| Chrome and tabs (tab strip, toolbar icons, history, scrolling) | `src/session.rs`, `src/window.rs`, `src/window_mac.rs` | Thin FFI to X11 / AppKit + CoreGraphics |
| Canvas 2D (`fillRect`, paths, `arc`, text, `drawImage`, gradients, clips, transforms) | `src/canvas.rs` | Own code |
| Packages: gzip / tar / ar / cpio (odc) / xar / SHA-1 | `src/pkg.rs` | Own code |

The only third-party code is TLS (`rustls` + `ring`); cryptography should not be hand-written. No rendering, codec, font, compression, or scripting crates are used. About 24,000 lines of Rust across 24 modules, with 100+ unit tests and a release binary around 3.4 MB.

---

## 2. Rendering pipeline

```
URL -> HTTP(S) fetch -> HTML tokenizer + tree builder -> DOM
      |
   <style> / <link rel=stylesheet> + UA stylesheet -> CSS rules
      |
   [optional] Onyx JS engine executes page scripts (DOM and inline-style mutation)
      |
   selector matching -> specificity -> inheritance -> computed styles
      |
   LayoutBox tree -> layout: BFC / IFC / tables / flex / grid / floats / positioning
      |
   rasterization (horizontal bands, multi-threaded): backgrounds -> borders ->
   glyphs (4x4 supersampling) -> images -> opacity/transform/filter layers
      |
   row filtering + own DEFLATE + PNG chunks -> *.png
```

`--click x,y` runs `hit_path`, event bubbling, `click` dispatch, style/layout recomputation, and repaint.

---

## 3. Usage

```
prism <URL or local HTML path> [options]

  --out <file>      Output PNG path (default: prism-shot.png)
  --width <px>      Viewport width (default: 1200)
  --height <px>     Viewport height (default: 900)
  --scroll <px>     Scroll offset before screenshot
  --threads <n>     Raster/encoding threads (default: CPU count)
  --stats           Print DOM / layout / script / timing statistics
  --dump-dom        Print serialized DOM
  --dump-layout     Print box tree geometry
  --text            Print plain text (no script/style content)
  --no-images       Skip image loading
  --no-scripts      Skip page JavaScript
  --click x,y       Simulate a click at (x,y), then repaint
  --gui             Open a real window (X11 or AppKit)
  --make-deb <file> Build a Debian package
  --make-pkg <file> Build a macOS flat package
  --bom <file>      Include a Bom file in a macOS package
  --make-tar <file> Build a portable Linux tarball
  --inspect-pkg     Parse and verify a .pkg
  --make-app <dir>  Build Prism.app for macOS
```

Fonts can be overridden with `PRISM_FONT_SANS`, `PRISM_FONT_SERIF`, `PRISM_FONT_MONO`, and `PRISM_FONT_CJK` (`RUMA_*` aliases are kept).

Examples:

```bash
./target/release/prism examples/showcase.html --width 900 --height 10989 --out out/showcase.png --stats
./target/release/prism https://example.com --width 900 --height 600 --out out/example.png
./target/release/prism examples/showcase.html --click 150,6000 --out out/after.png --stats
./target/release/prism examples/showcase.html --width 900 --height 640 --gui
```

---

## 4. Screenshots (rendered by Onyx itself)

| File | Description |
| --- | --- |
| `docs/screenshots/showcase-top.png` | Pipeline and built-in module list |
| `docs/screenshots/showcase-layout.png` | Tables (colspan/rowspan), flex (wrap/shrink), grid |
| `docs/screenshots/showcase-effects.png` | Floats, positioning, opacity, transforms, z-index |
| `docs/screenshots/showcase-media.png` | PNG / GIF / SVG / JPEG / WebP |
| `docs/screenshots/showcase-script.png` | JS engine and click interaction |
| `docs/screenshots/showcase-cjk.png` | CID-keyed CFF CJK fonts |
| `docs/screenshots/showcase-shell.png` | Window layer: tab strip, history, scrollbar |
| `docs/screenshots/showcase-limits.png` | Honest list of unsupported features |
| `docs/screenshots/showcase-full.png` | Full-page long screenshot |
| `docs/screenshots/prism-window.png` | Real X11 window with tabs and scrollbar |
| `docs/screenshots/prism-click.png` | Clicked buttons in the window |
| `docs/screenshots/prism-tabs.png` | Three tabs opened with Ctrl+T |
| `docs/screenshots/example-com.png` | example.com |

---

## 5. Performance

Release build, 900×10989 showcase page, 2-core machine:

| Threads | Style | Layout | Paint | PNG encode | Total |
| --- | --- | --- | --- | --- | --- |
| 1 | 1.5 ms | 1.2 ms | 313.2 ms | 581.3 ms | **1025 ms** |
| 2 | 2.1 ms | 1.3 ms | 232.4 ms | 292.1 ms | **648 ms** |

- **Painting** splits the canvas into horizontal bands; each thread rasterizes its own rows and results are assembled into the full page. `--threads 1` and `--threads 2` produce pixel-identical output.
- **Encoding** filters rows in parallel; DEFLATE splits input into independent fixed-Huffman blocks and bit-concatenates them into one valid stream.

M1 Mac (1200×780, apple.com, all images, scripts disabled): about 3.06 s total including image fetch and decode; style 22 ms, layout 0.9 ms, paint 38 ms, PNG encoding 17 ms; GUI first frame about 129 ms at Retina 2400×1496.

---

## 6. Capabilities

### HTML / DOM
Full tokenizer and tree builder with entity decoding, void elements, raw-text elements (`script`, `style`, `textarea`, `title`), attributes, comments, and query APIs used by the JS engine.

### CSS
- Selectors: tag, `.class`, `#id`, `[attr]`, `:first-child`, `:last-child`, `:nth-child()`, `:root`, `:link`, `:hover`, `:focus`, `:active`; descendant, child, adjacent-sibling, and general-sibling combinators.
- Properties: display (block/inline/inline-block/none/table/flex/grid), colors, fonts, line-height, text-align, white-space, text-decoration, margins/padding, borders, sizing, min/max, border-radius, list styles, vertical-align, flex properties (wrap/shrink/order), grid templates/areas/placement/repeat(auto-fill/auto-fit)/gap, transitions, animations and `@keyframes`, border-collapse, position, offsets, floats, clear, z-index, opacity, 2D and 3D transforms with `perspective`, filters, `@media` width queries, viewport units, `light-dark()`, `position: sticky`.
- CSS variables with fallbacks and 16-level substitution limit; `calc()` with unit-aware evaluation; cascade with specificity, inheritance, `!important`, inline styles, and source order.

### Layout
- BFC/IFC, margin collapsing, auto margins, `max-width` centering, inline boxes, text alignment, CJK line breaking, `<pre>` whitespace.
- Atomic inline-block boxes with baseline/top/middle/bottom alignment and shrink-to-fit width.
- Tables with automatic column widths, colspan/rowspan, and `border-collapse`.
- Flex row/column, gap, grow, shrink, wrap, justify-content, align-items, order.
- Grid placement by line/area/span, explicit and auto placement, px/fr/auto tracks, `repeat(auto-fill/auto-fit, minmax(...))`, spanning items, alignment.
- Floats with per-line available intervals, relative/absolute/fixed positioning, z-index stacking contexts.
- Multi-column top-level block distribution and `table-layout: fixed`.

### Painting & fonts
- Backgrounds, rounded corners, independent borders, anti-aliased text, image scaling, list markers, underlines.
- Off-screen layers for opacity, transforms (including 3D homography), and filters (brightness, contrast, saturation, grayscale, sepia, invert, hue-rotate, blur, drop-shadow), with bilinear resampling and correct z-order.
- TrueType `glyf` (simple and compound), OpenType CFF Type 1/2 charstrings including CID-keyed fonts, TTC collections, synthetic bold/italic, 4×4 supersampled glyphs, fallback chain including CJK fonts.

### Images
- PNG (all color types and bit depths, five filters, dynamic Huffman path).
- JPEG baseline and progressive, 4:2:0/4:2:2/4:4:4/grayscale, bilinear chroma upsampling.
- GIF 87a/89a with local/global palettes, transparency, interlacing, LZW.
- SVG shapes, paths including arcs, transforms, fill/stroke, linear/radial gradients, text, clipPath, viewBox.
- WebP lossless (VP8L) and lossy (VP8) decoders, animated WebP, plus fallback to macOS ImageIO on macOS.
- CSS `::before` / `::after` materialization and `@font-face` registration (TrueType/OpenType).

### JavaScript
Classes and prototype chains, arrow functions, try/catch/finally, regular expressions, Promise/async/await/fetch, DOM queries and mutation, `addEventListener`, classList, style, localStorage, Canvas 2D, `requestAnimationFrame`, console, JSON, Math, and common string/number methods.

### Browser UI
- **Two-row interface with visible icon buttons and shortcuts.** Row 1 is the tab strip with a `×` close button and `＋` new-tab button. Row 2 is the toolbar: back, forward, reload, and home on the left; address bar in the middle; save-page and downloads buttons on the right. All icons are vector-drawn by Onyx, with hover highlights and disabled states. Shortcuts: Ctrl+T, Ctrl+W, Ctrl+Tab, Ctrl+L, Ctrl+S, Ctrl+J, Alt+Left/Right, PageUp/PageDown, Home/End, j/k.
- Per-tab history stack, scroll position restoration, draggable scrollbar, wheel scrolling.
- Hit testing through layout boxes and line runs, link navigation, form encoding and GET/POST submission, download list.
- Native window backends: X11 (`src/window.rs`) and macOS AppKit/CoreGraphics (`src/window_mac.rs`) with a shared platform-independent session layer (`src/session.rs`).

### Packaging
Prism creates its own `.deb`, `.tar.gz`, `.pkg`, and `.app` outputs using self-written gzip, tar, ar, cpio, xar, and SHA-1 implementations. On macOS, a flat package built with `--bom` installs into `/Applications/Prism.app`.

---

## 7. Known limitations

- CSS: no `mask`, `backdrop-filter`, `column-span`, `subgrid`, `break-inside`; media queries cover width only; gradients are basic; multi-column does not split inside a block.
- Images: no AVIF, HEIF, or JPEG XL; JPEG is 8-bit RGB/grayscale only; SVG has no filters or masks.
- JavaScript: no real event loop yet, no `setTimeout`/`setInterval`; `Proxy` supports `get` and `set`; some complex page scripts fail with syntax errors and event listeners are limited.
- Canvas: 2D only, no WebGL.
- Compression: gzip/deflate only, no brotli.
- Fonts: WOFF/WOFF2 are skipped (TrueType/OpenType fallback is used).

The complete Chinese changelog and detailed implementation notes are in [README.zh-CN.md](README.zh-CN.md) and [docs/ARCHITECTURE.zh-CN.md](docs/ARCHITECTURE.zh-CN.md).

---

## 8. Project layout

```
src/
  url.rs net.rs html.rs css.rs style.rs layout.rs paint.rs
  font.rs cff.rs png.rs jpeg.rs gif.rs svg.rs webp.rs vp8.rs
  deflate.rs js.rs canvas.rs pkg.rs
  session.rs window.rs window_mac.rs
  main.rs
docs/        architecture notes and screenshots
examples/    showcase pages
tests/       integration tests
```

## 9. Building and testing

```bash
cargo build --release
cargo test --release
```

Test counts: 103 passed on macOS, 102 passed on Linux.

Mac packaging commands:

```bash
./target/release/prism --make-app /tmp/Prism.app
codesign --force --deep --sign - /tmp/Prism.app
pkgbuild --root /tmp/stage --identifier com.onyx.prism --version 1.0 \
  --install-location / --ownership recommended --timestamp=none dist/Prism-1.0.pkg
```

## 10. License

Onyx is dual-licensed under either of the following licenses, at your option:

- **BSD 2-Clause License** — see `LICENSE-BSD-2-Clause`
- **GNU Lesser General Public License v2.1** — see `COPYING.LESSER` (used together with the GNU GPL v2 in `COPYING`)

SPDX expression: `BSD-2-Clause OR LGPL-2.1-only`
