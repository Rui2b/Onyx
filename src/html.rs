//! 自研 HTML 词法分析器 + 树构建器（HTML5 的一个实用子集）。
//!
//! 覆盖：标签/属性/注释/DOCTYPE、隐式结束标签（p/li/dd/td/tr/option…）、
//! 空元素、`<script>`/`<style>`/`<title>` 原始文本、字符实体、隐式 html/head/body。

use crate::dom::{Doc, Element, NodeKind, NodeId};

#[derive(Clone, Debug, PartialEq)]
pub enum Token {
    StartTag { name: String, attrs: Vec<(String, String)>, self_closing: bool },
    EndTag { name: String },
    Text(String),
    Comment(String),
    Doctype,
}

const VOID: &[&str] = &[
    "area", "base", "br", "col", "embed", "hr", "img", "input", "link", "meta", "param", "source",
    "track", "wbr",
];

const RAWTEXT: &[&str] = &["script", "style", "title", "textarea"];

const HEAD_TAGS: &[&str] =
    &["meta", "link", "style", "title", "script", "base", "noscript", "template"];

pub struct Tokenizer {
    input: Vec<char>,
    pos: usize,
}

impl Tokenizer {
    pub fn new(src: &str) -> Self {
        Tokenizer { input: src.chars().collect(), pos: 0 }
    }

    fn at(&self, off: usize) -> Option<char> {
        self.input.get(self.pos + off).copied()
    }

    fn starts(&self, s: &str) -> bool {
        let mut i = 0;
        for c in s.chars() {
            if self.at(i) != Some(c) {
                return false;
            }
            i += 1;
        }
        true
    }

    fn starts_ci(&self, s: &str) -> bool {
        let mut i = 0;
        for c in s.chars() {
            match self.at(i) {
                Some(d) if d.eq_ignore_ascii_case(&c) => i += 1,
                _ => return false,
            }
        }
        true
    }

    fn bump(&mut self) -> Option<char> {
        let c = self.input.get(self.pos).copied();
        if c.is_some() {
            self.pos += 1;
        }
        c
    }

    fn skip_ws(&mut self) {
        while let Some(c) = self.at(0) {
            if c.is_whitespace() {
                self.pos += 1;
            } else {
                break;
            }
        }
    }

    /// 直接吞掉 `<tag ...> ... </tag>` 的原始内容。
    pub fn read_rawtext(&mut self, tag: &str) -> String {
        let closer = format!("</{tag}");
        let mut s = String::new();
        while self.pos < self.input.len() {
            if self.starts_ci(&closer) {
                break;
            }
            s.push(self.input[self.pos]);
            self.pos += 1;
        }
        s
    }

    pub fn next_token(&mut self) -> Option<Token> {
        loop {
            if self.pos >= self.input.len() {
                return None;
            }
            let c = self.input[self.pos];
            if c != '<' {
                let start = self.pos;
                while self.pos < self.input.len() && self.input[self.pos] != '<' {
                    self.pos += 1;
                }
                return Some(Token::Text(decode_entities(&self.input[start..self.pos])));
            }
            // '<' 之后分情况
            if self.starts("<!--") {
                self.pos += 4;
                let mut s = String::new();
                while self.pos < self.input.len() {
                    if self.starts("-->") {
                        self.pos += 3;
                        break;
                    }
                    s.push(self.input[self.pos]);
                    self.pos += 1;
                }
                return Some(Token::Comment(s));
            }
            if self.starts("<!") {
                while let Some(c) = self.bump() {
                    if c == '>' {
                        break;
                    }
                }
                return Some(Token::Doctype);
            }
            if self.starts_ci("</") {
                if matches!(self.at(2), Some(c) if c.is_ascii_alphabetic()) {
                    self.pos += 2;
                    let mut name = String::new();
                    while let Some(c) = self.at(0) {
                        if c.is_ascii_alphanumeric() || c == '-' || c == '_' || c == ':' {
                            name.push(c.to_ascii_lowercase());
                            self.pos += 1;
                        } else {
                            break;
                        }
                    }
                    while let Some(c) = self.bump() {
                        if c == '>' {
                            break;
                        }
                    }
                    return Some(Token::EndTag { name });
                }
                // `</ >` 之类：当注释丢弃
                while let Some(c) = self.bump() {
                    if c == '>' {
                        break;
                    }
                }
                continue;
            }
            if matches!(self.at(1), Some(c) if c.is_ascii_alphabetic()) {
                return Some(self.parse_start_tag());
            }
            // 孤立的 '<'
            self.pos += 1;
            return Some(Token::Text("<".to_string()));
        }
    }

    fn parse_start_tag(&mut self) -> Token {
        self.pos += 1; // '<'
        let mut name = String::new();
        while let Some(c) = self.at(0) {
            if c.is_ascii_alphanumeric() || c == '-' || c == '_' || c == ':' {
                name.push(c.to_ascii_lowercase());
                self.pos += 1;
            } else {
                break;
            }
        }
        let mut attrs: Vec<(String, String)> = Vec::new();
        let mut self_closing = false;
        loop {
            self.skip_ws();
            match self.at(0) {
                None => break,
                Some('>') => {
                    self.pos += 1;
                    break;
                }
                Some('/') => {
                    self.pos += 1;
                    if self.at(0) == Some('>') {
                        self.pos += 1;
                        self_closing = true;
                        break;
                    }
                }
                _ => {
                    let mut an = String::new();
                    while let Some(c) = self.at(0) {
                        if c.is_whitespace() || c == '=' || c == '>' || c == '/' {
                            break;
                        }
                        an.push(c.to_ascii_lowercase());
                        self.pos += 1;
                    }
                    if an.is_empty() {
                        // 防止死循环
                        self.pos += 1;
                        continue;
                    }
                    self.skip_ws();
                    let mut av = String::new();
                    if self.at(0) == Some('=') {
                        self.pos += 1;
                        self.skip_ws();
                        match self.at(0) {
                            Some(q @ ('"' | '\'')) => {
                                self.pos += 1;
                                while let Some(c) = self.at(0) {
                                    self.pos += 1;
                                    if c == q {
                                        break;
                                    }
                                    av.push(c);
                                }
                            }
                            _ => {
                                while let Some(c) = self.at(0) {
                                    if c.is_whitespace() || c == '>' {
                                        break;
                                    }
                                    av.push(c);
                                    self.pos += 1;
                                }
                            }
                        }
                    }
                    let av = decode_entities(&av.chars().collect::<Vec<_>>());
                    if !attrs.iter().any(|(k, _)| *k == an) {
                        attrs.push((an, av));
                    }
                }
            }
        }
        Token::StartTag { name, attrs, self_closing }
    }
}

// ------------------------------------------------------------- 字符实体

pub fn decode_entities(chars: &[char]) -> String {
    let mut out = String::with_capacity(chars.len());
    let mut i = 0;
    while i < chars.len() {
        if chars[i] == '&' {
            // 找 ';'
            let mut j = i + 1;
            while j < chars.len() && j - i <= 32 && chars[j] != ';' {
                j += 1;
            }
            if j < chars.len() && chars[j] == ';' {
                let name: String = chars[i + 1..j].iter().collect();
                if let Some(s) = entity(&name) {
                    out.push_str(&s);
                    i = j + 1;
                    continue;
                }
            }
            out.push('&');
            i += 1;
        } else {
            out.push(chars[i]);
            i += 1;
        }
    }
    out
}

fn entity(name: &str) -> Option<String> {
    if let Some(num) = name.strip_prefix('#') {
        let code = if let Some(hex) = num.strip_prefix('x').or_else(|| num.strip_prefix('X')) {
            u32::from_str_radix(hex, 16).ok()
        } else {
            num.parse::<u32>().ok()
        }?;
        return char::from_u32(code).map(|c| c.to_string());
    }
    let s = match name {
        "amp" => "&",
        "lt" => "<",
        "gt" => ">",
        "quot" => "\"",
        "apos" => "'",
        "nbsp" => "\u{a0}",
        "copy" => "©",
        "reg" => "®",
        "trade" => "™",
        "hellip" => "…",
        "mdash" => "—",
        "ndash" => "–",
        "laquo" => "«",
        "raquo" => "»",
        "ldquo" => "“",
        "rdquo" => "”",
        "lsquo" => "‘",
        "rsquo" => "’",
        "times" => "×",
        "divide" => "÷",
        "deg" => "°",
        "euro" => "€",
        "pound" => "£",
        "yen" => "¥",
        "cent" => "¢",
        "sect" => "§",
        "para" => "¶",
        "middot" => "·",
        "bull" => "•",
        "dagger" => "†",
        "permil" => "‰",
        "prime" => "′",
        "frac12" => "½",
        "frac14" => "¼",
        "plusmn" => "±",
        "ne" => "≠",
        "le" => "≤",
        "ge" => "≥",
        "larr" => "←",
        "rarr" => "→",
        "uarr" => "↑",
        "darr" => "↓",
        "harr" => "↔",
        "infin" => "∞",
        "asymp" => "≈",
        "equiv" => "≡",
        "alpha" => "α",
        "beta" => "β",
        "gamma" => "γ",
        "delta" => "δ",
        "pi" => "π",
        "sigma" => "σ",
        "omega" => "ω",
        "shy" => "\u{ad}",
        "ensp" => "\u{2002}",
        "emsp" => "\u{2003}",
        "thinsp" => "\u{2009}",
        _ => return None,
    };
    Some(s.to_string())
}

// ------------------------------------------------------------- 树构建

pub struct Parser {
    pub doc: Doc,
    stack: Vec<NodeId>,
}

impl Parser {
    fn new() -> Self {
        Parser { doc: Doc::new(), stack: vec![0] }
    }

    fn current(&self) -> NodeId {
        *self.stack.last().unwrap()
    }

    fn html_node(&self) -> Option<NodeId> {
        self.doc
            .children(0)
            .iter()
            .copied()
            .find(|&c| self.doc.tag(c) == Some("html"))
    }

    fn body_node(&self) -> Option<NodeId> {
        let html = self.html_node()?;
        self.doc
            .children(html)
            .iter()
            .copied()
            .find(|&c| self.doc.tag(c) == Some("body"))
    }

    fn has_open(&self, name: &str) -> bool {
        self.stack.iter().any(|&id| self.doc.tag(id) == Some(name))
    }

    fn ensure_element(&mut self, parent: NodeId, name: &str) -> NodeId {
        if let Some(found) = self
            .doc
            .children(parent)
            .iter()
            .copied()
            .find(|&c| self.doc.tag(c) == Some(name))
        {
            return found;
        }
        let id = self.doc.create(NodeKind::Element(Element { name: name.to_string(), attrs: Vec::new() }));
        self.doc.append(parent, id);
        id
    }

    fn ensure_body(&mut self) {
        let html = match self.html_node() {
            Some(h) => h,
            None => {
                let h = self.doc.create(NodeKind::Element(Element { name: "html".into(), attrs: Vec::new() }));
                self.doc.append(0, h);
                h
            }
        };
        let body = self.ensure_element(html, "body");
        self.stack.truncate(1);
        self.stack.push(html);
        self.stack.push(body);
    }

    fn close_implied(&mut self, name: &str) {
        let block_level = matches!(
            name,
            "div" | "p" | "ul" | "ol" | "table" | "h1" | "h2" | "h3" | "h4" | "h5" | "h6"
                | "blockquote" | "pre" | "form" | "section" | "article" | "header" | "footer"
                | "nav" | "main" | "aside" | "dl" | "figure" | "hr" | "address" | "fieldset"
                | "details" | "summary" | "figcaption"
        );
        if block_level {
            while self.current() != 0 && self.doc.tag(self.current()) == Some("p") {
                self.stack.pop();
            }
        }
        let closes: &[&str] = match name {
            "li" => &["li"],
            "dt" | "dd" => &["dt", "dd"],
            "tr" => &["tr", "td", "th"],
            "td" | "th" => &["td", "th"],
            "option" => &["option"],
            _ => &[],
        };
        if !closes.is_empty() {
            loop {
                let cur = self.current();
                match self.doc.tag(cur) {
                    Some(t) if closes.contains(&t) => {
                        self.stack.pop();
                    }
                    _ => break,
                }
            }
        }
    }

    fn handle_start(
        &mut self,
        tok: &mut Tokenizer,
        name: String,
        attrs: Vec<(String, String)>,
        self_closing: bool,
    ) {
        match name.as_str() {
            "html" => {
                if let Some(h) = self.html_node() {
                    for (k, v) in attrs {
                        self.doc.set_attr(h, &k, &v);
                    }
                } else {
                    let id = self.doc.create(NodeKind::Element(Element { name, attrs }));
                    self.doc.append(0, id);
                    self.stack.truncate(1);
                    self.stack.push(id);
                }
                return;
            }
            "head" => {
                let html = match self.html_node() {
                    Some(h) => h,
                    None => {
                        let h = self.doc.create(NodeKind::Element(Element { name: "html".into(), attrs: Vec::new() }));
                        self.doc.append(0, h);
                        h
                    }
                };
                let head = self.ensure_element(html, "head");
                self.stack.truncate(1);
                self.stack.push(html);
                self.stack.push(head);
                return;
            }
            "body" => {
                let html = match self.html_node() {
                    Some(h) => h,
                    None => {
                        let h = self.doc.create(NodeKind::Element(Element { name: "html".into(), attrs: Vec::new() }));
                        self.doc.append(0, h);
                        h
                    }
                };
                let body = self.ensure_element(html, "body");
                for (k, v) in attrs {
                    self.doc.set_attr(body, &k, &v);
                }
                self.stack.truncate(1);
                self.stack.push(html);
                self.stack.push(body);
                return;
            }
            _ => {}
        }

        // 保证有 html/body 骨架
        if self.stack.len() == 1 {
            self.ensure_body();
        }
        // head 之内的非 head 标签：先把 head 关掉
        if self.doc.tag(self.current()) == Some("head") && !HEAD_TAGS.contains(&name.as_str()) {
            self.stack.pop();
        }
        // 纯 head 标签且当前在 html 上：隐式开 head
        if HEAD_TAGS.contains(&name.as_str())
            && self.body_node().is_none()
            && matches!(self.doc.tag(self.current()), Some("html"))
        {
            let html = self.current();
            let head = self.ensure_element(html, "head");
            self.stack.push(head);
        }

        self.close_implied(&name);

        let id = self.doc.create(NodeKind::Element(Element { name: name.clone(), attrs }));
        let cur = self.current();
        self.doc.append(cur, id);

        let is_void = VOID.contains(&name.as_str());
        if is_void || self_closing {
            return;
        }
        self.stack.push(id);

        if RAWTEXT.contains(&name.as_str()) {
            let raw = tok.read_rawtext(&name);
            // 吞掉闭合标签本身
            if tok.starts_ci(&format!("</{name}")) {
                while let Some(c) = tok.bump() {
                    if c == '>' {
                        break;
                    }
                }
            }
            // 脚本内容也留在 DOM 里（JS 引擎要读），纯文本输出时再过滤
            self.doc.append_text(id, &raw);
            self.stack.pop();
        }
    }

    fn handle_end(&mut self, name: &str) {
        if name == "br" {
            if self.stack.len() == 1 {
                self.ensure_body();
            }
            let id = self.doc.create(NodeKind::Element(Element { name: "br".into(), attrs: Vec::new() }));
            let cur = self.current();
            self.doc.append(cur, id);
            return;
        }
        if let Some(pos) = self.stack.iter().rposition(|&id| self.doc.tag(id) == Some(name)) {
            self.stack.truncate(pos);
            if self.stack.is_empty() {
                self.stack.push(0);
            }
        }
    }

    fn handle_text(&mut self, s: String) {
        if s.is_empty() {
            return;
        }
        if self.stack.len() == 1 {
            if s.trim().is_empty() {
                return;
            }
            self.ensure_body();
        }
        let cur = self.current();
        if matches!(self.doc.tag(cur), Some("html") | Some("head")) && s.trim().is_empty() {
            return;
        }
        self.doc.append_text(cur, &s);
    }
}

pub fn parse(src: &str) -> Doc {
    let mut tok = Tokenizer::new(src);
    let mut p = Parser::new();
    while let Some(t) = tok.next_token() {
        match t {
            Token::Doctype => {}
            Token::Comment(c) => {
                let id = p.doc.create(NodeKind::Comment(c));
                let cur = p.current();
                p.doc.append(cur, id);
            }
            Token::Text(s) => p.handle_text(s),
            Token::StartTag { name, attrs, self_closing } => p.handle_start(&mut tok, name, attrs, self_closing),
            Token::EndTag { name } => p.handle_end(&name),
        }
    }
    // P13：声明式 Shadow DOM（<template shadowrootmode="open|closed">）
    crate::dom::upgrade_declarative_shadow_roots(&mut p.doc);
    p.doc
}

#[cfg(test)]
mod tests {
    use super::*;

    fn tags(doc: &Doc) -> Vec<String> {
        let mut v = Vec::new();
        for (i, n) in doc.nodes.iter().enumerate() {
            if let NodeKind::Element(e) = &n.kind {
                v.push(format!("{}#{}", e.name, i));
            }
        }
        v
    }

    #[test]
    fn basic_structure() {
        let doc = parse("<!doctype html><html><head><title>Hi</title></head><body><p>Hello <b>world</b></p></body></html>");
        assert_eq!(doc.document_title().as_deref(), Some("Hi"));
        assert!(doc.find_tag("p").is_some());
        assert!(doc.find_tag("b").is_some());
    }

    #[test]
    fn implicit_body_and_p_close() {
        let doc = parse("<p>one<p>two<div>block</div>");
        let ps: Vec<_> = tags(&doc).into_iter().filter(|t| t.starts_with("p#")).collect();
        assert_eq!(ps.len(), 2, "隐式 </p> 应产生两个独立段落");
        let p2 = ps[1].split('#').nth(1).unwrap().parse::<usize>().unwrap();
        let div = doc.find_tag("div").unwrap();
        assert_ne!(doc.nodes[div].parent, Some(p2), "div 不应嵌套在第二个 p 里");
    }

    #[test]
    fn rawtext_style() {
        let doc = parse("<style>p { color: red }</style><p>x</p>");
        let style = doc.find_tag("style").unwrap();
        let txt = doc.own_text(style);
        assert!(txt.contains("color: red"));
        // <style> 里的内容不算页面可见文本（否则 --text 会把 CSS 吐出来）
        assert!(doc.text_content(style).is_empty());
    }

    #[test]
    fn entities() {
        let doc = parse("<p>a &amp; b &lt; c &#65;</p>");
        let p = doc.find_tag("p").unwrap();
        assert_eq!(doc.text_content(p), "a & b < c A");
    }
}
