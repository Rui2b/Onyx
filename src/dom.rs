//! DOM 树。使用 arena + 子节点 Vec 的简单结构，足以支撑排版引擎。

pub type NodeId = usize;

#[derive(Clone, Debug)]
pub struct Element {
    pub name: String,
    pub attrs: Vec<(String, String)>,
}

#[derive(Clone, Debug)]
pub enum NodeKind {
    Document,
    Element(Element),
    Text(String),
    Comment(String),
}

#[derive(Clone, Debug)]
pub struct Node {
    pub parent: Option<NodeId>,
    pub children: Vec<NodeId>,
    pub kind: NodeKind,
}

pub struct Doc {
    pub nodes: Vec<Node>,
}

impl Doc {
    pub fn new() -> Self {
        Doc {
            nodes: vec![Node { parent: None, children: Vec::new(), kind: NodeKind::Document }],
        }
    }

    pub fn root(&self) -> NodeId {
        0
    }

    pub fn create(&mut self, kind: NodeKind) -> NodeId {
        let id = self.nodes.len();
        self.nodes.push(Node { parent: None, children: Vec::new(), kind });
        id
    }

    pub fn append(&mut self, parent: NodeId, child: NodeId) {
        self.nodes[child].parent = Some(parent);
        self.nodes[parent].children.push(child);
    }

    pub fn detach(&mut self, child: NodeId) {
        if let Some(p) = self.nodes[child].parent {
            self.nodes[p].children.retain(|&c| c != child);
            self.nodes[child].parent = None;
        }
    }

    /// 在 parent 的 children 中把 child 插到 reference 前；reference 为空或不在 parent 下则追加。
    pub fn insert_before(&mut self, parent: NodeId, child: NodeId, reference: Option<NodeId>) {
        self.detach(child);
        if let Some(r) = reference {
            if let Some(pos) = self.nodes[parent].children.iter().position(|&c| c == r) {
                self.nodes[parent].children.insert(pos, child);
                self.nodes[child].parent = Some(parent);
                return;
            }
        }
        self.append(parent, child);
    }

    pub fn parent(&self, id: NodeId) -> Option<NodeId> {
        self.nodes.get(id).and_then(|n| n.parent)
    }

    pub fn next_sibling(&self, id: NodeId) -> Option<NodeId> {
        let p = self.parent(id)?;
        let ch = &self.nodes[p].children;
        let pos = ch.iter().position(|&c| c == id)?;
        ch.get(pos + 1).copied()
    }

    pub fn prev_sibling(&self, id: NodeId) -> Option<NodeId> {
        let p = self.parent(id)?;
        let ch = &self.nodes[p].children;
        let pos = ch.iter().position(|&c| c == id)?;
        if pos == 0 { None } else { Some(ch[pos - 1]) }
    }

    pub fn remove_attr(&mut self, id: NodeId, name: &str) {
        if let NodeKind::Element(e) = &mut self.nodes[id].kind {
            e.attrs.retain(|(k, _)| !k.eq_ignore_ascii_case(name));
        }
    }

    pub fn node_type(&self, id: NodeId) -> u8 {
        match &self.nodes.get(id).map(|n| &n.kind) {
            Some(NodeKind::Element(e)) if e.name == "#fragment" => 11,
            Some(NodeKind::Element(_)) => 1,
            Some(NodeKind::Text(_)) => 3,
            Some(NodeKind::Comment(_)) => 8,
            Some(NodeKind::Document) => 9,
            None => 0,
        }
    }

    pub fn node_name(&self, id: NodeId) -> String {
        match &self.nodes.get(id).map(|n| &n.kind) {
            Some(NodeKind::Element(e)) if e.name == "#fragment" => "#document-fragment".into(),
            Some(NodeKind::Element(e)) => e.name.to_uppercase(),
            Some(NodeKind::Text(_)) => "#text".into(),
            Some(NodeKind::Comment(_)) => "#comment".into(),
            Some(NodeKind::Document) => "#document".into(),
            None => String::new(),
        }
    }

    pub fn node_value(&self, id: NodeId) -> String {
        match &self.nodes.get(id).map(|n| &n.kind) {
            Some(NodeKind::Text(t)) | Some(NodeKind::Comment(t)) => t.clone(),
            _ => String::new(),
        }
    }

    pub fn set_node_value(&mut self, id: NodeId, text: &str) {
        if let Some(Node { kind: NodeKind::Text(t) | NodeKind::Comment(t), .. }) = self.nodes.get_mut(id) {
            *t = text.to_string();
        }
    }

    /// 追加文本节点；若最后一个子节点也是文本则直接拼接。
    pub fn append_text(&mut self, parent: NodeId, text: &str) {
        if let Some(&last) = self.nodes[parent].children.last() {
            if let NodeKind::Text(t) = &mut self.nodes[last].kind {
                t.push_str(text);
                return;
            }
        }
        let id = self.create(NodeKind::Text(text.to_string()));
        self.append(parent, id);
    }

    pub fn children(&self, id: NodeId) -> &[NodeId] {
        &self.nodes[id].children
    }

    pub fn is_element(&self, id: NodeId) -> bool {
        matches!(self.nodes[id].kind, NodeKind::Element(_))
    }

    pub fn tag(&self, id: NodeId) -> Option<&str> {
        match &self.nodes[id].kind {
            NodeKind::Element(e) => Some(&e.name),
            _ => None,
        }
    }

    pub fn text(&self, id: NodeId) -> Option<&str> {
        match &self.nodes[id].kind {
            NodeKind::Text(t) => Some(t),
            _ => None,
        }
    }

    pub fn attr(&self, id: NodeId, name: &str) -> Option<&str> {
        match &self.nodes[id].kind {
            NodeKind::Element(e) => e
                .attrs
                .iter()
                .find(|(k, _)| k.eq_ignore_ascii_case(name))
                .map(|(_, v)| v.as_str()),
            _ => None,
        }
    }

    /// 元素上的全部属性（用于把子树从一个 Doc 拷到另一个 Doc）
    pub fn element_attrs(&self, id: NodeId) -> &[(String, String)] {
        match &self.nodes[id].kind {
            NodeKind::Element(e) => &e.attrs,
            _ => &[],
        }
    }

    pub fn set_attr(&mut self, id: NodeId, name: &str, value: &str) {
        if let NodeKind::Element(e) = &mut self.nodes[id].kind {
            if let Some(slot) = e.attrs.iter_mut().find(|(k, _)| k.eq_ignore_ascii_case(name)) {
                slot.1 = value.to_string();
            } else {
                e.attrs.push((name.to_string(), value.to_string()));
            }
        }
    }

    pub fn classes(&self, id: NodeId) -> Vec<&str> {
        match self.attr(id, "class") {
            Some(v) => v.split_whitespace().collect(),
            None => Vec::new(),
        }
    }

    /// 不分配 Vec 的 class 判断（样式匹配热路径，apple.com 一帧要调上百万次）
    pub fn has_class(&self, id: NodeId, cls: &str) -> bool {
        match self.attr(id, "class") {
            Some(v) => v.split_whitespace().any(|c| c == cls),
            None => false,
        }
    }

    /// 元素在同父节点中的序号（0 起，只数元素）。
    pub fn element_index(&self, id: NodeId) -> usize {
        let Some(p) = self.nodes[id].parent else { return 0 };
        let mut i = 0;
        for &c in &self.nodes[p].children {
            if self.is_element(c) {
                if c == id {
                    return i;
                }
                i += 1;
            }
        }
        0
    }

    pub fn document_title(&self) -> Option<String> {
        self.find_tag("title").and_then(|t| {
            let mut s = String::new();
            for &c in self.children(t) {
                if let Some(txt) = self.text(c) {
                    s.push_str(txt);
                }
            }
            Some(s.split_whitespace().collect::<Vec<_>>().join(" "))
        })
    }

    pub fn find_tag(&self, tag: &str) -> Option<NodeId> {
        let mut stack = vec![self.root()];
        while let Some(id) = stack.pop() {
            if self.tag(id) == Some(tag) {
                return Some(id);
            }
            for &c in self.children(id).iter().rev() {
                stack.push(c);
            }
        }
        None
    }

    /// 只取该节点的直接文本子节点（<script> 内容就存在这里）
    pub fn own_text(&self, id: NodeId) -> String {
        let mut out = String::new();
        for &c in self.children(id) {
            if let Some(t) = self.text(c) {
                out.push_str(t);
            }
        }
        out
    }

    /// 拼出元素下所有文本（用于调试与 `--text` 输出）。
    pub fn text_content(&self, id: NodeId) -> String {
        let mut out = String::new();
        self.collect_text(id, &mut out);
        out
    }

    fn collect_text(&self, id: NodeId, out: &mut String) {
        // <script>/<style>/<title> 里的内容不算页面可见文本
        if matches!(self.tag(id), Some("script") | Some("style") | Some("title")) {
            return;
        }
        if let Some(t) = self.text(id) {
            out.push_str(t);
        }
        for &c in self.children(id) {
            self.collect_text(c, out);
        }
    }

    /// 序列化回 HTML（`--dump-dom`）。
    pub fn serialize(&self, id: NodeId, indent: usize, out: &mut String) {
        let pad = "  ".repeat(indent);
        match &self.nodes[id].kind {
            NodeKind::Document => {
                for &c in self.children(id) {
                    self.serialize(c, indent, out);
                }
            }
            NodeKind::Element(e) => {
                out.push_str(&pad);
                out.push('<');
                out.push_str(&e.name);
                for (k, v) in &e.attrs {
                    out.push(' ');
                    out.push_str(k);
                    out.push_str("=\"");
                    out.push_str(&v.replace('"', "&quot;"));
                    out.push('"');
                }
                out.push_str(">\n");
                for &c in self.children(id) {
                    self.serialize(c, indent + 1, out);
                }
            }
            NodeKind::Text(t) => {
                let trimmed = t.trim();
                if !trimmed.is_empty() {
                    out.push_str(&pad);
                    out.push_str(&trimmed.replace('<', "&lt;"));
                    out.push('\n');
                }
            }
            NodeKind::Comment(c) => {
                out.push_str(&pad);
                out.push_str("<!-- ");
                out.push_str(&c.replace("--", "__"));
                out.push_str(" -->\n");
            }
        }
    }
}

pub fn count_nodes(doc: &Doc) -> (usize, usize, usize) {
    let (mut el, mut text, mut other) = (0, 0, 0);
    for n in &doc.nodes {
        match n.kind {
            NodeKind::Element(_) => el += 1,
            NodeKind::Text(_) => text += 1,
            _ => other += 1,
        }
    }
    (el, text, other)
}

/// P13：声明式 Shadow DOM —— 把 `<template shadowrootmode="open|closed">` 升级成影子根：
/// 新建 `<div data-prism-shadow="<cid>">` 作为影子根挂到宿主下（放在模板原来的位置），
/// 模板的子节点整体搬进影子根，宿主上打 `data-prism-shadow-host="<cid>"`（closed 另加
/// `data-prism-shadow-closed`）；模板本身从树上摘掉。样式作用域、slot 投影沿用 attachShadow 的约定。
pub fn upgrade_declarative_shadow_roots(doc: &mut Doc) {
    let templates: Vec<NodeId> = (0..doc.nodes.len())
        .filter(|&i| doc.is_element(i) && doc.tag(i) == Some("template"))
        .filter(|&i| matches!(doc.attr(i, "shadowrootmode"), Some("open") | Some("closed")))
        .collect();
    for tpl in templates {
        let Some(host) = doc.parent(tpl) else { continue };
        if host == 0 {
            continue;
        }
        let mode = doc.attr(tpl, "shadowrootmode").unwrap_or("open").to_string();
        let cid = doc.create(NodeKind::Element(Element { name: "div".into(), attrs: Vec::new() }));
        // 影子根的 data-prism-shadow 值就是它自己的节点 id，与 attachShadow 一致
        doc.set_attr(cid, "data-prism-shadow", &cid.to_string());
        // 模板内容搬进影子根
        for c in doc.children(tpl).to_vec() {
            doc.detach(c);
            doc.append(cid, c);
        }
        // 影子根替换模板在宿主中的位置
        doc.insert_before(host, cid, Some(tpl));
        doc.detach(tpl);
        doc.set_attr(host, "data-prism-shadow-host", &cid.to_string());
        if mode == "closed" {
            doc.set_attr(host, "data-prism-shadow-closed", "1");
        }
    }
}
