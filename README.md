# Prism Browser · Onyx Engine

**English** | [简体中文](README.zh-CN.md)

Prism is a browser written **entirely from scratch in Rust**. Its rendering engine is called **Onyx** and the executable is `prism`. There is no Chromium, no WebKit, no Gecko, and no Servo: every stage from a TCP packet to a pixel on screen is implemented in this repository, including native window layers for X11, macOS AppKit and Win32/GDI.

- Browser repository: <https://github.com/Rui2b/Prism>
- Engine repository: <https://github.com/Rui2b/Onyx>
- Download 1.0: <https://github.com/Rui2b/Prism/releases/tag/1.0> (single-file installers: macOS universal pkg for Intel and Apple Silicon, Linux amd64 / arm64 deb, Windows x86_64 / arm64 setup.exe)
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
./target/release/prism --make-win dist/prism-1.0-windows-x86_64.zip --arch x86_64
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
| OpenType CFF2 outlines and variable fonts (`fvar`/`avar`/`gvar`/`HVAR`, `blend`) | `src/varfont.rs`, `src/cff.rs` | Own code |
| Painting (backgrounds, radii, borders, text, images, layer compositing) | `src/paint.rs` | Own code |
| DEFLATE compression / decompression (LZ77 + Huffman) | `src/deflate.rs` | Own code |
| WOFF1 sfnt rebuild / WOFF2 decompression | `src/fontweb.rs` | Own code + `wuff` (WOFF2 / Brotli decode) |
| BMP / ICO / TIFF decoders | `src/imgmore.rs` | Own code |
| PNG encoder / decoder (adaptive filters) | `src/png.rs` | Own code |
| JPEG decoder (baseline + progressive, Huffman + IDCT) | `src/jpeg.rs` | Own code |
| GIF decoder (LZW, palettes, transparency, interlacing) | `src/gif.rs` | Own code |
| WebP lossless decoder (VP8L) | `src/webp.rs` | Own code |
| WebP lossy decoder (VP8 key frames) | `src/vp8.rs` | Own code |
| SVG rasterizer (paths, shapes, transforms, gradients, text, clipPath) | `src/svg.rs` | Own code |
| JavaScript engine (classes, prototypes, regex, Promise, async/fetch) | `src/js.rs` | Own code |
| Chrome and tabs (tab strip, toolbar icons, history, scrolling) | `src/session.rs`, `src/window.rs`, `src/window_mac.rs` | Thin FFI to X11 / AppKit + CoreGraphics |
| Canvas 2D (`fillRect`, paths, `arc`, text, `drawImage`, gradients, clips, transforms) | `src/canvas.rs` | Own code |
| WebGL 1.0 (software rasterizer + GLSL ES 1.0 subset interpreter) | `src/webgl.rs` | Own code |
| Service Worker + Cache Storage | `src/sw.rs`, `src/js.rs` | Own code |
| Packages: gzip / tar / ar / cpio (odc) / xar / SHA-1 | `src/pkg.rs` | Own code |

The only third-party code is TLS (`rustls` + `ring`) and `wuff` (a small no_std WOFF2/Brotli decoder used only to unpack WOFF2 containers into sfnt tables, after which Onyx's own font reader takes over). No rendering, image codec, or scripting crates are used. About 65,000 lines of Rust across 47 modules, with tests passing on macOS and Linux (P13: 202 on Linux, 202 on macOS; see section 9 for counts), and a release binary around 5 MB.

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
  --make-win <file> Build a portable Windows zip
  --binary <file>   Package the given binary (cross-arch packaging)
  --arch <arch>     Target arch for deb/win packages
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
- BMP (24/32-bit, bottom-up and top-down), ICO/CUR (embedded BMP DIB payloads) and uncompressed TIFF (little/big endian RGB) decoders, plus a macOS ImageIO fallback for other variants.
- CSS `::before` / `::after` materialization and `@font-face` registration for TrueType/OpenType, WOFF1 (rebuilt into sfnt tables with the in-house DEFLATE decoder) and WOFF2 (Brotli-decompressed into sfnt and loaded through the same font reader).

### JavaScript
Classes and prototype chains, arrow functions, try/catch/finally, regular expressions, Promise/async/await/fetch, DOM queries and mutation, `addEventListener`, classList, style, localStorage, Canvas 2D, `requestAnimationFrame`, console, JSON, Math, and common string/number methods. The JS state persists across events and frames; `setTimeout`/`setInterval` run on a real timer queue driven by the frame loop; `document.cookie` shares a persistent cookie jar with network requests; `fetch` enforces same-origin/CORS rules and supports request methods, headers, bodies and response headers.
- **SPA support:** `history.pushState` / `replaceState` / `back` / `forward` / `go` with same-origin checks, forward-stack truncation, URL/base-URL/location sync without reload, `popstate` and `hashchange` events (with `state`), `document.readyState` transitions (`loading` → `interactive` → `complete`) with `readystatechange`, `DOMContentLoaded` and `load`; `onclick`/`onpopstate`/`on*` property handlers; `MutationObserver` (`childList`, `subtree`, `attributes`, `characterData`, `takeRecords`, `disconnect`).
- **Web Components / Shadow DOM:** global `Event`, `CustomEvent`, `Node`, `Element`, `DocumentFragment`, `Document`, `Window`, `HTMLElement`, `MutationObserver`, `customElements` (`define`/`get`/`whenDefined`); up to prototype-chain method/getter lookup on custom element classes; `attachShadow`/`shadowRoot`, `shadowRoot.querySelector(All)` scoping, `template.content` cloning, `cloneNode`, `matches`, `closest`, `getRootNode`, `replaceWith`/`prepend`/`before`/`after`, `connectedCallback`/`disconnectedCallback`; dynamic and shadow `<style>` are re-collected on render and shadow styles are scoped to their host/container, with `:host` / `:host(.class)` support.
- **P9 font features (variable fonts + WOFF2 CFF/CFF2):** `src/varfont.rs` is a new from-scratch OpenType variations module: `fvar` (axes + normalization), `avar` segment maps, ItemVariationStore / VarData region scalars (short and long words, delta set index maps), HVAR advance deltas, `gvar` glyph deltas (packed point numbers and packed deltas, shared and embedded peak tuples, intermediate regions, shared/private point numbers) and the CFF2 VariationStore (`Cff2Var`). `src/cff.rs` gained a CFF2 reader (`Cff2Font`: 32-bit CHARSTRING indexes, vstore in the Top DICT, FDArray/FDSelect) and the Type 2 interpreter now executes CFF2 `vsindex` and `blend` (blending default values with inline deltas weighted by region scalars). `src/font.rs` parses the `fvar`/`avar`/`gvar`/`HVAR`/`CFF2` tables, applies `gvar` deltas to `glyf` outlines (simple and composite glyphs), renders CFF2 outlines at the requested weight, varies horizontal advances through HVAR, and the paint/layout/measure paths now pass the real numeric `font-weight` instead of a bold flag, so `font-weight: 400..700` interpolates continuously for `glyf` and CFF2 variable fonts, including variable fonts wrapped in WOFF2. Synthetic bolding is skipped when the face has a real `wght` axis. Fonts without variation tables behave exactly as before. Tests: `tests/fixtures/{varbold.ttf,varbold.woff2,cff2.otf,cff2.woff2,cff.otf,cff.woff2}` generated with fontTools verify glyph bounds at weight 400 and 700 for TTF/WOFF2 and CFF2/OTF. Not implemented after P9 (honest status): GPU hardware rasterization/compositing, built-in H.264/HEVC/VP9/AV1 decoding, and built-in AVIF/HEIF/JPEG XL decoders on Linux/Windows. (HTTP/3 was completed in P10; the screen-reader bridges for all three platforms were completed in P12.)
- **P10 HTTP/3 (QUIC v1):** `src/http3.rs` (about 1,500 lines) is a from-scratch HTTP/3 client on a self-written QUIC v1 transport: variable-length integers, Initial/Handshake/1-RTT packet protection and header protection (rustls provides only the TLS 1.3 QUIC handshake and packet-protection keys), CRYPTO/STREAM/ACK/MAX_DATA/MAX_STREAMS/NEW_CONNECTION_ID/PATH_CHALLENGE/HANDSHAKE_DONE/CONNECTION_CLOSE frames, per-space CRYPTO reassembly, multi-stream reassembly with offsets and FIN, PTO retransmission (300 ms doubling to 3 s, 5 retries), a control stream and SETTINGS (QPACK_MAX_TABLE_CAPACITY=0, BLOCKED_STREAMS=0), QPACK encoder and decoder on the unidirectional streams (static table of 99 entries from RFC 9204 plus literal names/values, Huffman decoder built from the RFC 7541 code table in `src/hpack_tables.rs`), and HTTP/3 HEADERS/DATA/trailers/GOAWAY on request streams. Integration in `src/net.rs`: responses carrying `alt-svc: h3=…` are cached per host (honouring `ma=`, capped at 7 days) and later requests to that host try HTTP/3 first; `PRISM_HTTP3=1` forces HTTP/3 for all HTTPS URLs, `PRISM_HTTP3_HOSTS=host[:port],…` selects hosts explicitly, `PRISM_HTTP3=0` disables it, and any failure (including a 60-second negative cache per host) silently falls back to the TCP HTTP/2/HTTP/1.1 path; cookies and gzip/deflate decoding work the same as on the TCP paths. Verified against a local `aioquic` HTTP/3 server: `GET /` (200), `GET /hdr` (custom response headers, including Huffman-coded names/values and a Set-Cookie), `GET /big` (64 KiB body reassembled across packets), and `POST /echo` (request body and headers echoed back), plus an end-to-end `net::fetch` test. Still not implemented on this round's list (honest status): GPU hardware rasterization/compositing, built-in H.264/HEVC/VP9/AV1 decoding, and built-in AVIF/HEIF/JPEG XL decoders on Linux/Windows. (The screen-reader bridges were completed in P12.)
- **P11 Linux AT-SPI accessibility bridge (`src/a11y_atspi.rs`):** the Onyx accessibility tree (role, accessible name, value/description, checked/expanded/disabled state) is now published on the Linux accessibility bus as `org.a11y.atspi.Accessible` objects (`/org/a11y/atspi/accessible/root` for the application, `/org/a11y/atspi/accessible/1` for the document frame, then one path per node) and registered with `org.a11y.atspi.Registry` through `org.a11y.atspi.Socket.Embed`. libdbus is loaded at runtime with `dlopen` (no build-time dependency); the bus address comes from `AT_SPI_BUS_ADDRESS`, `org.a11y.Bus.GetAddress` on the session bus, or `DBUS_SESSION_BUS_ADDRESS`. Served interfaces: `org.a11y.atspi.Accessible` (`GetChildAtIndex`, `GetChildren`, `GetRole`, `GetRoleName`, `GetLocalizedRoleName`, `GetState`, `GetAttributes`, `GetInterfaces`, properties `Name`, `Description`, `Parent`, `Children`, `Role`, `Interfaces`, `ChildCount`), `org.a11y.atspi.Action` on interactive nodes (`GetActions`, `DoAction`, `GetActionName`, `GetLocalizedActionName`, `GetActionDescription`, `GetKeyBinding`, property `NActions`; `DoAction(0)` queues the DOM node and the GUI session activates it via `activate_a11y_node` on the next frame), `org.a11y.atspi.Text` on textual nodes (heading, paragraph, link, button, text boxes, labels, table cells: `GetText`, `GetCharacterCount`, `GetCharacterAtOffset`, `GetTextAtOffset`, `GetSelectionCount`, `GetCaretOffset`, read-only `SetCaretOffset`, `GetAttributes`; text is the node's accessible name/value, read-only), `org.freedesktop.DBus.Properties` (`Get`, `GetAll`, read-only `Set`) and `Introspect`. The snapshot is refreshed on every GUI render; `PRISM_A11Y_BRIDGE=1 prism page.html` serves a loaded page headlessly for testing (verified inside `dbus-run-session` with a D-Bus client: application -> document frame `Bridge Test` -> heading `Hello World`, push button `Click me`, link `Link text`, check box `Agree` with state words). Left for later at P11 and completed in P12: the AT-SPI `Component` interface and change-event signals, Text caret/selection and editing, the macOS VoiceOver (NSAccessibility) bridge and the Windows Narrator/UIA bridge (see the P12 bullet). Still not implemented: GPU hardware rasterization/compositing, built-in H.264/HEVC/VP9/AV1 decoding, and built-in AVIF/HEIF/JPEG XL decoders on Linux/Windows.

- **P12 screen-reader bridges on all three platforms (`src/a11y_atspi.rs`, `src/a11y_mac.rs`, `src/a11y_uia.rs`):** (a) Linux AT-SPI completion: `org.a11y.atspi.Component` (`Contains`, `GetAccessibleAtPoint`, `GetExtents`, `GetPosition`, `GetSize`, `GetLayer`, `GetMDIZOrder`, `GetAlpha`, `GrabFocus`; rectangles come from the layout boxes plus scroll offset and point hits return the deepest containing node), `org.a11y.atspi.Text` selection and caret (`GetSelection`, `AddSelection`, `SetSelection`, `RemoveSelection`, `GetRangeExtents`, `GetAttributeRun`, `GetDefaultAttributeSet`, `GetAllAttributes`, writable `SetCaretOffset`), `org.a11y.atspi.EditableText` (`SetTextContents`, `InsertText`, `DeleteText` really write back into the DOM input; `CopyText`/`CutText`/`PasteText` return false), a real `CaretOffset` in `Properties` (it was hard-coded to 0) and a `focused` state bit, plus change-event signals on `org.a11y.atspi.Event.Object` (`PropertyChange`, `StateChanged`, `ChildrenChanged`, `TextChanged` with delete and insert, `ValueChanged`, `TextCaretMoved`, `TextSelectionChanged`, `BoundsChanged`) emitted by diffing the old and new snapshot on every frame. Verified in `dbus-run-session` with Xvfb and a python dbus_next client: document/heading/button/entry extents, `Contains(center)=true` / outside false, `GetAccessibleAtPoint` hitting the heading and the push button, `InsertText(0,"hello",5)` giving `Text="hello"` and `CaretOffset=5` with `TextChanged ["insert",0,5,"hello"]` and `ValueChanged` events, `SetSelection(0,0,5)` giving `SelectionCount=1` and `TextSelectionChanged`, `RemoveSelection` back to 0, `SetCaretOffset(2)` giving `TextCaretMoved`, `DeleteText(1,3)` giving `"hlo"`, `SetTextContents("你好")` giving `CharacterCount=2`, `GrabFocus` setting the focused bit, and checkbox `DoAction(0)` raising `StateChanged ["checked",4,1]`. (b) macOS VoiceOver (`src/a11y_mac.rs`, about 1,000 new lines): a `PrismA11yElement` NSObject subclass is built at runtime with the objc runtime and `class_addMethod` (`accessibilityRole/Label/Title/Value/Children/Parent/Window/Frame/ActionNames/accessibilityPerformPress/accessibilityEnabled/accessibilityFocused/setAccessibilityFocused:/accessibilitySelectedTextRange/setAccessibilitySelectedTextRange:/accessibilityNumberOfCharacters/accessibilitySelectedText/setAccessibilityValue:`); roles map heading→AXHeading, paragraph→AXStaticText, link→AXLink, button→AXButton, textbox→AXTextField, searchbox→AXSearchField, checkbox→AXCheckBox, radio→AXRadioButton, slider→AXSlider, combobox→AXPopUpButton, spinbutton→AXIncrementor, img→AXImage, document→AXWebArea; the window view is an accessibility element whose `accessibilityChildren` is the document AXWebArea, frames are converted to screen coordinates with `convertRect:toView:nil` + `convertRectToScreen:`, and value/title/layout/focus changes post `NSAccessibilityValueChangedNotification`/`TitleChanged`/`LayoutChanged`/`FocusedUIElementChanged`; AXPress, value writes and selection edits are queued and written back to the DOM by `Session::render` on the next frame. Mac self-test on aarch64 (`PRISM_A11Y_MAC_SELFTEST=quit`): the tree reads back as `AXWebArea "Bridge Test"` → `AXHeading "Hello World"`, `AXButton "Click me"` (AXPress), `AXLink "Link text"` (AXPress), `AXCheckBox "Agree"` (value false, AXPress), `AXTextField "Search"`, `AXTextField "abc"`; `accessibilityPerformPress(AXCheckBox)` returns true and the checkbox reads back true afterwards and is republished. Honest status: not verified end-to-end with VoiceOver actually turned on; `AXIsProcessTrusted=false` (the terminal lacks the Accessibility permission, so the AXAPI client-side probe was skipped); a textarea is still reported as AXTextField because A11yNode carries no tag name. (c) Windows Narrator / UI Automation (`src/a11y_uia.rs`): hand-written COM vtables implement `IRawElementProviderSimple`, `IRawElementProviderFragment`, `IRawElementProviderFragmentRoot` (IIDs taken from the MinGW-w64 `uiautomationcore.h`: `d6dd68d1-…`, `f7063da8-…`, `620ce2a5-…`), `IInvokeProvider`, `IToggleProvider`, `IValueProvider` (`SetValue` writes back to the DOM) and `ISelectionItemProvider`; the window procedure handles `WM_GETOBJECT` (`UiaRootObjectId=-25` and `OBJID_CLIENT=-4`) and hands the root to `UiaReturnRawElementProvider`; `ElementProviderFromPoint` hit-tests screen coordinates, `GetFocus` returns the focused node, `Navigate` supports Parent/NextSibling/PreviousSibling/FirstChild/LastChild and `GetRuntimeId` returns `[42, node+1]`; every frame publishes a snapshot, value/name/toggle changes go out through `UiaRaiseAutomationPropertyChangedEvent`, focus through `UiaRaiseAutomationEvent(UIA_AutomationFocusChangedEventId)` and child changes through `UiaRaiseStructureChangedEvent`; Narrator's Invoke/Toggle/Select/SetValue are queued and executed by `Session::render` on the next frame; `GetPropertyValue` answers ControlType, Name, BoundingRectangle (VT_ARRAY|VT_R8), IsEnabled, IsKeyboardFocusable, HasKeyboardFocus, Value.Value, Value.IsReadOnly, IsInvokePatternAvailable, IsTogglePatternAvailable, IsValuePatternAvailable, IsSelectionItemPatternAvailable, Toggle.ToggleState and SelectionItem.IsSelected. Honest status: `ITextProvider` is not implemented (Narrator reads text through Name/Value); this was only cross-compiled and its import table checked to link `UiaReturnRawElementProvider`/`UiaRaiseAutomationEvent`/`UiaRaiseAutomationPropertyChangedEvent`/`UiaRaiseStructureChangedEvent` from `UIAutomationCore.dll` for both the x86_64 and aarch64 Windows targets — it has **not been run on real Windows and Narrator has not been tested**.
- **P13 engine completion pass (WebGL 1.0 gaps, CSS multi-column + backdrop clipping, declarative Shadow DOM):** `src/webgl.rs`: framebuffer objects (`createFramebuffer`/`deleteFramebuffer`/`isFramebuffer`/`bindFramebuffer`/`framebufferTexture2D`/`framebufferRenderbuffer`/`checkFramebufferStatus`; `clear` and `readPixels` operate on the bound FBO; `getParameter(FRAMEBUFFER_BINDING)`; a color texture attachment is flushed back into its texture on unbind/delete so it can be sampled with `texture2D`; depth/stencil texture attachments are rejected), renderbuffers (`createRenderbuffer`/`deleteRenderbuffer`/`isRenderbuffer`/`bindRenderbuffer`/`renderbufferStorage`; color RGBA4/RGB5_A1/RGB565, depth DEPTH_COMPONENT16, stencil STENCIL_INDEX8/DEPTH24_STENCIL8/DEPTH_STENCIL, format/attachment mismatches raise `INVALID_OPERATION`), a real 8-bit stencil buffer with `stencilFunc`/`stencilFuncSeparate`/`stencilOp`/`stencilOpSeparate`/`stencilMask`/`stencilMaskSeparate`/`clearStencil` and the seven stencil ops (KEEP/REPLACE/INCR/DECR/INVERT/INCR_WRAP/DECR_WRAP, saturating vs. wrapping as specified), `colorMask`, mipmaps (`generateMipmap` builds a box-filtered chain down to 1x1; all four NEAREST/LINEAR x MIPMAP_NEAREST/LINEAR minification filters are sampled at a per-fragment LOD derived from the varying's screen-space derivatives, LINEAR_MIPMAP_LINEAR is trilinear; `texImage2D`/`texSubImage2D` invalidate the chain), LINES/LINE_STRIP/LINE_LOOP primitives (DDA rasterizer), and the `OES_element_index_uint` / `WEBGL_debug_renderer_info` extension objects plus `getSupportedExtensions()`. Still absent from WebGL: cube/3D/compressed textures, transform feedback, GLSL preprocessing beyond `#define`, multiple render targets, depth/stencil texture attachments (`WEBGL_depth_texture`), MSAA, hardware acceleration. CSS (`src/style.rs`, `src/layout.rs`, `src/paint.rs`): `column-span: all` splits multi-column content into independent segments with full-width spanning blocks between them; `backdrop-filter` output is clipped to the rounded border box when `border-radius` is set. Declarative Shadow DOM (`src/dom.rs`, `src/html.rs`, `src/js.rs`): `<template shadowrootmode="open|closed">` is upgraded during parsing into a real shadow root under the host (scoped styles, `<slot>` projection, `shadowRoot` getter returns the parsed root, `attachShadow` reuses it instead of creating a duplicate, closed roots stay hidden from JS). Tests: 8 new P13 tests (FBO render-to-texture readback + sampling, stencil masking/stencilMask, LINES/LINE_STRIP, mipmap generation + LOD/trilinear sampling, renderbuffer FBO + extensions, column-span, rounded backdrop-filter clip, declarative Shadow DOM with slot projection). Honest status after P13 - still not done at engine level: GPU hardware rasterization/compositing (Metal/Vulkan/OpenGL), built-in H.264/HEVC/VP9/AV1 video decoding, built-in AVIF/HEIF/JPEG XL decoders on Linux/Windows, brotli content-encoding, `grid-template-rows: subgrid`, `prefers-color-scheme: dark`, multi-column block splitting with `break-inside: auto`, full HTTP/2 stream multiplexing, and runtime verification on real Windows hardware.
- **P8 engine, extension and media features:** WebExtension support completed (`extensions.rs`, `extwe.rs`, `js.rs`, `main.rs`): manifests are parsed as MV3 or MV2 (own small JSON parser), permissions are split into API permissions and host permissions (MV2 host patterns listed inside `permissions` are moved into host permissions), `content_scripts` arrays support `matches`, `exclude_matches`, multiple `js`/`css` entries and all three injection phases (`document_start` before page scripts, `document_end` after page scripts and before `load`, `document_idle` after load events), and the legacy flat `matches`/`js`/`css` manifest form keeps working (it is treated as trusted and granted `storage`/`tabs`/`action`). Background pages / service workers run in their own Onyx JS interpreter thread per extension (`background.service_worker` or `background.scripts` or `background.page` with its local `<script src>` list); the compatibility layer exposes `chrome.runtime` (`id`, `getManifest`, `getURL`, `getPlatformInfo`, `sendMessage`, `onMessage`, `onInstalled`, `connect` stub), `chrome.storage.local/sync/session` (`get`/`set`/`remove`/`clear`, persisted per extension as JSON on disk under `PRISM_EXT_STORAGE_DIR` or `~/.prism-ext-storage/<id>.json`), `chrome.tabs.query/get` for the current tab, `chrome.action` / `chrome.browserAction` (`setBadgeText`, `setBadgeBackgroundColor`, `setTitle`, `setPopup` and getters, `onClicked`), `chrome.permissions.contains/getAll/request/remove` and `chrome.i18n.getMessage/getUILanguage`; API calls are gated on the declared permissions. `runtime.sendMessage` from a content script reaches background `onMessage` listeners and returns the `sendResponse` value; `onInstalled` fires once when a background starts the first time. Not implemented: `runtime.connect` ports, `tabs.sendMessage` delivery to content scripts, cross-context `storage.onChanged` notifications, `scripting`, `webRequest`, `webNavigation`, `alarms`, `notifications`, `declarativeNetRequest`, extension popup pages / `web_accessible_resources`, and Chrome Web Store CRX packaging. Built-in video decoder (`vidnative.rs`): AVI (RIFF) demuxer (scans `hdrl`/`strl`/`movi`, reads `avih`/`strh`/`strf`, supports `rec ` lists) with Motion-JPEG (`MJPG`/`JPEG`/`dmb1`) frame decoding through Onyx's own JPEG decoder, plus raw MJPEG files (SOI..EOI split); frame time selection from stream scale/rate, container duration without ffprobe, bilinear scale to the 320x180 frame buffer. AVI/MJPEG files no longer need system `ffmpeg`; H.264/HEVC/VP9/AV1 still fall back to ffmpeg. Still not implemented on this round's list (honest status): HTTP/3 (QUIC), GPU hardware rasterization/compositing, built-in H.264/HEVC/VP9/AV1 decoding, built-in AVIF/HEIF/JPEG XL decoders on Linux/Windows, and WOFF2 CFF/CFF2 + variable font axes. (HTTP/3, the screen-reader bridges and the font items were completed in later rounds.)
- **P7 engine and JavaScript features:** WebGL 1.0 (`webgl.rs` + `<canvas>.getContext('webgl')`): self-written GLSL ES 1.0 subset interpreter (attributes, uniforms, varyings, vec/mat types, swizzles, built-in functions including `texture2D`, user functions, control flow) and a pure-Rust software rasterizer (triangles/strip/fan/points, depth test, scissor, cull face, blending, NEAREST/LINEAR texture sampling with wrap modes, `readPixels`, `drawArrays`/`drawElements`, typed arrays, about 200 GL constants); the canvas bitmap is published to layout/paint exactly like Canvas 2D. Not implemented: framebuffers/renderbuffers, stencil, cube/3D/compressed textures, extensions, mipmap generation, LINES primitives, GLSL preprocessor macros. Service Worker (`sw.rs`): `navigator.serviceWorker.register(script[, {scope}])` loads a local or HTTP worker script into its own Onyx JS interpreter thread; `self.addEventListener('fetch', ...)` / `onfetch` receive `FetchEvent` objects (`request.url/method/headers/text()`, `respondWith`, `waitUntil`, `passThroughOnException`) and `self.skipWaiting()` / `clients.claim()` are accepted (install/activate lifecycle events are not dispatched); page `fetch()` calls whose URL falls inside a registered scope (longest scope wins) are handed to the worker and its `respondWith` result — including multi-step promise chains — is returned to the page, otherwise the request passes through to the network. Cache Storage (`caches.open/has/delete/keys/match`, `cache.put/match/matchAll/add/addAll/delete/keys`) is persisted to `PRISM_SW_CACHE` (default `~/.prism-sw-cache.bin`); `Response`, `Headers` and `Request` constructors are available; `response.text()/json()/arrayBuffer()/clone()` return promises. Promise resolution now waits for pending predecessor promises and follows nested `then` chains.
- **P6 engine, network and update features:** HTTP/2 client over TLS (`http2.rs`): ALPN negotiates `h2` (falls back to HTTP/1.1 when the server or a middlebox does not allow it, or when `PRISM_HTTP2=0`), self-written HPACK encoder/decoder with static + dynamic tables and RFC 7541 Huffman decoding, frame handling for SETTINGS / HEADERS / CONTINUATION / DATA / WINDOW_UPDATE / PING / RST_STREAM / GOAWAY, connection and stream flow-control window updates, gzip/deflate decoding and cookie integration; one request per connection (no multiplexing, no server push, no HTTP/3). Self-installing auto-update: visible menu item “Install update” (last menu entry) and `prism --update` check the GitHub Release, download the platform asset with token support (stripping Authorization across hosts), extract the new executable straight from the `.pkg` (xar → cpio) or `.deb` (ar → tar) with our own parsers, verify its platform magic, and atomically replace the running binary (on Windows the setup installer gains a `/S` silent mode that renames the running `prism.exe` to `prism.exe.old` before writing the new one); permission errors are reported instead of silently failing.
- **P5 engine, CSS and platform features:** ES Modules (`<script type="module">`, static `import`/`export` including default/named/re-export/namespace/`export *`, dynamic `import()`, `import.meta`, per-module scope, cyclic registration, local/`file://`/HTTP resolution; `jsmod.rs` rewrites top-level declarations with a self-written JS lexer and `js.rs` runs them); Shadow DOM slot projection (`<slot>` / named slots / fallback, `assignedNodes`/`assignedElements`/`assignedSlot`, `::part()` CSS, `element.part.add/remove/toggle/contains` with `::slotted()` selectors, `display: contents`); CSS `mask-image` (linear/radial gradient alpha masked onto the layer), `backdrop-filter` (blurs/tints pixels already painted behind the element), `grid-template-columns: subgrid` (column tracks inherited from the parent grid), `break-before` / `break-after` (`column` force column breaks in multi-column layout) and `break-inside` parsing, plus `gap` now also applies to grid.
- **P4 engine, network and platform features:** EventSource / Server-Sent Events streaming client (`http://` / `https://`, `text/event-stream` parser with `event`/`data`/`id`/multi-line data, `onopen`/`onmessage`/`onerror`, `readyState`, `close`, `addEventListener`); Web Worker basics (`new Worker(url)` loads local or HTTP scripts, runs in an independent OS thread with its own Onyx JS runtime, supports `postMessage`/`onmessage`/`onerror`/`terminate`, `addEventListener`); system `ffmpeg`/`ffprobe` image fallback for formats without built-in decoders (AVIF/HEIF/JPEG XL and other formats supported by the installed ffmpeg; used by `<picture><source type="image/avif">` selection when available).
- **P3 engine, network and platform features:** RFC 6455 WebSocket client (`ws://` / `wss://`, verification of `Sec-WebSocket-Accept`, masked client frames, text/binary/close/ping-pong, fragmented frames, background reader thread) exposed to scripts as `WebSocket` with `readyState`, `send`, `close`, `onopen`/`onmessage`/`onclose`/`onerror` and `addEventListener`; Navigation API basics (`navigation.entries()`, `currentEntry`, `navigate(url, {history, state})`, `back`/`forward`, `canGoBack`/`canGoForward`) and writable `history.scrollRestoration`; CSS media preferences (`prefers-color-scheme: light`, `prefers-reduced-motion: no-preference`, `hover`, `pointer`, `orientation`, `color-gamut`, `scripting`, `display-mode`) alongside width/height queries; password storage encrypted with AES-256-GCM (random nonce per record, 0600 machine key at `~/.prism-key` / `PRISM_KEY_FILE`, legacy hex records still readable and re-encrypted on next save); extension content scripts get a `chrome`/`browser` compatibility object with `runtime.id`, `runtime.getManifest()` and localStorage-backed `storage.local.get/set/remove/clear`; `<video>` frame extraction through system `ffmpeg` (H.264/VP9/AV1 and other codecs supported by the installed ffmpeg; 320×180 RGBA frames, throttled to 250 ms, duration from `ffprobe`) with poster/placeholder fallback when ffmpeg is absent; update check via `prism --check-update` and the visible menu item “Check for updates” (GitHub Release metadata from `PRISM_UPDATE_URL`, optional `PRISM_UPDATE_TOKEN`, platform-asset matching, no self-replacement).
- **P2 platform features:** compositor page-bitmap cache with chrome-only partial redraw (`PRISM_COMPOSITOR=1` prints hits/partials/misses); background tab sleep after 30 s (`PRISM_SLEEP_MS` overrides) that frees the page and wakes with restored URL, history and scroll; private mode with a visible toolbar button / address-bar badge and `--private` flag (memory-only cookie jar, no session/password/localStorage writes); password manager with autofill before page scripts run, save-on-submit and a visible management panel (`~/.prism-passwords`, `PRISM_PASSWORD_FILE`); a minimal extension/content-script loader (`~/.prism-extensions/<id>/manifest.json` with `name`, `matches`, `js`, `css`, `PRISM_EXTENSIONS_DIR`) plus an enable/disable panel; `<audio>` / `<video>` elements with native engine-drawn control bars, WAV duration probing, system-player audio playback (macOS `afplay`, Linux `ffplay`/`paplay`/`aplay`, Windows PowerShell `SoundPlayer`/`ffplay`) and JS media properties/methods (`play`/`pause`/`load`/`canPlayType`, `currentTime`, `duration`, `paused`, `ended`, `muted`, `loop`, `volume`); accessibility tree export (`--a11y` prints JSON, visible tree panel) with Tab/Shift+Tab focus ring navigation and Enter activation of links/buttons/inputs; Windows DPI scaling via `GetDeviceCaps(LOGPIXELSX)/96` and Linux scale detection from `Xft.dpi` / `GDK_SCALE` / `QT_SCALE_FACTOR`.

### Browser UI
- **Two-row interface with visible icon buttons and shortcuts.** Row 1 is the tab strip with a `×` close button and `＋` new-tab button. Row 2 is the toolbar: back, forward, reload, and home on the left; address bar in the middle; bookmark, find-in-page, save, downloads, private-mode and menu buttons on the right. All icons are vector-drawn by Onyx, with hover highlights, active states and disabled states. Shortcuts: Ctrl+T, Ctrl+W, Ctrl+Tab, Ctrl+L, Ctrl+R, Ctrl+S, Ctrl+J, Ctrl+D, Ctrl+F, Ctrl+B, Ctrl+H, Alt+Left/Right, PageUp/PageDown, Home/End, j/k.
- Per-tab history stack, scroll position restoration, draggable scrollbar, wheel scrolling.
- Hit testing through layout boxes and line runs, link navigation, form encoding and GET/POST submission, download list.
- **Form input and text selection.** Click any input, textarea or select to focus it: type text, use Backspace/Delete/arrows/Home/End, Shift+arrows to select, Ctrl+A/C/X/V to select-all/copy/cut/paste (system clipboard on macOS, Windows and Linux), Tab to move between fields, and Enter to submit. Checkboxes toggle, radio buttons select, selects cycle options, and buttons submit forms. Scripts receive `input`, `change`, `focus`, `blur`, `submit` and `click` events. Drag to select page text and press Ctrl+C to copy it; `input.value`/`checked` reflect live state.
- **Find, bookmarks, settings and menu.** The find bar highlights all matches and shows the current position (Ctrl+F, Enter/Shift+Enter, Esc). The star button bookmarks the current page (stored in `~/.prism-bookmarks`) and the bookmark panel manages/deletes entries. The menu button opens a dropdown; Settings toggles image loading and JavaScript execution for subsequent loads.
- **Iframes.** `<iframe src>` and `srcdoc` are loaded and rendered into the page as bitmaps (up to 8 per page).
- **Downloads and uploads.** `<a download>` links, `data:` URLs and form submissions save to `~/Downloads` with unique names and `Content-Disposition` filename handling (plain links to local paths are copied there too); `input type=file` opens a path input panel, exposes `input.files` (name/size/type) to scripts, and multipart/form-data uploads send the file body through `fetch`/form POST.
- **Tabs and session restore.** Open tabs, the active tab and scroll offsets are persisted to `~/.prism-session.json` on navigation/tab changes and on exit (overridable with `PRISM_SESSION_FILE`), and restored on the next start page launch; closing a tab can be undone with the visible reopen shortcut `Ctrl+Shift+T` (up to 16 closed tabs).
- Native window backends: X11 (`src/window.rs`), macOS AppKit/CoreGraphics (`src/window_mac.rs`) and Win32/GDI (`src/window_win.rs`) with a shared platform-independent session layer (`src/session.rs`).

### Packaging
Prism creates its own `.deb`, `.tar.gz`, `.pkg`, `.app`, `.zip` (Windows) and `.ico` outputs using self-written gzip, tar, ar, cpio, xar, zip and SHA-1 implementations. On macOS, a flat package built with `--bom` installs into `/Applications/Prism.app`.

Release downloads are single-file installers: `Prism-1.0.pkg` (macOS universal), `prism_1.0_amd64.deb` / `prism_1.0_arm64.deb` (Linux), and `Prism-1.0-windows-x86_64-setup.exe` / `Prism-1.0-windows-arm64-setup.exe` (Windows). The Windows setup executable is a self-contained Win32 installer that embeds `prism.exe`; its source is in `installer/windows/`.

---

## 7. Known limitations

- CSS: no `mask`, `backdrop-filter`, `column-span`, `subgrid`, `break-inside`; media queries cover width/height plus common preference/device features (`prefers-color-scheme` reports light only), not every feature; gradients are basic; multi-column does not split inside a block.
- Images: no built-in AVIF/HEIF/JPEG XL decoders on Linux/Windows (macOS uses ImageIO; Linux/Windows fall back to system ffmpeg/ffprobe when installed, otherwise those formats fail); JPEG is 8-bit RGB/grayscale only; SVG has no filters or masks.
- JavaScript: timers, WebSocket/EventSource polling use the frame loop; Web Workers run in separate OS threads with message passing (`postMessage`/`onmessage` only, no `importScripts`, structured clone or nested workers); ES Modules are implemented by static rewriting (bindings are value snapshots, not live bindings; no bare specifiers/import maps or top-level await); HTTP/2 is used automatically when ALPN negotiates `h2` (one request per connection, no multiplexing or server push); HTTP/3 (QUIC v1, TLS 1.3 via rustls) is tried first for hosts that advertised `alt-svc: h3` (or all HTTPS hosts with `PRISM_HTTP3=1`) and falls back to TCP on any failure (one QUIC connection per request, no 0-RTT, no connection migration, QPACK dynamic table disabled); Service Workers intercept page `fetch()` only (no install/activate events, navigation preload, background sync/push or `clients` enumeration; worker threads stay alive until the process exits or the scope is re-registered); WebGL 1.0 is a software subset (see the P7 bullet) and therefore slow; `Proxy` supports `get` and `set`; some complex page scripts still fail with syntax errors and DOM events cover the common set only.
- Canvas: 2D plus the software WebGL 1.0 subset described in the P7 bullet (no hardware acceleration).
- Compression: gzip/deflate only, no brotli.
- Fonts: WOFF1 and WOFF2 are supported for TrueType and CFF/CFF2 outlines, together with OpenType variable fonts (`fvar`/`avar`/`gvar`/`HVAR` and CFF2 `blend`) driven by the numeric `font-weight`; variable-font metrics beyond advance width (for example per-glyph side bearings or optical sizing from `HVAR`/`MVAR`/`OS/2`) and named instances beyond axis normalization are not interpreted.
- Shadow DOM: custom elements, attachShadow/shadowRoot, template content and host/container CSS scoping are implemented; `<slot>` projection is implemented by physically moving assigned light-DOM nodes into the slot (an approximation; `assignedNodes({flatten:true})` does not flatten nested slots); `::part`/`::slotted` work; declarative shadow DOM (`<template shadowrootmode>`) is implemented (P13). `MutationObserver` observes common DOM mutation paths, not every attribute/characterData corner case.
- SPA: `history.scrollRestoration` and the basic `navigation` API are implemented; speculative prefetch, interception/`navigate` events and server-side route rendering are not.
- GPU: rasterization and compositing are still CPU/software-based (the window backend hands the finished frame to the OS compositor). The P2 compositor work is a page-bitmap cache with partial chrome-only redraws, not hardware GL/Metal/Vulkan rasterization.
- CSS: `mask-image` supports linear/radial gradients only; `backdrop-filter` transforms the border-box region (now clipped to `border-radius` corners, P13) and only supports the built-in filter functions; `subgrid` applies to columns (rows fall back to automatic rows); multi-column layout supports `column-span: all` (P13) but only moves whole top-level blocks (the effective behavior is `break-inside: avoid` - blocks are never split across columns).
- Media: `<video>` decodes AVI (Motion-JPEG) and raw MJPEG files with the built-in demuxer/JPEG decoder (`vidnative.rs`, no external tools); other codecs (H.264/HEVC/VP9/AV1) still use an external `ffmpeg`/`ffprobe` installation (absent ffmpeg they fall back to poster/placeholder + controls; no hardware decode, subtitles or fullscreen); audio playback delegates to an installed system player and falls back to silent state/timeline advancement when none is available (MP3/AAC/etc. support follows the system player).
- Extensions: MV3/MV2 manifests with `content_scripts` (`matches`, `exclude_matches`, `run_at`, multiple `js`/`css`), legacy flat manifests, background page/service worker threads, `runtime` messaging (`sendMessage`/`onMessage`/`onInstalled`), disk-backed `storage.local/sync/session`, `tabs.query/get`, `action` badge/title/popup state, `permissions` and `i18n`, with permission enforcement (see the P8 bullet for the exact API surface). Missing: `runtime.connect` ports, `tabs.sendMessage` to content scripts, `storage.onChanged` across contexts, `scripting`, `webRequest`, `webNavigation`, `alarms`, `notifications`, declarative content blocking, popup page rendering/`web_accessible_resources`, and Chrome Web Store packaging.
- Accessibility: ARIA tree/name/role/value computation, JSON export, visible panel and basic Tab/Enter keyboard navigation; the Linux AT-SPI bridge is complete (Accessible/Action/Text selection+caret/EditableText/Component plus change-event signals, verified over D-Bus); the macOS VoiceOver (NSAccessibility) bridge is implemented and self-tested (roles/names/values/frames/children/AXPress/value writes/notifications; not verified end-to-end with VoiceOver actually running, and a textarea is still reported as AXTextField); the Windows Narrator (UIA) bridge is implemented (IRawElementProviderSimple/Fragment/FragmentRoot + Invoke/Toggle/Value/SelectionItem, `WM_GETOBJECT`→`UiaReturnRawElementProvider`) but only cross-compiled and never run on real Windows, and it has no ITextProvider.
- Updates: checking and self-installing updates are implemented (`--check-update`, `--update`, menu items “Check for updates” / “Install update”); installation replaces the currently running executable, so it needs write permission to that file (otherwise an administrator must install the downloaded package manually). Windows installs by running the downloaded setup with `/S`. Private GitHub repositories require `PRISM_UPDATE_TOKEN`.
- Verification: Linux `.deb` assets are checked by extracting/installing in the build environment; Windows installers are cross-compiled and not run-verified on real Windows x64/arm64 machines.
- DPI: Windows initial scale from system DPI and Linux from `Xft.dpi`/toolkit env vars; per-monitor live DPI-change handling is not implemented.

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

Test counts for P13: 202 passed on macOS (aarch64, universal binary build) and 202 on Linux. The P2 showcase screenshot and ffmpeg video tests are environment-gated and return early without writing files when their optional prerequisites are absent.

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
