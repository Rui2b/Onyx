//! P2 无障碍基础：从 DOM 计算 ARIA 角色/可访问名称/值/状态的无障碍树，
//! 以及键盘可聚焦元素列表（Tab 焦点环与 Enter 激活由会话层使用）。

use crate::dom::{Doc, NodeId};

/// 读屏器（AT-SPI / NSAccessibility / UIA）对页面发起的操作，由 GUI 会话在下一帧写回 DOM。
#[derive(Clone, Debug, PartialEq)]
pub enum EditOp {
    SetText(String),
    Insert(usize, String),
    Delete(usize, usize),
    SetCaret(usize),
    SetSelection(usize, usize),
    /// 文本框获得键盘焦点，其余控件成为无障碍焦点
    GrabFocus,
}

#[derive(Clone, Debug)]
pub struct A11yNode {
    pub node: NodeId,
    pub role: String,
    pub name: String,
    pub value: String,
    pub checked: Option<bool>,
    pub disabled: bool,
    pub expanded: Option<bool>,
    pub level: Option<u32>,
    pub children: Vec<A11yNode>,
}

fn is_hidden(doc: &Doc, id: NodeId) -> bool {
    if doc.attr(id, "hidden").is_some() {
        return true;
    }
    if doc.attr(id, "aria-hidden").map(|v| v.eq_ignore_ascii_case("true")).unwrap_or(false) {
        return true;
    }
    if doc.attr(id, "type").map(|v| v.eq_ignore_ascii_case("hidden")).unwrap_or(false) {
        return true;
    }
    if let Some(s) = doc.attr(id, "style") {
        let lower = s.to_ascii_lowercase().replace(' ', "");
        if lower.contains("display:none") || lower.contains("visibility:hidden") {
            return true;
        }
    }
    false
}

/// 递归求文本（限制深度，避免异常 DOM 卡死）。
pub fn deep_text(doc: &Doc, id: NodeId) -> String {
    fn rec(doc: &Doc, id: NodeId, depth: usize, out: &mut String) {
        if depth > 64 { return; }
        if let Some(t) = doc.text(id) {
            out.push_str(t);
            return;
        }
        if is_hidden(doc, id) {
            return;
        }
        for &c in doc.children(id) {
            rec(doc, c, depth + 1, out);
        }
    }
    let mut out = String::new();
    rec(doc, id, 0, &mut out);
    while out.contains("  ") {
        out = out.replace("  ", " ");
    }
    out.trim().to_string()
}

/// 简化版无障碍名称计算（aria-labelledby > aria-label > 表单标签/占位符 > alt > 文本）。
pub fn accessible_name(doc: &Doc, id: NodeId) -> String {
    let tag = doc.tag(id).unwrap_or("");
    if let Some(labelledby) = doc.attr(id, "aria-labelledby") {
        let mut parts = Vec::new();
        for want in labelledby.split_whitespace() {
            for n in 0..doc.nodes.len() {
                if doc.attr(n, "id") == Some(want) {
                    let t = deep_text(doc, n);
                    if !t.is_empty() {
                        parts.push(t);
                    }
                    break;
                }
            }
        }
        if !parts.is_empty() {
            return parts.join(" ");
        }
    }
    if let Some(label) = doc.attr(id, "aria-label") {
        if !label.trim().is_empty() {
            return label.trim().to_string();
        }
    }
    match tag {
        "img" | "area" => {
            if let Some(alt) = doc.attr(id, "alt") {
                return alt.to_string();
            }
        }
        "input" => {
            let ty = doc.attr(id, "type").unwrap_or("text").to_ascii_lowercase();
            if ty == "submit" || ty == "button" || ty == "reset" {
                if let Some(v) = doc.attr(id, "value") {
                    return v.to_string();
                }
            }
            if let Some(idv) = doc.attr(id, "id") {
                for n in 0..doc.nodes.len() {
                    if doc.tag(n) == Some("label") && doc.attr(n, "for") == Some(idv) {
                        let t = deep_text(doc, n);
                        if !t.is_empty() {
                            return t;
                        }
                    }
                }
            }
            // 包裹它的 <label> 文本
            let mut cur = doc.parent(id);
            let mut depth = 0;
            while let Some(p) = cur {
                if doc.tag(p) == Some("label") {
                    let t = deep_text(doc, p);
                    if !t.is_empty() {
                        return t;
                    }
                }
                cur = doc.parent(p);
                depth += 1;
                if depth > 16 { break; }
            }
            if let Some(ph) = doc.attr(id, "placeholder") {
                if !ph.trim().is_empty() {
                    return ph.trim().to_string();
                }
            }
            if let Some(name) = doc.attr(id, "name") {
                if !name.is_empty() {
                    return name.to_string();
                }
            }
            return ty;
        }
        "textarea" | "select" => {
            if let Some(ph) = doc.attr(id, "placeholder") {
                if !ph.trim().is_empty() {
                    return ph.trim().to_string();
                }
            }
        }
        "video" | "audio" => {
            if let Some(t) = doc.attr(id, "title") {
                if !t.is_empty() {
                    return t.to_string();
                }
            }
        }
        _ => {}
    }
    if let Some(title) = doc.attr(id, "title") {
        if !title.trim().is_empty() {
            return title.trim().to_string();
        }
    }
    deep_text(doc, id)
}

pub fn role_of(doc: &Doc, id: NodeId) -> String {
    if let Some(r) = doc.attr(id, "role") {
        let r = r.trim().to_ascii_lowercase();
        if !r.is_empty() {
            return r;
        }
    }
    let tag = doc.tag(id).unwrap_or("");
    match tag {
        "a" | "area" if doc.attr(id, "href").is_some() => "link",
        "button" | "summary" => "button",
        "input" => match doc.attr(id, "type").unwrap_or("text").to_ascii_lowercase().as_str() {
            "checkbox" => "checkbox",
            "radio" => "radio",
            "range" => "slider",
            "number" => "spinbutton",
            "submit" | "reset" | "button" | "image" => "button",
            "search" => "searchbox",
            _ => "textbox",
        },
        "textarea" => "textbox",
        "select" => {
            if doc.attr(id, "multiple").is_some() { "listbox" } else { "combobox" }
        }
        "img" => "img",
        "h1" | "h2" | "h3" | "h4" | "h5" | "h6" => "heading",
        "nav" => "navigation",
        "main" => "main",
        "header" => "banner",
        "footer" => "contentinfo",
        "aside" => "complementary",
        "section" => "region",
        "article" => "article",
        "form" => "form",
        "table" => "table",
        "tr" => "row",
        "td" => "cell",
        "th" => "columnheader",
        "ul" | "ol" => "list",
        "li" => "listitem",
        "dialog" => "dialog",
        "video" => "video",
        "audio" => "audio",
        "canvas" => "img",
        "iframe" => "iframe",
        "p" => "paragraph",
        "#document" => "document",
        _ => "generic",
    }
    .to_string()
}

fn has_accessible_content(doc: &Doc, id: NodeId, role: &str) -> bool {
    match role {
        "link" | "button" | "textbox" | "checkbox" | "radio" | "combobox" | "listbox"
        | "slider" | "spinbutton" | "heading" | "img" | "navigation" | "main" | "banner"
        | "contentinfo" | "complementary" | "region" | "article" | "form" | "table" | "row"
        | "cell" | "columnheader" | "list" | "listitem" | "dialog" | "video" | "audio"
        | "iframe" | "paragraph" | "searchbox" => true,
        "generic" => {
            doc.attr(id, "aria-label").is_some()
                || doc.attr(id, "aria-labelledby").is_some()
                || doc.attr(id, "role").is_some()
        }
        _ => doc.attr(id, "aria-label").is_some(),
    }
}

fn value_of(doc: &Doc, id: NodeId, role: &str) -> String {
    if let Some(v) = doc.attr(id, "aria-valuetext") {
        return v.to_string();
    }
    match role {
        "textbox" | "searchbox" | "spinbutton" | "slider" | "combobox" | "listbox" => {
            if let Some(v) = doc.attr(id, "aria-valuenow") {
                return v.to_string();
            }
            if doc.tag(id) == Some("textarea") {
                // 会话层编辑文本域时把当前内容写在 value 属性上（优先于初始文本内容）
                if let Some(v) = doc.attr(id, "value") {
                    return v.to_string();
                }
                return doc.text_content(id).trim().to_string();
            }
            if doc.tag(id) == Some("select") {
                // 选中的 option 文本
                let mut stack = vec![id];
                while let Some(n) = stack.pop() {
                    if doc.tag(n) == Some("option") && doc.attr(n, "selected").is_some() {
                        return deep_text(doc, n);
                    }
                    for &c in doc.children(n).iter().rev() {
                        stack.push(c);
                    }
                }
                return String::new();
            }
            if let Some(v) = doc.attr(id, "value") {
                return v.to_string();
            }
            if doc.tag(id) == Some("input") {
                return String::new();
            }
            String::new()
        }
        "checkbox" | "radio" => {
            if let Some(c) = doc.attr(id, "aria-checked") {
                return c.to_string();
            }
            if doc.attr(id, "checked").is_some() { "true".into() } else { "false".into() }
        }
        _ => String::new(),
    }
}

fn status_bool(doc: &Doc, id: NodeId, attr: &str) -> Option<bool> {
    doc.attr(id, attr).map(|v| !v.eq_ignore_ascii_case("false"))
}

fn build(doc: &Doc, id: NodeId, depth: usize) -> Option<Vec<A11yNode>> {
    if depth > 64 || is_hidden(doc, id) {
        return None;
    }
    if doc.tag(id).is_none() {
        return None;
    }
    let role = role_of(doc, id);
    let name = accessible_name(doc, id);
    let value = value_of(doc, id, &role);
    let checked = match role.as_str() {
        "checkbox" | "radio" => Some(doc.attr(id, "checked").is_some() || doc.attr(id, "aria-checked").map(|v| v == "true").unwrap_or(false)),
        _ => doc.attr(id, "aria-checked").map(|v| v == "true"),
    };
    let disabled = doc.attr(id, "disabled").is_some() || doc.attr(id, "aria-disabled").map(|v| v == "true").unwrap_or(false);
    let expanded = status_bool(doc, id, "aria-expanded");
    let level = if role == "heading" {
        doc.tag(id).and_then(|t| t.strip_prefix('h')).and_then(|n| n.parse().ok())
            .or_else(|| doc.attr(id, "aria-level").and_then(|v| v.parse().ok()))
    } else {
        None
    };
    let mut children = Vec::new();
    for &c in doc.children(id) {
        if let Some(mut kids) = build(doc, c, depth + 1) {
            children.append(&mut kids);
        }
    }
    let include = has_accessible_content(doc, id, &role)
        || checked.is_some()
        || expanded.is_some()
        || doc.attr(id, "aria-label").is_some()
        || doc.attr(id, "aria-labelledby").is_some();
    if !include && role == "generic" {
        return Some(children);
    }
    if !include && children.is_empty() && name.is_empty() && value.is_empty() {
        return None;
    }
    Some(vec![A11yNode {
        node: id,
        role,
        name,
        value,
        checked,
        disabled,
        expanded,
        level,
        children,
    }])
}

pub fn tree(doc: &Doc) -> A11yNode {
    let root = doc.find_tag("body").or_else(|| doc.find_tag("html")).unwrap_or_else(|| doc.root());
    let mut children = Vec::new();
    for &c in doc.children(root) {
        if let Some(mut kids) = build(doc, c, 0) {
            children.append(&mut kids);
        }
    }
    if children.is_empty() {
        children = build(doc, root, 0).unwrap_or_default();
    }
    A11yNode {
        node: root,
        role: "document".into(),
        name: doc.find_tag("title").map(|t| deep_text(doc, t)).unwrap_or_default(),
        value: String::new(),
        checked: None,
        disabled: false,
        expanded: None,
        level: None,
        children,
    }
}

pub fn to_json(node: &A11yNode) -> String {
    fn esc(s: &str) -> String {
        let mut out = String::new();
        for c in s.chars() {
            match c {
                '"' => out.push_str("\\\""),
                '\\' => out.push_str("\\\\"),
                '\n' => out.push_str("\\n"),
                c if (c as u32) < 0x20 => out.push_str(" "),
                c => out.push(c),
            }
        }
        out
    }
    let mut out = String::from("{");
    out.push_str(&format!("\"role\":\"{}\",\"name\":\"{}\"", esc(&node.role), esc(&node.name)));
    if !node.value.is_empty() {
        out.push_str(&format!(",\"value\":\"{}\"", esc(&node.value)));
    }
    if let Some(c) = node.checked { out.push_str(&format!(",\"checked\":{c}")); }
    if node.disabled { out.push_str(",\"disabled\":true"); }
    if let Some(e) = node.expanded { out.push_str(&format!(",\"expanded\":{e}")); }
    if let Some(l) = node.level { out.push_str(&format!(",\"level\":{l}")); }
    out.push_str(",\"children\":[");
    for (i, c) in node.children.iter().enumerate() {
        if i > 0 { out.push(','); }
        out.push_str(&to_json(c));
    }
    out.push_str("]}");
    out
}

/// 键盘 Tab 可聚焦元素（文档顺序）。
pub fn focusables(doc: &Doc) -> Vec<NodeId> {
    let mut out = Vec::new();
    fn rec(doc: &Doc, id: NodeId, out: &mut Vec<NodeId>, depth: usize) {
        if depth > 64 || is_hidden(doc, id) { return; }
        let tag = doc.tag(id).unwrap_or("");
        let ti = doc.attr(id, "tabindex").and_then(|v| v.parse::<i32>().ok());
        let focusable = match ti {
            Some(v) if v < 0 => false,
            Some(_) => true,
            None => match tag {
                "a" | "area" => doc.attr(id, "href").is_some(),
                "button" | "input" | "select" | "textarea" | "summary" => {
                    doc.attr(id, "disabled").is_none()
                }
                "video" | "audio" => doc.attr(id, "controls").is_some(),
                _ => doc.attr(id, "contenteditable").is_some(),
            },
        };
        if focusable {
            out.push(id);
        }
        for &c in doc.children(id) {
            rec(doc, c, out, depth + 1);
        }
    }
    let root = doc.root();
    for &c in doc.children(root) {
        rec(doc, c, &mut out, 0);
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn tree_extracts_roles_names_and_states() {
        let doc = crate::html::parse(
            r#"<!doctype html><html><head><title>Accessible Page</title></head><body>
            <header><h1 id="title">Hello</h1></header>
            <nav aria-label="Main"><a href="/x">Go</a></nav>
            <main>
              <form>
                <label for="q">Search</label>
                <input id="q" type="search" value="abc">
                <input type="checkbox" checked aria-label="Agree">
                <button disabled>Submit</button><button>OK</button>
              </form>
              <img src="a.png" alt="Logo">
              <div hidden>Secret</div>
            </main>
            </body></html>"#,
        );
        let t = tree(&doc);
        let json = to_json(&t);
        assert!(json.contains("\"role\":\"document\""), "{json}");
        assert!(json.contains("\"role\":\"heading\",\"name\":\"Hello\""), "{json}");
        assert!(json.contains("\"role\":\"navigation\",\"name\":\"Main\""), "{json}");
        assert!(json.contains("\"role\":\"searchbox\",\"name\":\"Search\",\"value\":\"abc\""), "{json}");
        assert!(json.contains("\"role\":\"checkbox\",\"name\":\"Agree\",\"value\":\"true\",\"checked\":true"), "{json}");
        assert!(json.contains("\"role\":\"button\",\"name\":\"Submit\",\"disabled\":true"), "{json}");
        assert!(json.contains("\"role\":\"img\",\"name\":\"Logo\""), "{json}");
        assert!(!json.contains("Secret"), "{json}");
        let f = focusables(&doc);
        assert!(f.len() >= 4, "focusables={f:?}");
        let tags: Vec<&str> = f.iter().filter_map(|id| doc.tag(*id)).collect();
        assert!(tags.contains(&"a"));
        assert!(tags.contains(&"input"));
        assert!(tags.contains(&"button"));
    }
}
