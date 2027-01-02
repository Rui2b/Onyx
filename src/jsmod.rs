//! P5: ES Modules 支持（引擎侧）
//!
//! 思路：浏览器内核里的 JS 解释器不支持 `import` / `export` 语法，这里在运行前做一次
//! 保留原始位置的静态改写：
//! - `import a, { b as c } from 'x'` → 调用运行时 `__prism_import('x')` 取命名空间后逐个绑定
//! - `import 'x'` → `__prism_import('x');`
//! - `export default <expr>` → `__prism_exports.default = <expr>`
//! - `export const/let/var/function/class` → 去掉 `export`，模块末尾统一回填 `__prism_exports.x = x`
//! - `export { a, b as c } [from 'x']`、`export * from 'x'`、`export * as ns from 'x'`
//! - 动态 `import('x')` → `__prism_dynamic_import('x')`（返回 Promise）
//! - `import.meta` → `__prism_import_meta()`
//!
//! 所有改写只动顶层（花括号深度 0）的 `import` / `export` 语句，字符串、注释、模板串和
//! 正则字面量里的同名文本不会误改。模块代码在独立函数作用域里执行，顶层 `const`/`var`
//! 不会泄漏到页面的全局对象上。

use std::path::{Path, PathBuf};

#[derive(Debug, Clone, PartialEq)]
enum TK {
    Ident(String),
    Punct(char),
    Str(String),
    Num,
    Other,
}

#[derive(Debug, Clone)]
struct Tok {
    kind: TK,
    start: usize,
    end: usize,
    line: u32,
}

fn is_id_start(b: u8) -> bool {
    b.is_ascii_alphabetic() || b == b'_' || b == b'$' || b >= 0x80
}
fn is_id_cont(b: u8) -> bool {
    is_id_start(b) || b.is_ascii_digit()
}

fn skip_string(b: &[u8], mut i: usize, q: u8) -> usize {
    i += 1;
    while i < b.len() {
        if b[i] == b'\\' {
            i += 2;
            continue;
        }
        if b[i] == q {
            return i + 1;
        }
        i += 1;
    }
    b.len()
}

fn skip_template(b: &[u8], mut i: usize) -> usize {
    // i 指向开头的反引号
    i += 1;
    while i < b.len() {
        match b[i] {
            b'\\' => i += 2,
            b'`' => return i + 1,
            b'$' if i + 1 < b.len() && b[i + 1] == b'{' => {
                i += 2;
                let mut depth = 1usize;
                while i < b.len() && depth > 0 {
                    match b[i] {
                        b'{' => {
                            depth += 1;
                            i += 1;
                        }
                        b'}' => {
                            depth -= 1;
                            i += 1;
                        }
                        b'\'' | b'"' => i = skip_string(b, i, b[i]),
                        b'`' => i = skip_template(b, i),
                        _ => i += 1,
                    }
                }
            }
            _ => i += 1,
        }
    }
    b.len()
}

fn skip_regex(b: &[u8], mut i: usize) -> usize {
    i += 1;
    let mut in_class = false;
    while i < b.len() {
        match b[i] {
            b'\\' => {
                i += 2;
                continue;
            }
            b'[' => in_class = true,
            b']' => in_class = false,
            b'/' if !in_class => {
                i += 1;
                while i < b.len() && b[i].is_ascii_alphabetic() {
                    i += 1;
                }
                return i;
            }
            b'\n' => return i,
            _ => {}
        }
        i += 1;
    }
    b.len()
}

fn decode_js_string(raw: &str) -> String {
    let b: Vec<char> = raw.chars().collect();
    let mut out = String::new();
    let mut i = 0usize;
    while i < b.len() {
        if b[i] == '\\' && i + 1 < b.len() {
            i += 1;
            match b[i] {
                'n' => out.push('\n'),
                't' => out.push('\t'),
                'r' => out.push('\r'),
                '0' => out.push('\0'),
                'u' => {
                    let hex: String = b[i + 1..(i + 5).min(b.len())].iter().collect();
                    if let Ok(n) = u32::from_str_radix(&hex, 16) {
                        if let Some(c) = char::from_u32(n) {
                            out.push(c);
                            i += 4;
                        }
                    }
                }
                c => out.push(c),
            }
        } else {
            out.push(b[i]);
        }
        i += 1;
    }
    out
}

/// 把模块源码切成记号（带原文字节区间与行号），跳过注释与字面量内部
fn lex(src: &str) -> Vec<Tok> {
    let b = src.as_bytes();
    let mut out = Vec::new();
    let mut i = 0usize;
    let mut line = 1u32;
    let is_value_end = |out: &Vec<Tok>| -> bool {
        match out.last().map(|t| &t.kind) {
            Some(TK::Num) | Some(TK::Str(_)) | Some(TK::Other) => true,
            Some(TK::Punct(c)) => matches!(c, ')' | ']' | '}'),
            Some(TK::Ident(s)) => !matches!(
                s.as_str(),
                "return" | "typeof" | "in" | "of" | "case" | "do" | "else" | "yield" | "await" | "new" | "delete" | "void" | "throw"
            ),
            _ => false,
        }
    };
    while i < b.len() {
        let c = b[i];
        if c == b'\n' {
            line += 1;
            i += 1;
            continue;
        }
        if c.is_ascii_whitespace() {
            i += 1;
            continue;
        }
        if c == b'/' && i + 1 < b.len() && b[i + 1] == b'/' {
            while i < b.len() && b[i] != b'\n' {
                i += 1;
            }
            continue;
        }
        if c == b'/' && i + 1 < b.len() && b[i + 1] == b'*' {
            i += 2;
            while i + 1 < b.len() && !(b[i] == b'*' && b[i + 1] == b'/') {
                if b[i] == b'\n' {
                    line += 1;
                }
                i += 1;
            }
            i = (i + 2).min(b.len());
            continue;
        }
        if c == b'\'' || c == b'"' {
            let start = i;
            let end = skip_string(b, i, c);
            let inner = &src[start + 1..end.saturating_sub(1).max(start + 1)];
            out.push(Tok { kind: TK::Str(decode_js_string(inner)), start, end, line });
            i = end;
            continue;
        }
        if c == b'`' {
            let start = i;
            let end = skip_template(b, i);
            let sl = &src[start..end];
            line += sl.matches('\n').count() as u32;
            out.push(Tok { kind: TK::Other, start, end, line });
            i = end;
            continue;
        }
        if c == b'/' && !is_value_end(&out) {
            let start = i;
            let end = skip_regex(b, i);
            out.push(Tok { kind: TK::Other, start, end, line });
            i = end;
            continue;
        }
        if is_id_start(c) {
            let start = i;
            while i < b.len() && is_id_cont(b[i]) {
                i += 1;
            }
            out.push(Tok { kind: TK::Ident(src[start..i].to_string()), start, end: i, line });
            continue;
        }
        if c.is_ascii_digit() {
            let start = i;
            while i < b.len() && (b[i].is_ascii_alphanumeric() || b[i] == b'.' || b[i] == b'_') {
                i += 1;
            }
            out.push(Tok { kind: TK::Num, start, end: i, line });
            continue;
        }
        let start = i;
        i += 1;
        let ch = src[start..].chars().next().unwrap_or('?');
        out.push(Tok { kind: TK::Punct(ch), start, end: i, line });
    }
    out
}

fn quote_js(s: &str) -> String {
    let mut out = String::from("\"");
    for c in s.chars() {
        match c {
            '\\' => out.push_str("\\\\"),
            '"' => out.push_str("\\\""),
            '\n' => out.push_str("\\n"),
            '\r' => out.push_str("\\r"),
            '\t' => out.push_str("\\t"),
            c => out.push(c),
        }
    }
    out.push('"');
    out
}

fn is_ident_name(s: &str) -> bool {
    let b = s.as_bytes();
    !b.is_empty() && is_id_start(b[0]) && b[1..].iter().all(|&c| is_id_cont(c))
        && !matches!(s, "default" | "delete" | "function" | "class" | "return" | "var" | "let" | "const" | "new" | "in" | "this")
}

fn export_assign(exported: &str, value_expr: &str) -> String {
    if is_ident_name(exported) {
        format!("__prism_exports[\"{exported}\"] = {value_expr};")
    } else {
        format!("__prism_exports[{}] = {value_expr};", quote_js(exported))
    }
}

fn member_access(obj: &str, key: &str) -> String {
    if is_ident_name(key) {
        format!("{obj}.{key}")
    } else {
        format!("{obj}[{}]", quote_js(key))
    }
}

/// 返回该声明语句最后一个记号的下标（含可选分号）
fn decl_end(toks: &[Tok], start: usize) -> usize {
    let mut bd = 0i32;
    let mut pd = 0i32;
    let mut sd = 0i32;
    let mut i = start;
    while i < toks.len() {
        let t = &toks[i];
        match &t.kind {
            TK::Punct('{') => bd += 1,
            TK::Punct('}') => {
                if bd == 0 && pd == 0 && sd == 0 {
                    // 语句块收尾（如 function/class 体），可作为语句结束
                    if i + 1 < toks.len() && toks[i + 1].kind == TK::Punct(';') {
                        return i + 1;
                    }
                    return i;
                }
                bd -= 1;
                if bd == 0 && pd == 0 && sd == 0 && i > start {
                    // 声明块（function/class）在顶层闭合即结束
                    let mut first_kw = false;
                    for t0 in &toks[start..=i] {
                        if let TK::Ident(w) = &t0.kind {
                            if w == "function" || w == "class" {
                                first_kw = true;
                                break;
                            }
                        }
                        if matches!(t0.kind, TK::Punct('=')) {
                            break;
                        }
                    }
                    if first_kw {
                        if i + 1 < toks.len() && toks[i + 1].kind == TK::Punct(';') {
                            return i + 1;
                        }
                        return i;
                    }
                }
            }
            TK::Punct('(') => pd += 1,
            TK::Punct(')') => pd -= 1,
            TK::Punct('[') => sd += 1,
            TK::Punct(']') => sd -= 1,
            TK::Punct(';') if bd == 0 && pd == 0 && sd == 0 => return i,
            _ => {}
        }
        // ASI：同一层且换行后，前一个记号能结束语句、后一个记号不能延续表达式
        if bd == 0 && pd == 0 && sd == 0 && i + 1 < toks.len() && toks[i + 1].line > t.line {
            let prev_can_end = match &t.kind {
                TK::Ident(_) | TK::Num | TK::Str(_) | TK::Other => true,
                TK::Punct(c) => matches!(c, ')' | ']' | '}' | '+' | '-'),
            };
            let next_continues = match &toks[i + 1].kind {
                TK::Punct(c) => matches!(c, '.' | '(' | '[' | '+' | '-' | '*' | '/' | '%' | '?' | ':' | ',' | '=' | '&' | '|' | '^' | '<' | '>'),
                TK::Ident(w) => matches!(w.as_str(), "in" | "instanceof" | "of"),
                _ => false,
            };
            if prev_can_end && !next_continues {
                if toks[i + 1].kind == TK::Punct(';') {
                    return i + 1;
                }
                return i;
            }
        }
        i += 1;
    }
    toks.len().saturating_sub(1)
}

/// 从绑定模式（标识符 / 对象解构 / 数组解构）里收集被声明的名字
fn collect_pattern_names(toks: &[Tok], out: &mut Vec<String>) {
    if toks.is_empty() {
        return;
    }
    match &toks[0].kind {
        TK::Ident(name) => out.push(name.clone()),
        TK::Punct('{') => {
            // 对象解构：按顶层逗号分段
            let mut segs: Vec<Vec<Tok>> = Vec::new();
            let mut cur: Vec<Tok> = Vec::new();
            let mut d = 0i32;
            for t in &toks[1..toks.len().saturating_sub(1)] {
                match &t.kind {
                    TK::Punct('{') | TK::Punct('[') | TK::Punct('(') => d += 1,
                    TK::Punct('}') | TK::Punct(']') | TK::Punct(')') => d -= 1,
                    _ => {}
                }
                if d == 0 && t.kind == TK::Punct(',') {
                    segs.push(std::mem::take(&mut cur));
                    continue;
                }
                cur.push(t.clone());
            }
            if !cur.is_empty() {
                segs.push(cur);
            }
            for seg in segs {
                if seg.is_empty() {
                    continue;
                }
                // 跳过 ...rest 前缀
                let dots = seg.iter().take_while(|t| t.kind == TK::Punct('.')).count();
                let seg2: Vec<Tok> = seg[dots.min(seg.len())..].to_vec();
                if seg2.is_empty() {
                    continue;
                }
                // 找到顶层的 ':' —— 有则右边是绑定模式，否则是简写
                let mut colon: Option<usize> = None;
                let mut d = 0i32;
                for (k, t) in seg2.iter().enumerate() {
                    match &t.kind {
                        TK::Punct('{') | TK::Punct('[') | TK::Punct('(') => d += 1,
                        TK::Punct('}') | TK::Punct(']') | TK::Punct(')') => d -= 1,
                        TK::Punct(':') if d == 0 => {
                            colon = Some(k);
                            break;
                        }
                        _ => {}
                    }
                }
                let rhs = match colon {
                    Some(c) => &seg2[c + 1..],
                    None => &seg2[..],
                };
                // 去掉默认值 `= expr`
                let mut cut = rhs.len();
                let mut d = 0i32;
                for (k, t) in rhs.iter().enumerate() {
                    match &t.kind {
                        TK::Punct('{') | TK::Punct('[') | TK::Punct('(') => d += 1,
                        TK::Punct('}') | TK::Punct(']') | TK::Punct(')') => d -= 1,
                        TK::Punct('=') if d == 0 => {
                            cut = k;
                            break;
                        }
                        _ => {}
                    }
                }
                collect_pattern_names(&rhs[..cut], out);
            }
        }
        TK::Punct('[') => {
            let mut segs: Vec<Vec<Tok>> = Vec::new();
            let mut cur: Vec<Tok> = Vec::new();
            let mut d = 0i32;
            for t in &toks[1..toks.len().saturating_sub(1)] {
                match &t.kind {
                    TK::Punct('{') | TK::Punct('[') | TK::Punct('(') => d += 1,
                    TK::Punct('}') | TK::Punct(']') | TK::Punct(')') => d -= 1,
                    _ => {}
                }
                if d == 0 && t.kind == TK::Punct(',') {
                    segs.push(std::mem::take(&mut cur));
                    continue;
                }
                cur.push(t.clone());
            }
            if !cur.is_empty() {
                segs.push(cur);
            }
            for seg in segs {
                if seg.is_empty() {
                    continue;
                }
                let dots = seg.iter().take_while(|t| t.kind == TK::Punct('.')).count();
                let seg2: Vec<Tok> = seg[dots.min(seg.len())..].to_vec();
                let mut cut = seg2.len();
                let mut d = 0i32;
                for (k, t) in seg2.iter().enumerate() {
                    match &t.kind {
                        TK::Punct('{') | TK::Punct('[') | TK::Punct('(') => d += 1,
                        TK::Punct('}') | TK::Punct(']') | TK::Punct(')') => d -= 1,
                        TK::Punct('=') if d == 0 => {
                            cut = k;
                            break;
                        }
                        _ => {}
                    }
                }
                collect_pattern_names(&seg2[..cut], out);
            }
        }
        _ => {}
    }
}

fn decl_names(toks: &[Tok]) -> Vec<String> {
    // toks: `const|let|var` 之后的记号，直到语句末尾
    let mut out = Vec::new();
    let mut segs: Vec<Vec<Tok>> = Vec::new();
    let mut cur: Vec<Tok> = Vec::new();
    let mut d = 0i32;
    for t in toks {
        if t.kind == TK::Punct(';') && d == 0 {
            break;
        }
        match &t.kind {
            TK::Punct('{') | TK::Punct('[') | TK::Punct('(') => d += 1,
            TK::Punct('}') | TK::Punct(']') | TK::Punct(')') => d -= 1,
            _ => {}
        }
        if d == 0 && t.kind == TK::Punct(',') {
            segs.push(std::mem::take(&mut cur));
            continue;
        }
        cur.push(t.clone());
    }
    if !cur.is_empty() {
        segs.push(cur);
    }
    for seg in segs {
        // 取顶层第一个 '=' 左边的绑定模式
        let mut cut = seg.len();
        let mut d = 0i32;
        for (k, t) in seg.iter().enumerate() {
            match &t.kind {
                TK::Punct('{') | TK::Punct('[') | TK::Punct('(') => d += 1,
                TK::Punct('}') | TK::Punct(']') | TK::Punct(')') => d -= 1,
                TK::Punct('=') if d == 0 => {
                    cut = k;
                    break;
                }
                _ => {}
            }
        }
        collect_pattern_names(&seg[..cut], &mut out);
    }
    out
}

pub struct Rewritten {
    pub code: String,
    pub exports: Vec<String>,
}

/// 把一份 ES module 源码改写成解释器能直接执行的脚本
pub fn transform(src: &str) -> Result<Rewritten, String> {
    let toks = lex(src);
    if toks.is_empty() {
        return Ok(Rewritten { code: String::new(), exports: Vec::new() });
    }
    let mut edits: Vec<(usize, usize, String)> = Vec::new();
    let mut declared_exports: Vec<String> = Vec::new();
    let mut tmp = 0usize;
    let mut bd = 0i32;
    let mut pd = 0i32;
    let mut sd = 0i32;
    let mut i = 0usize;
    while i < toks.len() {
        let t = &toks[i];
        // ---- 动态 import() 与 import.meta（任意深度） ----
        if let TK::Ident(w) = &t.kind {
            if w == "import" {
                let prev_is_dot = i > 0 && toks[i - 1].kind == TK::Punct('.');
                if !prev_is_dot && i + 1 < toks.len() && toks[i + 1].kind == TK::Punct('(') {
                    edits.push((t.start, t.end, "__prism_dynamic_import".into()));
                    i += 1;
                    continue;
                }
                if !prev_is_dot && i + 2 < toks.len() && toks[i + 1].kind == TK::Punct('.') {
                    if let TK::Ident(m) = &toks[i + 2].kind {
                        if m == "meta" {
                            edits.push((t.start, toks[i + 2].end, "__prism_import_meta()".into()));
                            i += 3;
                            continue;
                        }
                    }
                }
            }
        }
        if bd == 0 && pd == 0 && sd == 0 {
            if let TK::Ident(w) = &t.kind {
                if w == "import" {
                    let (edit, ni) = rewrite_import(src, &toks, i, &mut tmp)?;
                    edits.push(edit);
                    i = ni;
                    continue;
                }
                if w == "export" {
                    let (edit, ni) = rewrite_export(src, &toks, i, &mut tmp, &mut declared_exports)?;
                    edits.push(edit);
                    i = ni;
                    continue;
                }
            }
        }
        match &t.kind {
            TK::Punct('{') => bd += 1,
            TK::Punct('}') => bd -= 1,
            TK::Punct('(') => pd += 1,
            TK::Punct(')') => pd -= 1,
            TK::Punct('[') => sd += 1,
            TK::Punct(']') => sd -= 1,
            _ => {}
        }
        i += 1;
    }
    // 应用编辑（按起点排序，互不重叠）
    edits.sort_by_key(|e| e.0);
    let mut out = String::with_capacity(src.len() + 128);
    let mut pos = 0usize;
    for (s, e, rep) in edits {
        if s < pos {
            continue;
        }
        out.push_str(&src[pos..s]);
        out.push_str(&rep);
        pos = e;
    }
    out.push_str(&src[pos.min(src.len())..]);
    if !declared_exports.is_empty() {
        out.push_str("\n;");
        for n in &declared_exports {
            out.push_str(&export_assign(n, n));
        }
    }
    Ok(Rewritten { code: out, exports: declared_exports })
}

fn rewrite_import(
    src: &str,
    toks: &[Tok],
    i: usize,
    _tmp: &mut usize,
) -> Result<((usize, usize, String), usize), String> {
    let start = toks[i].start;
    let mut j = i + 1;
    if j >= toks.len() {
        return Err("import 语句不完整".into());
    }
    // import 'x'
    if let TK::Str(spec) = &toks[j].kind {
        let spec = spec.clone();
        let mut end = toks[j].end;
        j += 1;
        if j < toks.len() && toks[j].kind == TK::Punct(';') {
            end = toks[j].end;
            j += 1;
        }
        let _ = src;
        return Ok(((start, end, format!("__prism_import({});", quote_js(&spec))), j));
    }
    let mut default_bind: Option<String> = None;
    let mut namespace: Option<String> = None;
    let mut named: Vec<(String, String)> = Vec::new();
    // 逐段解析子句直到 `from`
    let mut guard = 0;
    while j < toks.len() && guard < 4096 {
        guard += 1;
        match &toks[j].kind {
            TK::Ident(w) if w == "from" => break,
            TK::Punct('*') => {
                // * as ns
                if j + 2 < toks.len() {
                    if let (TK::Ident(a), TK::Ident(ns)) = (&toks[j + 1].kind, &toks[j + 2].kind) {
                        if a == "as" {
                            namespace = Some(ns.clone());
                            j += 3;
                            continue;
                        }
                    }
                }
                return Err("import * 语法错误：缺少 as".into());
            }
            TK::Punct('{') => {
                j += 1;
                while j < toks.len() && toks[j].kind != TK::Punct('}') {
                    let (imported, adv) = match &toks[j].kind {
                        TK::Ident(n) => (n.clone(), 1),
                        TK::Str(s) => (s.clone(), 1),
                        TK::Punct(',') => {
                            j += 1;
                            continue;
                        }
                        other => return Err(format!("import {{...}} 中出现意外记号 {other:?}")),
                    };
                    j += adv;
                    let mut local = imported.clone();
                    if j < toks.len() {
                        if let TK::Ident(a) = &toks[j].kind {
                            if a == "as" {
                                if j + 1 < toks.len() {
                                    if let TK::Ident(l) = &toks[j + 1].kind {
                                        local = l.clone();
                                        j += 2;
                                    }
                                }
                            }
                        }
                    }
                    named.push((imported, local));
                    if j < toks.len() && toks[j].kind == TK::Punct(',') {
                        j += 1;
                    }
                }
                if j >= toks.len() {
                    return Err("import { 缺少右花括号".into());
                }
                j += 1; // }
            }
            TK::Ident(n) => {
                default_bind = Some(n.clone());
                j += 1;
            }
            TK::Punct(',') => {
                j += 1;
            }
            other => return Err(format!("import 子句中出现意外记号 {other:?}")),
        }
    }
    if j >= toks.len() || toks[j].kind != TK::Ident("from".into()) {
        return Err("import 语句缺少 from".into());
    }
    j += 1;
    let spec = match toks.get(j).map(|t| &t.kind) {
        Some(TK::Str(s)) => s.clone(),
        _ => return Err("import 语句缺少模块路径字符串".into()),
    };
    let mut end = toks[j].end;
    j += 1;
    if j < toks.len() && toks[j].kind == TK::Punct(';') {
        end = toks[j].end;
        j += 1;
    }
    let q = quote_js(&spec);
    let mut code = String::new();
    let need_tmp = !named.is_empty();
    let tmpname = if need_tmp {
        *_tmp += 1;
        let name = format!("__prism_m{}", *_tmp);
        code.push_str(&format!("const {name} = __prism_import({q});"));
        Some(name)
    } else {
        None
    };
    if let Some(name) = tmpname {
        for (imported, local) in named {
            code.push_str(&format!("const {local} = {};", member_access(&name, &imported)));
        }
    }
    if let Some(ns) = namespace {
        code.push_str(&format!("const {ns} = __prism_import({q});"));
    }
    if let Some(def) = default_bind {
        code.push_str(&format!("const {def} = __prism_import({q}).default;"));
    }
    if code.is_empty() {
        code.push_str(&format!("__prism_import({q});"));
    }
    Ok(((start, end, code), j))
}

fn rewrite_export(
    src: &str,
    toks: &[Tok],
    i: usize,
    tmp: &mut usize,
    declared: &mut Vec<String>,
) -> Result<((usize, usize, String), usize), String> {
    let start = toks[i].start;
    let next = toks.get(i + 1).ok_or_else(|| "export 语句不完整".to_string())?;
    match &next.kind {
        TK::Ident(w) if w == "default" => {
            // export default ... → __prism_exports.default = ...
            Ok(((start, next.end, "__prism_exports.default =".into()), i + 2))
        }
        TK::Punct('{') => {
            // export { a, b as c } [from 'x']
            let mut j = i + 2;
            let mut specs: Vec<(String, String)> = Vec::new();
            while j < toks.len() && toks[j].kind != TK::Punct('}') {
                let local = match &toks[j].kind {
                    TK::Ident(n) => n.clone(),
                    TK::Str(s) => s.clone(),
                    TK::Punct(',') => {
                        j += 1;
                        continue;
                    }
                    other => return Err(format!("export {{...}} 中出现意外记号 {other:?}")),
                };
                j += 1;
                let mut exported = local.clone();
                if j + 1 < toks.len() {
                    if let TK::Ident(a) = &toks[j].kind {
                        if a == "as" {
                            match &toks[j + 1].kind {
                                TK::Ident(n) => {
                                    exported = n.clone();
                                    j += 2;
                                }
                                TK::Str(s) => {
                                    exported = s.clone();
                                    j += 2;
                                }
                                _ => {}
                            }
                        }
                    }
                }
                specs.push((local, exported));
                if j < toks.len() && toks[j].kind == TK::Punct(',') {
                    j += 1;
                }
            }
            if j >= toks.len() {
                return Err("export { 缺少右花括号".into());
            }
            j += 1;
            let mut end = toks[j - 1].end;
            let mut from_spec: Option<String> = None;
            if j < toks.len() && toks[j].kind == TK::Ident("from".into()) {
                if let Some(TK::Str(s)) = toks.get(j + 1).map(|t| &t.kind) {
                    from_spec = Some(s.clone());
                    end = toks[j + 1].end;
                    j += 2;
                }
            }
            if j < toks.len() && toks[j].kind == TK::Punct(';') {
                end = toks[j].end;
                j += 1;
            }
            let mut code = String::new();
            if let Some(spec) = from_spec {
                *tmp += 1;
                let r = format!("__prism_r{}", *tmp);
                code.push_str(&format!("const {r} = __prism_import({});", quote_js(&spec)));
                for (local, exported) in specs {
                    code.push_str(&export_assign(&exported, &member_access(&r, &local)));
                }
            } else {
                for (local, exported) in specs {
                    code.push_str(&export_assign(&exported, &local));
                }
            }
            Ok(((start, end, code), j))
        }
        TK::Punct('*') => {
            // export * from 'x' / export * as ns from 'x'
            let mut j = i + 2;
            let mut ns: Option<String> = None;
            if j + 1 < toks.len() {
                if let TK::Ident(a) = &toks[j].kind {
                    if a == "as" {
                        if let TK::Ident(n) = &toks[j + 1].kind {
                            ns = Some(n.clone());
                            j += 2;
                        }
                    }
                }
            }
            if j >= toks.len() || toks[j].kind != TK::Ident("from".into()) {
                return Err("export * 缺少 from".into());
            }
            j += 1;
            let spec = match toks.get(j).map(|t| &t.kind) {
                Some(TK::Str(s)) => s.clone(),
                _ => return Err("export * 缺少模块路径".into()),
            };
            let mut end = toks[j].end;
            j += 1;
            if j < toks.len() && toks[j].kind == TK::Punct(';') {
                end = toks[j].end;
                j += 1;
            }
            let code = match ns {
                Some(n) => format!("__prism_exports[\"{n}\"] = __prism_import({});", quote_js(&spec)),
                None => format!("__prism_export_star(__prism_exports, __prism_import({}));", quote_js(&spec)),
            };
            Ok(((start, end, code), j))
        }
        TK::Ident(w) if w == "function" || w == "class" || w == "async" => {
            // export [async] function name / export class Name
            let mut k = i + 1;
            if w == "async" {
                k += 1;
            }
            let kw = toks.get(k).map(|t| t.kind.clone());
            let is_fn = kw == Some(TK::Ident("function".into()));
            let is_cls = kw == Some(TK::Ident("class".into()));
            if !is_fn && !is_cls {
                return Err("export 后面不是合法的声明".into());
            }
            let mut n = k + 1;
            if is_fn && toks.get(n).map(|t| t.kind.clone()) == Some(TK::Punct('*')) {
                n += 1;
            }
            let name = match toks.get(n).map(|t| &t.kind) {
                Some(TK::Ident(nm)) => nm.clone(),
                _ => return Err("export 声明的函数/类缺少名字".into()),
            };
            declared.push(name);
            // 只删掉 `export` 关键字本身，后面的声明原样保留
            let _ = src;
            Ok(((toks[i].start, toks[i].end, String::new()), i + 1))
        }
        TK::Ident(w) if matches!(w.as_str(), "var" | "let" | "const") => {
            let end_idx = decl_end(toks, i + 1);
            let end = toks[end_idx].end;
            let names = decl_names(&toks[(i + 2).min(end_idx + 1)..=end_idx]);
            if names.is_empty() {
                return Err("export 变量声明里没找到名字".into());
            }
            declared.extend(names);
            Ok(((toks[i].start, toks[i].end, String::new()), i + 1))
        }
        other => Err(format!("不支持的 export 形式：{other:?}")),
    }
}

// ---------------------------------------------------------------- 模块解析与读取

fn url_display(u: &crate::url::Url) -> String {
    format!("{}://{}:{}{}{}", u.scheme, u.host, u.port, u.path, u.query)
}

fn normalize_local(p: &Path) -> PathBuf {
    let mut parts: Vec<std::ffi::OsString> = Vec::new();
    for c in p.components() {
        use std::path::Component::*;
        match c {
            CurDir => {}
            ParentDir => {
                if let Some(last) = parts.last() {
                    if last != ".." {
                        parts.pop();
                    } else {
                        parts.push("..".into());
                    }
                } else {
                    parts.push("..".into());
                }
            }
            other => parts.push(other.as_os_str().to_os_string()),
        }
    }
    let joined: PathBuf = parts.iter().collect();
    if joined.as_os_str().is_empty() {
        PathBuf::from(".")
    } else {
        joined
    }
}

fn is_http_url(s: &str) -> bool {
    s.starts_with("http://") || s.starts_with("https://")
}

/// 把页面地址（本地路径可能带 `file://`）转成路径字符串
fn strip_file_scheme(s: &str) -> &str {
    s.strip_prefix("file://").unwrap_or(s)
}

/// 计算入口模块的绝对 id（src 属性 → 绝对 URL 或绝对路径）
pub fn entry_id(url: &str, page_url: &str, http_base: Option<&str>) -> String {
    if is_http_url(url) {
        return url.to_string();
    }
    if let Some(base) = http_base.or(if is_http_url(page_url) { Some(page_url) } else { None }) {
        if let Ok(b) = crate::url::Url::parse(base) {
            if let Some(u) = b.resolve(url) {
                return url_display(&u);
            }
        }
        return url.to_string();
    }
    let page_path = strip_file_scheme(page_url.split('#').next().unwrap_or(page_url));
    let dir = Path::new(page_path).parent().unwrap_or(Path::new("."));
    let p = Path::new(strip_file_scheme(url));
    let joined = if p.is_absolute() { p.to_path_buf() } else { dir.join(p) };
    normalize_local(&joined).to_string_lossy().to_string()
}

/// 解析 `spec` 相对 `referrer`（模块 id）的位置并读出源码；返回 (规范化 id, 源码)
pub fn resolve_and_read(spec: &str, referrer: Option<&str>, page_url: &str, http_base: Option<&str>) -> Result<(String, String), String> {
    let spec = spec.trim();
    if spec.is_empty() {
        return Err("模块路径为空".into());
    }
    // 绝对 HTTP(S)
    if is_http_url(spec) {
        let u = crate::url::Url::parse(spec)?;
        let r = crate::net::fetch(&u)?;
        return Ok((url_display(&u), String::from_utf8_lossy(&r.body).to_string()));
    }
    // 网络页面或 http 参照
    let http_ref = referrer.filter(|r| is_http_url(r)).map(|s| s.to_string());
    if is_http_url(page_url) || http_base.is_some() || http_ref.is_some() {
        let base = http_ref
            .or_else(|| http_base.map(|s| s.to_string()))
            .unwrap_or_else(|| page_url.to_string());
        let bu = crate::url::Url::parse(&base).map_err(|e| format!("模块基地址无效：{e}"))?;
        let u = bu.resolve(spec).ok_or_else(|| format!("无法解析模块地址 {spec}"))?;
        let r = crate::net::fetch(&u)?;
        return Ok((url_display(&u), String::from_utf8_lossy(&r.body).to_string()));
    }
    // 本地文件
    if spec.starts_with('/') || spec.starts_with("./") || spec.starts_with("../") || spec.ends_with(".js") || spec.ends_with(".mjs") || spec.contains('/') {
        let page_path = strip_file_scheme(page_url.split('#').next().unwrap_or(page_url));
        let base_file: PathBuf = match referrer.filter(|r| !r.is_empty() && !r.starts_with("#inline")) {
            Some(r) => {
                let rp = strip_file_scheme(r);
                let p = PathBuf::from(rp);
                if p.is_absolute() {
                    p
                } else {
                    Path::new(page_path).parent().unwrap_or(Path::new(".")).join(p)
                }
            }
            None => page_path.to_string().into(),
        };
        let dir = base_file.parent().unwrap_or(Path::new("."));
        let clean = spec.split(['?', '#']).next().unwrap_or(spec);
        let joined = if clean.starts_with('/') { PathBuf::from(clean) } else { dir.join(clean) };
        let id = normalize_local(&joined);
        let src = std::fs::read_to_string(&id).map_err(|e| format!("模块 {} 读取失败: {e}", id.display()))?;
        return Ok((id.to_string_lossy().to_string(), src));
    }
    Err(format!("不支持的模块说明符：{spec}（Prism 暂不支持裸模块名 / import map）"))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn transform_named_and_default_imports() {
        let r = transform("import a, { b as c, d } from './dep.js';\nconsole.log(a, c, d);").unwrap();
        assert!(r.code.contains("const __prism_m1 = __prism_import(\"./dep.js\");"), "{}", r.code);
        assert!(r.code.contains("const c = __prism_m1.b;"), "{}", r.code);
        assert!(r.code.contains("const d = __prism_m1.d;"), "{}", r.code);
        assert!(r.code.contains("const a = __prism_import(\"./dep.js\").default;"), "{}", r.code);
    }

    #[test]
    fn transform_import_side_effect_and_namespace() {
        let r = transform("import './poly.js';\nimport * as ns from './ns.js';").unwrap();
        assert!(r.code.contains("__prism_import(\"./poly.js\");"));
        assert!(r.code.contains("const ns = __prism_import(\"./ns.js\");"));
    }

    #[test]
    fn transform_exports() {
        let r = transform(
            "export const x = 1, y = 2;\nexport function add(a, b) { return a + b; }\nexport default add;\nexport { x as ex };\nexport * from './more.js';\nexport { q as r } from './q.js';",
        )
        .unwrap();
        assert!(r.code.contains("const x = 1, y = 2;"), "{}", r.code);
        assert!(r.code.contains("function add(a, b) { return a + b; }"), "{}", r.code);
        assert!(r.code.contains("__prism_exports.default = add;"), "{}", r.code);
        assert!(r.code.contains("__prism_exports[\"ex\"] = x;"), "{}", r.code);
        assert!(r.code.contains("__prism_export_star(__prism_exports, __prism_import(\"./more.js\"));"), "{}", r.code);
        assert!(r.code.contains("__prism_exports[\"r\"] = __prism_r"), "{}", r.code);
        assert!(r.code.contains("__prism_exports[\"x\"] = x;"), "{}", r.code);
        assert!(r.code.contains("__prism_exports[\"y\"] = y;"), "{}", r.code);
        assert!(r.code.contains("__prism_exports[\"add\"] = add;"), "{}", r.code);
    }

    #[test]
    fn transform_export_destructuring_and_strings_are_not_touched() {
        let r = transform("export const { a, b: c, e: [f, ...g] } = obj;\nconst s = 'export default 1; import x from \"y\"';").unwrap();
        assert!(r.code.contains("__prism_exports[\"a\"] = a;"));
        assert!(r.code.contains("__prism_exports[\"c\"] = c;"));
        assert!(r.code.contains("__prism_exports[\"f\"] = f;"));
        assert!(r.code.contains("__prism_exports[\"g\"] = g;"));
        // 字符串里的关键字原样保留
        assert!(r.code.contains("const s = 'export default 1; import x from \"y\"';"), "{}", r.code);
    }

    #[test]
    fn transform_dynamic_import_and_meta() {
        let r = transform("const u = import.meta.url;\nimport('./lazy.js').then(m => m.default);").unwrap();
        assert!(r.code.contains("const u = __prism_import_meta().url;"), "{}", r.code);
        assert!(r.code.contains("__prism_dynamic_import('./lazy.js').then"), "{}", r.code);
    }

    #[test]
    fn transform_nested_export_is_ignored() {
        let r = transform("function f() { const export_x = 'export const z = 1'; }\nif (true) { console.log('import x from \"y\"'); }").unwrap();
        assert!(!r.code.contains("__prism_exports"));
    }
}
