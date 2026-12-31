# Prism / Onyx Architecture

**English** | [简体中文](ARCHITECTURE.zh-CN.md)

This document describes the algorithm choices, data structures, and implementation notes for each module of Onyx, the rendering engine behind Prism. For the full Chinese version with extended changelog and pitfall notes, see [ARCHITECTURE.zh-CN.md](ARCHITECTURE.zh-CN.md).

## 0. Overall data flow

```
source bytes
  -> HTML tokenizer / tree builder (html.rs) -> DOM tree (dom.rs)
  -> stylesheets: <style>, <link rel=stylesheet>, inline styles, UA stylesheet (css.rs)
  -> optional script execution (js.rs) with DOM host bindings
  -> style computation (style.rs): matching, specificity, cascade, inheritance, variables, calc()
  -> LayoutBox tree (layout.rs): block/inline/table/flex/grid/float/positioned/multicol
  -> rasterization (paint.rs): backgrounds, borders, text, images, layers, filters, transforms
  -> PNG encoding (png.rs + deflate.rs) or native window surface (window.rs / window_mac.rs)
```

A single rendering pass is deterministic. `PRISM_PROFILE=1` prints phase timings, and `--stats` prints DOM, stylesheet, box, line, image, script, and timing counts.

## 1. URL (`url.rs`)

Parses absolute and relative URLs, resolves references against a base URL, handles default ports, path normalization, query strings, fragments, percent encoding/decoding, and `data:` URIs. The same resolver is used for navigation, stylesheet and script fetching, image sources, and `fetch()` calls inside the JS engine.

## 2. Networking (`net.rs`)

HTTP/1.1 over TCP, with optional TLS through `rustls` and `ring`. Supports chunked transfer encoding, gzip response decompression, redirects, POST forms, and connection fallback across resolved addresses. Response reading terminates as soon as `Content-Length` bytes or a chunked terminator is received, avoiding the extra keep-alive wait imposed by some CDNs. Stylesheets, scripts, and images are fetched concurrently while preserving document order for style and script evaluation.

## 3. HTML and DOM (`html.rs`, `dom.rs`)

The tokenizer handles tags, attributes, comments, doctype, character references, raw-text elements, and implied end tags. The tree builder creates a lightweight arena-backed DOM with node IDs. It supports element traversal, class and attribute lookup, text nodes, parent/child/sibling relations, and the subset of DOM manipulation APIs exposed to JavaScript.

## 4. CSS and computed styles (`css.rs`, `style.rs`)

- `css.rs` parses rules, declarations, `@media`, `@keyframes`, `@font-face`, selectors, combinators, pseudo-classes, and pseudo-elements. Selectors are bucketed by their rightmost compound selector (ID, class, tag, universal) to avoid scanning every rule for every element.
- `style.rs` computes `ComputedStyle` values through the cascade: origin order, specificity, `!important`, inline styles, inheritance, CSS variables with fallback values, `calc()`, transform parsing (2D and 4x4 3D matrices), filters, transitions, animations, and viewport-relative lengths.
- Pseudo-elements `::before` and `::after` are materialized as real DOM nodes before style computation and then follow the normal layout and paint path.

## 5. Fonts (`font.rs`, `cff.rs`)

- TrueType support covers `head`, `hhea`, `maxp`, `cmap` formats 4 and 12, `hmtx`, `loca`, and `glyf` simple and compound glyphs.
- OpenType CFF support implements Type 1/2 charstrings, subroutines, flex operators, FontMatrix, and CID-keyed FDArray/FDSelect fonts.
- Glyph outlines are flattened from quadratic and cubic Beziers, filled with non-zero winding, and rasterized with 4x4 supersampling. Synthetic bold and italic are available.
- Font fallback tries the configured sans/serif/mono family, then CJK fonts, then any loaded face. Glyph bitmaps and advance widths are cached by `(glyph_id, quantized_size, synthetic_bold)`.

## 6. Layout (`layout.rs`)

The layout engine implements:

- Block formatting contexts with margin collapsing, auto margins, min/max width and height, `box-sizing`, and percentage resolution.
- Inline formatting contexts with line boxes, text run measurement, `text-align`, CJK line breaking, whitespace trimming, and atomic inline boxes (`inline-block`, inline replaced elements) positioned according to `vertical-align`.
- Tables with automatic column widths, explicit widths, colspan and rowspan occupancy grids, row height distribution, and `border-collapse`.
- Flex containers for row and column directions with `gap`, `flex-grow`, weighted `flex-shrink`, wrapping, `justify-content`, `align-items`, and `order`.
- Grid containers with explicit line/area/span placement, auto placement, px/fr/auto tracks, `repeat(auto-fill/auto-fit, minmax(...))`, spanning item sizing, and alignment.
- Floats tracked as boxes with per-line available intervals, relative positioning, absolute/fixed positioning against the nearest positioned ancestor, z-index stacking contexts, multi-column top-level distribution, and `table-layout: fixed`.
- Replaced elements use intrinsic dimensions and aspect ratio, with width/height constraints and `object-fit`-style scaling where supported.

## 7. Painting (`paint.rs`)

Painting walks the layout tree in paint order: backgrounds, borders, text, replaced content, then children. Key mechanisms:

- **Banded multithreading**: the canvas is split into horizontal bands; each worker owns its rows and uses a `Painter` with an `origin_x/origin_y`. Output is pixel-identical regardless of thread count.
- **Off-screen layers**: elements with `opacity < 1`, transforms, filters, or 3D projections are rendered into a sub-bitmap, transformed with inverse affine/homography mapping and bilinear sampling, then composited with source-over alpha.
- **Stacking contexts**: positioned elements with z-index are collected and painted in sorted order, including descendants promoted out of non-stacking-context ancestors.
- **Clipping**: `overflow: clip/hidden` intersects the current clip rectangle with the element's padding box; small hidden elements are skipped.
- Filters include brightness, contrast, saturation, grayscale, sepia, invert, hue-rotate, blur, opacity, and drop-shadow. Blur uses a separable sliding-window box blur.

## 8. Image codecs (`png.rs`, `jpeg.rs`, `gif.rs`, `svg.rs`, `webp.rs`, `vp8.rs`)

- **PNG**: all color types and bit depths, five filter types, dynamic Huffman decoding, and parallel encoding with DEFLATE.
- **JPEG**: baseline and progressive Huffman decoding, IDCT, 4:2:0/4:2:2/4:4:4/grayscale, and bilinear chroma upsampling.
- **GIF**: 87a/89a, global/local palettes, transparency, interlacing, and LZW.
- **SVG**: shapes, paths including elliptical arcs, transforms, fill/stroke, linear/radial gradients, text using the engine font rasterizer, `clipPath`, `viewBox`, and supersampled coverage.
- **WebP**: VP8L lossless with prefix codes, LZ77, color cache, and all four transforms; VP8 lossy key-frame decoding with boolean decoder, predictors, transforms, loop filtering, and fancy chroma upsampling. Animated WebP frames are decoded into `AnimImage`.
- Format dispatch is based on magic bytes; on macOS, ImageIO is kept only as a fallback when an internal decoder returns an error.

## 9. JavaScript (`js.rs`)

The engine uses an AST interpreter with lexical environments, closures, classes and prototype chains, arrow functions, exceptions with try/catch/finally, regular expressions, Promises, async/await, fetch through the native HTTP stack, DOM access, `addEventListener`, Canvas 2D, localStorage, `requestAnimationFrame`, and common built-ins. Execution has a step budget to avoid infinite loops. Current limitations include a synchronous async model, no setTimeout/setInterval, and only `get`/`set` Proxy traps.

## 10. Window and browser session (`session.rs`, `window.rs`, `window_mac.rs`)

- `session.rs` is platform-independent: tabs, history stacks, address editing, scrolling, hit testing, form submission, downloads, toolbar geometry, icon drawing, and composition into a bitmap.
- The browser chrome has two rows: a tab strip with close and new-tab buttons, and a toolbar with back, forward, reload, home, address bar, save, and downloads buttons. All icons are vector-drawn by the engine's `Painter`.
- `window.rs` is a thin X11 backend (Xlib FFI + `XPutImage`), used on Linux.
- `window_mac.rs` is a thin AppKit/CoreGraphics backend using an `NSView` subclass, `CALayer.contents`, and an `NSTimer` heartbeat to keep the macOS event loop responsive. It handles mouse, keyboard, scrolling, Retina backing scale, and IME composition.

## 11. Packaging (`pkg.rs`)

The engine implements its own gzip (RFC 1952), tar (ustar), ar, cpio (odc), xar, and SHA-1 routines. From these it produces:

- `--make-deb`: Debian package with control data and executable payload.
- `--make-pkg`: macOS flat package with Distribution, PackageInfo, and cpio.gz Payload. On macOS, `pkgbuild` is used when building the final installable package; `--bom` embeds a real Bom when generated with `mkbom`.
- `--make-tar`: portable tarball with `install.sh`, `.desktop` entry, and a generated PNG icon.
- `--make-app`: `Prism.app` bundle with `Contents/MacOS/prism` and `Info.plist`.

## 12. Testing

- Unit tests cover URL parsing, CSS parsing, custom properties and calc, selectors, layout tables/flex/grid/columns, transforms and filters, fonts, PNG/JPEG/GIF/WebP decoding, Canvas 2D, JS semantics, session behavior, and package round-trips.
- macOS: 103 tests pass. Linux: 102 tests pass.
- `PRISM_SELFTEST=1` runs a scripted session test covering wheel, hover, link click, back, new/close tab, address typing, and keyboard scrolling.
- `PRISM_GUI_SWEEP` drives synthetic mouse sweeps through a real macOS window to catch multithreaded reference-counting crashes.

## 13. Dependencies

The crate uses Rust standard library plus `rustls` and `ring` for TLS only. Window backends use system frameworks through direct FFI: `libX11` on Linux and AppKit/CoreGraphics on macOS. No GUI framework, rendering engine, font library, image codec, or JavaScript engine crate is linked.
