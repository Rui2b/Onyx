//! 迷你 JavaScript 引擎（子集实现，够跑页面交互脚本）。
//!
//! 结构：词法 → 递归下降/Pratt 语法分析 → AST → 树遍历求值。
//! 值模型：Undefined/Null/Bool/Number/String/Object/Function，对象是
//! `HashMap<String, Value>` 加一个"种类"标记（普通对象、数组、DOM 元素…）。
//!
//! 支持的语法：var/let/const、函数声明与函数表达式、if/else、while、
//! for(;;)、break/continue/return、块、三元、`&& || !`、算术与比较、
//! `= += -= *= /=`、前后缀 `++/--`、成员访问 `a.b` / `a[b]`、调用、
//! 数组/对象字面量、注释。
//!
//! 内建：console.log / alert / Math.* / String / Number / parseInt /
//! parseFloat / isNaN / document.querySelector(All) / getElementById /
//! 元素上的 getAttribute / setAttribute / addEventListener / classList /
//! style / textContent / innerHTML / append / remove。

use std::cell::RefCell;
use std::collections::HashMap;
use std::rc::Rc;

// ------------------------------------------------------------------ 值

#[derive(Clone)]
pub enum Value {
    Undef,
    Null,
    Bool(bool),
    Num(f64),
    Str(Rc<String>),
    Obj(Rc<RefCell<Obj>>),
    Func(Rc<Func>),
}

pub struct Obj {
    pub props: HashMap<String, Value>,
    pub kind: ObjKind,
}

impl PartialEq for Value {
    fn eq(&self, other: &Self) -> bool {
        match (self, other) {
            (Value::Undef, Value::Undef) | (Value::Null, Value::Null) => true,
            (Value::Bool(a), Value::Bool(b)) => a == b,
            (Value::Num(a), Value::Num(b)) => a == b,
            (Value::Str(a), Value::Str(b)) => a == b,
            (Value::Obj(a), Value::Obj(b)) => Rc::ptr_eq(a, b),
            (Value::Func(a), Value::Func(b)) => Rc::ptr_eq(a, b),
            _ => false,
        }
    }
}

/// Map 的存储：按插入顺序，键用 `key_of` 归一化后比较
#[derive(Clone, Debug, Default)]
pub struct MapStore {
    pub items: Vec<(Value, Value)>,
}

/// Set 的存储：按插入顺序，元素用 `key_of` 去重
#[derive(Clone, Debug, Default)]
pub struct SetStore {
    pub items: Vec<Value>,
}

// 同一个 Map/Set 对象在 JS 里只和自己相等，所以按指针判等
impl PartialEq for MapStore {
    fn eq(&self, other: &Self) -> bool {
        std::ptr::eq(self, other)
    }
}

impl PartialEq for SetStore {
    fn eq(&self, other: &Self) -> bool {
        std::ptr::eq(self, other)
    }
}

/// 把值变成可比较的键串：对象按指针区分，数字按数值，字符串按内容
pub fn key_of(v: &Value) -> String {
    match v {
        Value::Undef => "u".into(),
        Value::Null => "n".into(),
        Value::Bool(b) => format!("b{b}"),
        Value::Num(n) => {
            if n.fract() == 0.0 {
                format!("d{}", *n as i64)
            } else {
                format!("d{n}")
            }
        }
        Value::Str(s) => format!("s{}", **s),
        Value::Obj(o) => format!("o{:p}", Rc::as_ptr(o)),
        Value::Func(f) => format!("f{:p}", Rc::as_ptr(f)),
    }
}

/// `for...of` 的取值：数组按下标、字符串按字符、Map 给 [k,v]、Set 给元素
pub fn iterate(v: &Value) -> Vec<Value> {
    match v {
        Value::Str(s) => s.chars().map(|c| Value::str(c.to_string())).collect(),
        Value::Obj(o) => {
            let b = o.borrow();
            match &b.kind {
                ObjKind::Map(m) => m
                    .borrow()
                    .items
                    .iter()
                    .map(|(k, v)| pair_value(k.clone(), v.clone()))
                    .collect(),
                ObjKind::Set(s) => s.borrow().items.clone(),
                _ => {
                    let n = b.props.get("length").map(|x| x.to_num() as usize).unwrap_or(0);
                    (0..n)
                        .map(|i| b.props.get(&i.to_string()).cloned().unwrap_or(Value::Undef))
                        .collect()
                }
            }
        }
        _ => Vec::new(),
    }
}

/// 把一组值包成 JS 数组
fn array_of(vs: Vec<Value>) -> Value {
    let mut h = HashMap::new();
    for (i, v) in vs.iter().enumerate() {
        h.insert(i.to_string(), v.clone());
    }
    h.insert("length".into(), Value::Num(vs.len() as f64));
    Value::Obj(Rc::new(RefCell::new(Obj { props: h, kind: ObjKind::Arr })))
}

/// `[a, b]` 这种两元数组
fn pair_value(a: Value, b: Value) -> Value {
    let mut h = HashMap::new();
    h.insert("0".into(), a);
    h.insert("1".into(), b);
    h.insert("length".into(), Value::Num(2.0));
    Value::Obj(Rc::new(RefCell::new(Obj { props: h, kind: ObjKind::Arr })))
}

fn split_pair(v: &Value) -> (Value, Value) {
    if let Value::Obj(o) = v {
        let b = o.borrow();
        let a = b.props.get("0").cloned().unwrap_or(Value::Undef);
        let c = b.props.get("1").cloned().unwrap_or(Value::Undef);
        return (a, c);
    }
    (v.clone(), Value::Undef)
}

/// `for...in`：对象的可枚举字符串键
pub fn keys_of(v: &Value) -> Vec<Value> {
    match v {
        Value::Obj(o) => {
            let b = o.borrow();
            let mut out: Vec<Value> = Vec::new();
            if let Some(Value::Num(n)) = b.props.get("length") {
                if matches!(b.kind, ObjKind::Arr) {
                    for i in 0..(*n as usize) {
                        out.push(Value::str(i.to_string()));
                    }
                    return out;
                }
            }
            let mut ks: Vec<&String> = b.props.keys().filter(|k| !k.starts_with("__")).collect();
            // 属性存在 HashMap 里，没有插入序；排序保证每次遍历顺序一致
            ks.sort();
            for k in ks {
                out.push(Value::str(k.clone()));
            }
            out
        }
        _ => Vec::new(),
    }
}

#[derive(Clone, Debug, PartialEq)]
pub enum ObjKind {
    Plain,
    Arr,
    /// DOM 元素，存节点 id
    Element(usize),
    /// 元素的 style 对象，存节点 id
    Style(usize),
    /// 元素的 classList，存节点 id
    Classes(usize),
    Document,
    Math,
    /// 正则字面量：模式 + 标志
    Regex(String, String),
    /// Canvas 2D 上下文：绑定的节点 id + 位图
    Canvas(usize, Rc<RefCell<crate::canvas::Canvas>>),
    /// createLinearGradient / createRadialGradient 的返回值
    Gradient(Rc<RefCell<crate::canvas::Gradient>>),
    /// Map：有序的键值对（键按 JS 语义做同值比较）
    Map(Rc<RefCell<MapStore>>),
    /// Set：有序去重集合
    Set(Rc<RefCell<SetStore>>),
    /// Symbol：描述 + 唯一编号
    Symbol(String, u64),
    /// Proxy：目标对象 + 处理器对象（get / set 陷阱）
    Proxy(Value, Value),
}

pub struct Func {
    pub name: String,
    pub params: Vec<String>,
    pub body: Option<Vec<Stmt>>,
    pub env: Env,
    pub native: Option<&'static str>,
    /// class 独有的原型与静态成员；普通函数为 None
    pub class: Option<ClassVal>,
    /// async 函数：调用结果自动包成 Promise
    pub is_async: bool,
}

/// class 的运行时数据：实例共用的原型对象 + 类的静态成员
pub struct ClassVal {
    pub proto: Rc<RefCell<Obj>>,
    pub statics: HashMap<String, Value>,
    pub parent: Option<Value>,
}

impl std::fmt::Debug for Value {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "{}", self.to_display())
    }
}

impl Value {
    pub fn str(s: impl Into<String>) -> Value {
        Value::Str(Rc::new(s.into()))
    }

    pub fn truthy(&self) -> bool {
        match self {
            Value::Undef | Value::Null => false,
            Value::Bool(b) => *b,
            Value::Num(n) => *n != 0.0 && !n.is_nan(),
            Value::Str(s) => !s.is_empty(),
            _ => true,
        }
    }

    pub fn to_num(&self) -> f64 {
        match self {
            Value::Undef => f64::NAN,
            Value::Null => 0.0,
            Value::Bool(b) => {
                if *b {
                    1.0
                } else {
                    0.0
                }
            }
            Value::Num(n) => *n,
            Value::Str(s) => s.trim().parse::<f64>().unwrap_or(f64::NAN),
            Value::Obj(o) => {
                if o.borrow().kind == ObjKind::Arr {
                    let x = o.borrow();
                    x.props.get("length").map(|v| v.to_num()).unwrap_or(0.0)
                } else {
                    f64::NAN
                }
            }
            _ => f64::NAN,
        }
    }

    pub fn to_display(&self) -> String {
        match self {
            Value::Undef => "undefined".into(),
            Value::Null => "null".into(),
            Value::Bool(b) => b.to_string(),
            Value::Num(n) => {
                if n.is_nan() {
                    "NaN".into()
                } else if n.fract() == 0.0 && n.abs() < 1e15 {
                    format!("{}", *n as i64)
                } else {
                    let s = format!("{n:.6}");
                    s.trim_end_matches('0').trim_end_matches('.').to_string()
                }
            }
            Value::Str(s) => (**s).clone(),
            Value::Obj(o) => match o.borrow().kind {
                ObjKind::Arr => {
                    let ob = o.borrow();
                    let n = ob.props.get("length").map(|v| v.to_num() as usize).unwrap_or(0);
                    let mut parts = Vec::new();
                    for i in 0..n {
                        let v = ob.props.get(&i.to_string()).cloned().unwrap_or(Value::Undef);
                        parts.push(match v {
                            Value::Null => String::new(),
                            other => other.to_display(),
                        });
                    }
                    parts.join(",")
                }
                ObjKind::Element(_) => "[object HTMLElement]".into(),
                ObjKind::Document => "[object Document]".into(),
                ObjKind::Map(_) => "[object Map]".into(),
                ObjKind::Set(_) => "[object Set]".into(),
                ObjKind::Symbol(ref desc, _) => format!("Symbol({desc})"),
                _ => "[object Object]".into(),
            },
            Value::Func(f) => format!("function {}() {{ ... }}", f.name),
        }
    }

    pub fn to_js_string(&self) -> String {
        self.to_display()
    }
}

// ------------------------------------------------------------------ 词法

#[derive(Clone, Debug, PartialEq)]
enum Tok {
    Num(f64),
    Str(String),
    Ident(String),
    Kw(&'static str),
    Punct(String),
    /// 正则字面量：模式 + 标志
    RegexLit(String, String),
    Eof,
}

fn tokenize(src: &str) -> Result<Vec<Tok>, String> {
    let chars: Vec<char> = src.chars().collect();
    let mut out = Vec::new();
    let mut i = 0usize;
    const KEYWORDS: &[&str] = &[
        "var", "let", "const", "function", "return", "if", "else", "while", "for", "break",
        "continue", "true", "false", "null", "undefined", "typeof", "new", "of", "in", "this",
        "class", "extends", "try", "catch", "finally", "throw", "async", "await", "delete",
        "instanceof", "void", "do", "switch", "case", "default", "static", "get", "set", "super",
    ];
    while i < chars.len() {
        let c = chars[i];
        if c.is_whitespace() {
            i += 1;
            continue;
        }
        if c == '/' && !(i + 1 < chars.len() && (chars[i + 1] == '/' || chars[i + 1] == '*')) {
            // 处在「期望操作数」的位置时，/ 开启正则字面量
            let allows = match out.last() {
                None => true,
                Some(Tok::Punct(p)) => !matches!(p.as_str(), ")" | "]" | "}"),
                Some(Tok::Kw(k)) => {
                    !matches!(*k, "this" | "true" | "false" | "null" | "undefined")
                }
                Some(Tok::Eof) => true,
                _ => false,
            };
            if allows {
                let mut pat = String::new();
                i += 1;
                let mut closed = false;
                while i < chars.len() {
                    let ch = chars[i];
                    if ch == '\\' && i + 1 < chars.len() {
                        pat.push(ch);
                        pat.push(chars[i + 1]);
                        i += 2;
                        continue;
                    }
                    if ch == '/' {
                        closed = true;
                        i += 1;
                        break;
                    }
                    if ch == '\n' {
                        break;
                    }
                    pat.push(ch);
                    i += 1;
                }
                if closed {
                    let mut flags = String::new();
                    while i < chars.len() && chars[i].is_ascii_alphabetic() {
                        flags.push(chars[i]);
                        i += 1;
                    }
                    out.push(Tok::RegexLit(pat, flags));
                    continue;
                }
                // 没闭合：当作除号继续
                out.push(Tok::Punct("/".into()));
                i += 1;
                continue;
            }
        }
        if c == '/' && i + 1 < chars.len() && chars[i + 1] == '/' {
            while i < chars.len() && chars[i] != '\n' {
                i += 1;
            }
            continue;
        }
        if c == '/' && i + 1 < chars.len() && chars[i + 1] == '*' {
            i += 2;
            while i + 1 < chars.len() && !(chars[i] == '*' && chars[i + 1] == '/') {
                i += 1;
            }
            i = (i + 2).min(chars.len());
            continue;
        }
        if c.is_ascii_digit() || (c == '.' && i + 1 < chars.len() && chars[i + 1].is_ascii_digit()) {
            let st = i;
            while i < chars.len() && (chars[i].is_ascii_digit() || chars[i] == '.') {
                i += 1;
            }
            if i < chars.len() && (chars[i] == 'e' || chars[i] == 'E') {
                i += 1;
                if i < chars.len() && (chars[i] == '+' || chars[i] == '-') {
                    i += 1;
                }
                while i < chars.len() && chars[i].is_ascii_digit() {
                    i += 1;
                }
            }
            let s: String = chars[st..i].iter().collect();
            out.push(Tok::Num(s.parse().map_err(|_| format!("非法数字 {s}"))?));
            continue;
        }
        if c == '"' || c == '\'' {
            let q = c;
            i += 1;
            let mut s = String::new();
            while i < chars.len() && chars[i] != q {
                if chars[i] == '\\' && i + 1 < chars.len() {
                    i += 1;
                    s.push(match chars[i] {
                        'n' => '\n',
                        't' => '\t',
                        'r' => '\r',
                        other => other,
                    });
                } else {
                    s.push(chars[i]);
                }
                i += 1;
            }
            i += 1;
            out.push(Tok::Str(s));
            continue;
        }
        if c.is_alphabetic() || c == '_' || c == '$' {
            let st = i;
            while i < chars.len() && (chars[i].is_alphanumeric() || chars[i] == '_' || chars[i] == '$')
            {
                i += 1;
            }
            let s: String = chars[st..i].iter().collect();
            if let Some(k) = KEYWORDS.iter().find(|k| **k == s) {
                out.push(Tok::Kw(k));
            } else {
                out.push(Tok::Ident(s));
            }
            continue;
        }
        // 多字符运算符优先
        let three: String = chars[i..(i + 3).min(chars.len())].iter().collect();
        if three == "===" || three == "!==" {
            out.push(Tok::Punct(three));
            i += 3;
            continue;
        }
        let two: String = chars[i..(i + 2).min(chars.len())].iter().collect();
        if [
            "==", "!=", "<=", ">=", "&&", "||", "++", "--", "+=", "-=", "*=", "/=", "%=", "=>",
            "?.",
        ]
        .contains(&two.as_str())
        {
            out.push(Tok::Punct(two));
            i += 2;
            continue;
        }
        out.push(Tok::Punct(c.to_string()));
        i += 1;
    }
    out.push(Tok::Eof);
    Ok(out)
}

// ------------------------------------------------------------------ 语法

#[derive(Debug, Clone)]
pub enum Stmt {
    Var(Vec<(String, Option<Expr>)>),
    FnDecl(String, Vec<String>, Vec<Stmt>),
    If(Expr, Box<Stmt>, Option<Box<Stmt>>),
    While(Expr, Box<Stmt>),
    For(Option<Box<Stmt>>, Option<Expr>, Option<Expr>, Box<Stmt>),
    /// `for (const a of x)` / `for (const k in o)`；`vars` 支持 `[k, v]` 两元解构
    ForIn(Vec<String>, Expr, Box<Stmt>, bool),
    Block(Vec<Stmt>),
    Return(Option<Expr>),
    Break,
    Continue,
    Expr(Expr),
    Empty,
    /// class 声明（也允许写成表达式，这里只做声明形式）
    Class(ClassDecl),
    /// try { } catch (e) { } finally { }
    Try(Box<Stmt>, Option<(String, Vec<Stmt>)>, Option<Box<Stmt>>),
    /// throw expr
    Throw(Expr),
}

#[derive(Debug, Clone)]
pub struct ClassDecl {
    pub name: String,
    pub parent: Option<String>,
    pub ctor_params: Vec<String>,
    pub ctor_body: Vec<Stmt>,
    pub methods: Vec<(String, Vec<String>, Vec<Stmt>)>,
    pub statics: Vec<(String, Vec<String>, Vec<Stmt>)>,
}

#[derive(Debug, Clone)]
pub enum Expr {
    Num(f64),
    Str(String),
    Bool(bool),
    Null,
    Undef,
    This,
    Ident(String),
    Array(Vec<Expr>),
    Object(Vec<(String, Expr)>),
    Unary(String, Box<Expr>),
    Binary(String, Box<Expr>, Box<Expr>),
    Logical(String, Box<Expr>, Box<Expr>),
    Assign(String, Box<Expr>, Box<Expr>),
    Call(Box<Expr>, Vec<Expr>),
    Member(Box<Expr>, Box<Expr>),
    Postfix(String, Box<Expr>),
    Ternary(Box<Expr>, Box<Expr>, Box<Expr>),
    FnExpr(Option<String>, Vec<String>, Vec<Stmt>),
    /// new Callee(args)
    New(Box<Expr>, Vec<Expr>),
    /// await expr
    Await(Box<Expr>),
    /// /pattern/flags 字面量
    Regex(String, String),
}

struct Parser {
    toks: Vec<Tok>,
    pos: usize,
}

impl Parser {
    fn peek(&self) -> &Tok {
        self.toks.get(self.pos).unwrap_or(&Tok::Eof)
    }
    fn at_punct(&self, p: &str) -> bool {
        matches!(self.peek(), Tok::Punct(s) if s == p)
    }
    fn at_kw(&self, k: &str) -> bool {
        matches!(self.peek(), Tok::Kw(s) if *s == k)
    }
    fn eat_punct(&mut self, p: &str) -> bool {
        if self.at_punct(p) {
            self.pos += 1;
            true
        } else {
            false
        }
    }
    fn eat_kw(&mut self, k: &str) -> bool {
        if self.at_kw(k) {
            self.pos += 1;
            true
        } else {
            false
        }
    }
    fn expect_punct(&mut self, p: &str) -> Result<(), String> {
        if self.eat_punct(p) {
            Ok(())
        } else {
            Err(format!("语法错误：期望 {p}，实际 {:?}", self.peek()))
        }
    }
    fn ident(&mut self) -> Result<String, String> {
        match self.peek().clone() {
            Tok::Ident(s) => {
                self.pos += 1;
                Ok(s)
            }
            Tok::Kw(k) => {
                self.pos += 1;
                Ok(k.to_string())
            }
            other => Err(format!("语法错误：期望标识符，实际 {other:?}")),
        }
    }

    fn program(&mut self) -> Result<Vec<Stmt>, String> {
        let mut out = Vec::new();
        while !matches!(self.peek(), Tok::Eof) {
            out.push(self.stmt()?);
        }
        Ok(out)
    }

    fn block(&mut self) -> Result<Vec<Stmt>, String> {
        self.expect_punct("{")?;
        let mut out = Vec::new();
        while !self.at_punct("}") {
            if matches!(self.peek(), Tok::Eof) {
                return Err("语法错误：大括号未闭合".into());
            }
            out.push(self.stmt()?);
        }
        self.pos += 1;
        Ok(out)
    }

    fn stmt(&mut self) -> Result<Stmt, String> {
        if self.eat_punct(";") {
            return Ok(Stmt::Empty);
        }
        if self.at_punct("{") {
            return Ok(Stmt::Block(self.block()?));
        }
        if self.eat_kw("var") || self.eat_kw("let") || self.eat_kw("const") {
            let mut list = Vec::new();
            loop {
                let name = self.ident()?;
                let init = if self.eat_punct("=") {
                    Some(self.expr()?)
                } else {
                    None
                };
                list.push((name, init));
                if !self.eat_punct(",") {
                    break;
                }
            }
            self.eat_punct(";");
            return Ok(Stmt::Var(list));
        }
        if self.eat_kw("function") {
            let name = self.ident()?;
            let params = self.params()?;
            let body = self.block()?;
            return Ok(Stmt::FnDecl(name, params, body));
        }
        if self.eat_kw("class") {
            let name = self.ident()?;
            let parent = if self.eat_kw("extends") {
                Some(self.ident()?)
            } else {
                None
            };
            self.expect_punct("{")?;
            let mut ctor_params: Vec<String> = Vec::new();
            let mut ctor_body: Vec<Stmt> = Vec::new();
            let mut methods: Vec<(String, Vec<String>, Vec<Stmt>)> = Vec::new();
            let mut statics: Vec<(String, Vec<String>, Vec<Stmt>)> = Vec::new();
            while !self.at_punct("}") {
                if matches!(self.peek(), Tok::Eof) {
                    return Err("语法错误：class 体未闭合".into());
                }
                let is_static = self.eat_kw("static");
                // getter / setter 前缀只会出现在方法名前，直接吞掉
                let _ = self.eat_kw("get");
                let _ = self.eat_kw("set");
                let mname = self.ident()?;
                let params = self.params()?;
                let body = self.block()?;
                if mname == "constructor" && !is_static {
                    ctor_params = params;
                    ctor_body = body;
                } else if is_static {
                    statics.push((mname, params, body));
                } else {
                    methods.push((mname, params, body));
                }
            }
            self.pos += 1;
            return Ok(Stmt::Class(ClassDecl {
                name,
                parent,
                ctor_params,
                ctor_body,
                methods,
                statics,
            }));
        }
        if self.eat_kw("try") {
            let body = Box::new(Stmt::Block(self.block()?));
            let handler = if self.eat_kw("catch") {
                let mut name = "e".to_string();
                if self.eat_punct("(") {
                    name = self.ident()?;
                    self.expect_punct(")")?;
                }
                Some((name, self.block()?))
            } else {
                None
            };
            let fin = if self.eat_kw("finally") {
                Some(Box::new(Stmt::Block(self.block()?)))
            } else {
                None
            };
            return Ok(Stmt::Try(body, handler, fin));
        }
        if self.eat_kw("throw") {
            let e = self.expr()?;
            self.eat_punct(";");
            return Ok(Stmt::Throw(e));
        }
        if self.eat_kw("async") {
            // async function：解释器全程同步，await 直接取已完成 Promise 的值，
            // 因此这里只吞掉标记，函数行为按普通函数执行
            if self.eat_kw("function") {
                let name = self.ident()?;
                let params = self.params()?;
                let body = self.block()?;
                return Ok(Stmt::FnDecl(name, params, body));
            }
        }
        if self.eat_kw("if") {
            self.expect_punct("(")?;
            let cond = self.expr()?;
            self.expect_punct(")")?;
            let then = Box::new(self.stmt()?);
            let els = if self.eat_kw("else") {
                Some(Box::new(self.stmt()?))
            } else {
                None
            };
            return Ok(Stmt::If(cond, then, els));
        }
        if self.eat_kw("while") {
            self.expect_punct("(")?;
            let cond = self.expr()?;
            self.expect_punct(")")?;
            let body = Box::new(self.stmt()?);
            return Ok(Stmt::While(cond, body));
        }
        if self.eat_kw("for") {
            self.expect_punct("(")?;
            // 先试 for ( [let|const|var] ident|[a,b] of|in expr )
            {
                let save = self.pos;
                if self.at_kw("let") || self.at_kw("const") || self.at_kw("var") {
                    self.pos += 1;
                }
                let mut vars: Vec<String> = Vec::new();
                let mut ok = false;
                if self.at_punct("[") {
                    self.pos += 1;
                    if let Tok::Ident(a) = self.peek().clone() {
                        self.pos += 1;
                        vars.push(a);
                        if self.eat_punct(",") {
                            if let Tok::Ident(b) = self.peek().clone() {
                                self.pos += 1;
                                vars.push(b);
                                ok = true;
                            }
                        }
                        if ok {
                            self.expect_punct("]")?;
                        }
                    }
                    if !ok {
                        self.pos = save;
                    }
                } else if let Tok::Ident(a) = self.peek().clone() {
                    self.pos += 1;
                    vars.push(a);
                    ok = true;
                }
                if ok {
                    let is_in = if self.eat_kw("of") {
                        Some(false)
                    } else if self.eat_kw("in") {
                        Some(true)
                    } else {
                        None
                    };
                    if let Some(is_in) = is_in {
                        let iter = self.expr()?;
                        self.expect_punct(")")?;
                        let body = Box::new(self.stmt()?);
                        return Ok(Stmt::ForIn(vars, iter, body, is_in));
                    }
                }
                self.pos = save;
            }
            let init = if self.at_punct(";") {
                self.pos += 1;
                None
            } else {
                Some(Box::new(self.stmt()?))
            };
            let cond = if self.at_punct(";") {
                None
            } else {
                Some(self.expr()?)
            };
            self.expect_punct(";")?;
            let step = if self.at_punct(")") {
                None
            } else {
                Some(self.expr()?)
            };
            self.expect_punct(")")?;
            let body = Box::new(self.stmt()?);
            return Ok(Stmt::For(init, cond, step, body));
        }
        if self.eat_kw("return") {
            if self.at_punct(";") || self.at_punct("}") {
                self.eat_punct(";");
                return Ok(Stmt::Return(None));
            }
            let e = self.expr()?;
            self.eat_punct(";");
            return Ok(Stmt::Return(Some(e)));
        }
        if self.eat_kw("break") {
            self.eat_punct(";");
            return Ok(Stmt::Break);
        }
        if self.eat_kw("continue") {
            self.eat_punct(";");
            return Ok(Stmt::Continue);
        }
        let e = self.expr()?;
        self.eat_punct(";");
        Ok(Stmt::Expr(e))
    }

    fn params(&mut self) -> Result<Vec<String>, String> {
        self.expect_punct("(")?;
        let mut ps = Vec::new();
        while !self.at_punct(")") {
            ps.push(self.ident()?);
            if !self.eat_punct(",") {
                break;
            }
        }
        self.expect_punct(")")?;
        Ok(ps)
    }

    fn expr(&mut self) -> Result<Expr, String> {
        self.assign_expr()
    }

    fn arrow_body(&mut self) -> Result<Vec<Stmt>, String> {
        if self.at_punct("{") {
            self.block()
        } else {
            let e = self.assign_expr()?;
            Ok(vec![Stmt::Return(Some(e))])
        }
    }

    /// `x => ...` 与 `(a, b) => ...`；不是箭头就回退
    fn try_arrow(&mut self) -> Option<Expr> {
        let save = self.pos;
        if let Tok::Ident(name) = self.peek().clone() {
            if matches!(self.toks.get(self.pos + 1), Some(Tok::Punct(p)) if p == "=>") {
                self.pos += 2;
                if let Ok(body) = self.arrow_body() {
                    return Some(Expr::FnExpr(None, vec![name], body));
                }
                self.pos = save;
                return None;
            }
        }
        if self.at_punct("(") {
            if let Ok(ps) = self.params() {
                if self.eat_punct("=>") {
                    if let Ok(body) = self.arrow_body() {
                        return Some(Expr::FnExpr(None, ps, body));
                    }
                }
            }
            self.pos = save;
        }
        None
    }

    fn assign_expr(&mut self) -> Result<Expr, String> {
        if let Some(e) = self.try_arrow() {
            return Ok(e);
        }
        let left = self.ternary()?;
        for op in ["=", "+=", "-=", "*=", "/=", "%="] {
            if self.at_punct(op) {
                self.pos += 1;
                let right = self.assign_expr()?;
                return Ok(Expr::Assign(op.to_string(), Box::new(left), Box::new(right)));
            }
        }
        Ok(left)
    }

    fn ternary(&mut self) -> Result<Expr, String> {
        let cond = self.binary(0)?;
        if self.eat_punct("?") {
            let a = self.assign_expr()?;
            self.expect_punct(":")?;
            let b = self.assign_expr()?;
            return Ok(Expr::Ternary(Box::new(cond), Box::new(a), Box::new(b)));
        }
        Ok(cond)
    }

    /// 优先级：|| < && < == != < < > <= >= < + - < * / %
    fn prec(op: &str) -> Option<u8> {
        Some(match op {
            "||" => 1,
            "&&" => 2,
            "==" | "!=" | "===" | "!==" | "instanceof" | "in" => 3,
            "<" | ">" | "<=" | ">=" => 4,
            "+" | "-" => 5,
            "*" | "/" | "%" => 6,
            _ => return None,
        })
    }

    fn binary(&mut self, min_prec: u8) -> Result<Expr, String> {
        let mut left = self.unary()?;
        loop {
            let op = match self.peek() {
                Tok::Punct(p) => p.clone(),
                // in / instanceof 是关键字形式的二元运算符
                Tok::Kw(k) if *k == "in" || *k == "instanceof" => k.to_string(),
                _ => break,
            };
            let Some(p) = Self::prec(&op) else { break };
            if p < min_prec {
                break;
            }
            self.pos += 1;
            let right = self.binary(p + 1)?;
            left = if op == "&&" || op == "||" {
                Expr::Logical(op, Box::new(left), Box::new(right))
            } else {
                Expr::Binary(op, Box::new(left), Box::new(right))
            };
        }
        Ok(left)
    }

    fn call_args(&mut self) -> Result<Vec<Expr>, String> {
        self.expect_punct("(")?;
        let mut args = Vec::new();
        while !self.at_punct(")") {
            args.push(self.assign_expr()?);
            if !self.eat_punct(",") {
                break;
            }
        }
        self.expect_punct(")")?;
        Ok(args)
    }

    fn unary(&mut self) -> Result<Expr, String> {
        if self.eat_kw("new") {
            let mut callee = self.primary()?;
            while self.eat_punct(".") {
                let n = self.ident()?;
                callee = Expr::Member(Box::new(callee), Box::new(Expr::Str(n)));
            }
            let args = if self.at_punct("(") {
                self.call_args()?
            } else {
                Vec::new()
            };
            return Ok(Expr::New(Box::new(callee), args));
        }
        if self.eat_kw("await") {
            let inner = self.unary()?;
            return Ok(Expr::Await(Box::new(inner)));
        }
        if self.eat_punct("!") {
            return Ok(Expr::Unary("!".into(), Box::new(self.unary()?)));
        }
        if self.eat_punct("-") {
            return Ok(Expr::Unary("-".into(), Box::new(self.unary()?)));
        }
        if self.eat_punct("+") {
            return Ok(Expr::Unary("+".into(), Box::new(self.unary()?)));
        }
        if self.eat_kw("typeof") {
            return Ok(Expr::Unary("typeof".into(), Box::new(self.unary()?)));
        }
        self.postfix()
    }

    fn postfix(&mut self) -> Result<Expr, String> {
        let mut e = self.call_expr()?;
        loop {
            if self.at_punct("++") || self.at_punct("--") {
                let op = if self.at_punct("++") { "++" } else { "--" };
                self.pos += 1;
                e = Expr::Postfix(op.into(), Box::new(e));
                continue;
            }
            break;
        }
        Ok(e)
    }

    fn call_expr(&mut self) -> Result<Expr, String> {
        let mut e = self.primary()?;
        loop {
            if self.eat_punct(".") {
                let name = self.ident()?;
                e = Expr::Member(Box::new(e), Box::new(Expr::Str(name)));
            } else if self.eat_punct("[") {
                let idx = self.expr()?;
                self.expect_punct("]")?;
                e = Expr::Member(Box::new(e), Box::new(idx));
            } else if self.eat_punct("(") {
                let mut args = Vec::new();
                while !self.at_punct(")") {
                    args.push(self.assign_expr()?);
                    if !self.eat_punct(",") {
                        break;
                    }
                }
                self.expect_punct(")")?;
                e = Expr::Call(Box::new(e), args);
            } else if self.at_punct("++") || self.at_punct("--") {
                let op = if self.at_punct("++") { "++" } else { "--" };
                self.pos += 1;
                e = Expr::Postfix(op.into(), Box::new(e));
            } else {
                break;
            }
        }
        Ok(e)
    }

    fn primary(&mut self) -> Result<Expr, String> {
        match self.peek().clone() {
            Tok::Num(n) => {
                self.pos += 1;
                Ok(Expr::Num(n))
            }
            Tok::Str(s) => {
                self.pos += 1;
                Ok(Expr::Str(s))
            }
            Tok::RegexLit(pat, flags) => {
                self.pos += 1;
                Ok(Expr::Regex(pat, flags))
            }
            Tok::Kw("true") => {
                self.pos += 1;
                Ok(Expr::Bool(true))
            }
            Tok::Kw("false") => {
                self.pos += 1;
                Ok(Expr::Bool(false))
            }
            Tok::Kw("null") => {
                self.pos += 1;
                Ok(Expr::Null)
            }
            Tok::Kw("undefined") => {
                self.pos += 1;
                Ok(Expr::Undef)
            }
            Tok::Kw("this") => {
                self.pos += 1;
                Ok(Expr::This)
            }
            Tok::Kw("super") => {
                self.pos += 1;
                Ok(Expr::Ident("super".into()))
            }
            Tok::Kw("function") => {
                self.pos += 1;
                let name = match self.peek().clone() {
                    Tok::Ident(s) => {
                        self.pos += 1;
                        Some(s)
                    }
                    _ => None,
                };
                let ps = self.params()?;
                let body = self.block()?;
                Ok(Expr::FnExpr(name, ps, body))
            }
            Tok::Punct(p) if p == "(" => {
                self.pos += 1;
                let e = self.expr()?;
                self.expect_punct(")")?;
                Ok(e)
            }
            Tok::Punct(p) if p == "[" => {
                self.pos += 1;
                let mut items = Vec::new();
                while !self.at_punct("]") {
                    items.push(self.assign_expr()?);
                    if !self.eat_punct(",") {
                        break;
                    }
                }
                self.expect_punct("]")?;
                Ok(Expr::Array(items))
            }
            Tok::Punct(p) if p == "{" => {
                self.pos += 1;
                let mut props = Vec::new();
                while !self.at_punct("}") {
                    let key = match self.peek().clone() {
                        Tok::Str(s) => {
                            self.pos += 1;
                            s
                        }
                        _ => self.ident()?,
                    };
                    self.expect_punct(":")?;
                    let v = self.assign_expr()?;
                    props.push((key, v));
                    if !self.eat_punct(",") {
                        break;
                    }
                }
                self.expect_punct("}")?;
                Ok(Expr::Object(props))
            }
            Tok::Ident(s) => {
                self.pos += 1;
                Ok(Expr::Ident(s))
            }
            other => Err(format!("语法错误：意外的记号 {other:?}")),
        }
    }
}

// --------------------------------------------------------------- 作用域

#[derive(Clone)]
pub struct Env(Rc<RefCell<EnvData>>);

pub struct EnvData {
    vars: HashMap<String, Value>,
    parent: Option<Env>,
}

impl Env {
    fn new(parent: Option<Env>) -> Env {
        Env(Rc::new(RefCell::new(EnvData { vars: HashMap::new(), parent })))
    }
    fn get(&self, name: &str) -> Option<Value> {
        let e = self.0.borrow();
        if let Some(v) = e.vars.get(name) {
            return Some(v.clone());
        }
        e.parent.as_ref().and_then(|p| p.get(name))
    }
    fn set(&self, name: &str, v: Value) {
        {
            let mut e = self.0.borrow_mut();
            if e.vars.contains_key(name) {
                e.vars.insert(name.to_string(), v);
                return;
            }
        }
        if let Some(p) = self.0.borrow().parent.clone() {
            if p.get(name).is_some() {
                p.set(name, v);
                return;
            }
        }
        self.0.borrow_mut().vars.insert(name.to_string(), v);
    }
    fn declare(&self, name: &str, v: Value) {
        self.0.borrow_mut().vars.insert(name.to_string(), v);
    }
}

// --------------------------------------------------------------- 宿主接口

/// 页面侧能力：引擎自己不懂 DOM，所有 DOM 读写都走这个 trait
pub trait JsHost {
    fn select(&mut self, selector: &str) -> Vec<usize>;
    fn get_attr(&self, node: usize, name: &str) -> Option<String>;
    fn set_attr(&mut self, node: usize, name: &str, value: &str);
    fn get_text(&self, node: usize) -> String;
    fn set_text(&mut self, node: usize, text: &str);
    fn set_html(&mut self, node: usize, html: &str);
    fn style_set(&mut self, node: usize, prop: &str, value: &str);
    fn style_get(&self, node: usize, prop: &str) -> String;
    fn tag(&self, node: usize) -> String;
    fn log(&mut self, msg: &str);
    fn fail(&mut self, msg: &str);
}

// --------------------------------------------------------------- 解释器

#[derive(Clone)]
pub struct Listener {
    pub node: usize,
    pub event: String,
    pub func: Rc<Func>,
    /// `addEventListener(type, fn, {capture:true})` 或第三参为 true
    pub capture: bool,
}

enum Flow {
    Normal,
    Break,
    Continue,
    Return(Value),
}

thread_local! {
    /// 脚本刚画完的 canvas 位图，供 `layout.rs` 当成图片贴进页面
    static CANVASES: RefCell<std::collections::HashMap<usize, (usize, usize, Vec<u8>)>> =
        RefCell::new(std::collections::HashMap::new());
}

pub fn canvas_snapshot(node: usize) -> Option<(usize, usize, Vec<u8>)> {
    CANVASES.with(|m| m.borrow().get(&node).cloned())
}

fn canvas_publish(node: usize, w: usize, h: usize, data: Vec<u8>) {
    CANVASES.with(|m| {
        m.borrow_mut().insert(node, (w, h, data));
    });
}

fn canvas_reset() {
    CANVASES.with(|m| m.borrow_mut().clear());
}

fn storage_path() -> std::path::PathBuf {
    let home = std::env::var("HOME").unwrap_or_else(|_| ".".to_string());
    std::path::PathBuf::from(home).join(".prism-storage.json")
}

fn load_storage() -> std::collections::HashMap<String, String> {
    let mut out = std::collections::HashMap::new();
    let Ok(text) = std::fs::read_to_string(storage_path()) else {
        return out;
    };
    let v = json_parse(&text);
    if let Value::Obj(o) = v {
        for (k, val) in o.borrow().props.iter() {
            out.insert(k.clone(), val.to_js_string());
        }
    }
    out
}

fn json_escape(s: &str) -> String {
    let mut out = String::with_capacity(s.len() + 2);
    for c in s.chars() {
        match c {
            '"' => out.push_str("\\\""),
            '\\' => out.push_str("\\\\"),
            '\n' => out.push_str("\\n"),
            '\r' => out.push_str("\\r"),
            '\t' => out.push_str("\\t"),
            c if (c as u32) < 0x20 => out.push_str(&format!("\\u{:04x}", c as u32)),
            c => out.push(c),
        }
    }
    out
}

fn save_storage(map: &std::collections::HashMap<String, String>) {
    let mut s = String::from("{");
    let mut first = true;
    let mut keys: Vec<&String> = map.keys().collect();
    keys.sort();
    for k in keys {
        if !first {
            s.push(',');
        }
        first = false;
        s.push('"');
        s.push_str(&json_escape(k));
        s.push_str("\":\"");
        s.push_str(&json_escape(&map[k]));
        s.push('"');
    }
    s.push('}');
    let _ = std::fs::write(storage_path(), s);
}

pub struct Interp<'h> {
    pub host: &'h mut dyn JsHost,
    pub listeners: Vec<Listener>,
    globals: Env,
    this_val: Option<Value>,
    ops: usize,
    /// 当前页面地址，fetch 的相对路径基于它
    pub base_url: Option<String>,
    pub logs: Vec<String>,
    pub errors: Vec<String>,
    /// `localStorage` 的内存镜像（构造时从 `~/.prism-storage.json` 读，写入时落盘）
    storage: std::collections::HashMap<String, String>,
    /// `requestAnimationFrame` 排的回调（脚本跑完后 flush 一次）
    raf: Vec<Value>,
    /// 本页的 canvas 上下文（节点 id → 位图）
    canvases: std::collections::HashMap<usize, Rc<RefCell<crate::canvas::Canvas>>>,
    /// 懒加载的字体集（canvas 的 fillText 用）
    fonts: Option<Rc<RefCell<crate::font::Fonts>>>,
    /// canvas 上下文 save/restore 的样式栈
    ctx_stack: std::collections::HashMap<usize, Vec<(String, String, String, String)>>,
    /// 微任务队列：`.then` 的回调不再同步执行，而是排到脚本/事件之后
    micro: Vec<(Value, Value, Value)>,
    /// Symbol 的唯一编号源
    sym_seq: u64,
}

impl<'h> Interp<'h> {
    pub fn new(host: &'h mut dyn JsHost) -> Self {
        let globals = Env::new(None);
        let mut it = Interp {
            host,
            listeners: Vec::new(),
            globals: globals.clone(),
            this_val: None,
            ops: 0,
            base_url: None,
            logs: Vec::new(),
            errors: Vec::new(),
            storage: load_storage(),
            raf: Vec::new(),
            canvases: std::collections::HashMap::new(),
            fonts: None,
            ctx_stack: std::collections::HashMap::new(),
            micro: Vec::new(),
            sym_seq: 0,
        };
        it.install_builtins();
        it
    }

    fn install_builtins(&mut self) {
        let doc = self.make_obj(ObjKind::Document);
        self.globals.declare("document", doc);
        let math = self.make_obj(ObjKind::Math);
        self.globals.declare("Math", math);
        // localStorage：内存镜像 + 落盘（key 顺序无关，值是字符串）
        let get_item = self.native("storage.getItem", 1);
        let set_item = self.native("storage.setItem", 2);
        let remove_item = self.native("storage.removeItem", 1);
        let clear_item = self.native("storage.clear", 0);
        let storage = self.make_obj_with(
            ObjKind::Plain,
            vec![
                ("getItem", get_item),
                ("setItem", set_item),
                ("removeItem", remove_item),
                ("clear", clear_item),
            ],
        );
        self.globals.declare("localStorage", storage);
        // requestAnimationFrame：脚本结束后统一 flush 一次（没有真 vsync，够用且诚实）
        let raf_fn = self.native("requestAnimationFrame", 1);
        self.globals.declare("requestAnimationFrame", raf_fn);
        let log_fn = self.native("console.log", 1);
        let console = self.make_obj_with(ObjKind::Plain, vec![("log", log_fn)]);
        self.globals.declare("console", console);
        let g = self.globals.clone();
        for (name, n) in [
            ("alert", "alert"),
            ("parseInt", "parseInt"),
            ("parseFloat", "parseFloat"),
            ("isNaN", "isNaN"),
            ("String", "String"),
            ("Number", "Number"),
        ] {
            let f = self.native(match n {
                "alert" => "alert",
                "parseInt" => "parseInt",
                "parseFloat" => "parseFloat",
                "isNaN" => "isNaN",
                "String" => "String",
                "Number" => "Number",
                _ => "alert",
            }, 1);
            g.declare(name, f);
        }
        // Promise.resolve / Promise.all
        let resolve = self.native("promise.resolve", 1);
        let all = self.native("promise.all", 1);
        let rej = self.native("promise.reject", 1);
        let promise = self.make_obj_with(
            ObjKind::Plain,
            vec![("resolve", resolve), ("all", all), ("reject", rej)],
        );
        self.globals.declare("Promise", promise);
        let fetch = self.native("fetch", 1);
        self.globals.declare("fetch", fetch);
        // Map / Set / Symbol
        let map_ctor = self.native("Map.ctor", 1);
        self.globals.declare("Map", map_ctor);
        let set_ctor = self.native("Set.ctor", 1);
        self.globals.declare("Set", set_ctor);
        // Proxy(target, handler)：支持 get / set 陷阱
        let proxy_ctor = self.native("Proxy.ctor", 2);
        self.globals.declare("Proxy", proxy_ctor);
        let sym_ctor = self.native("Symbol.ctor", 1);
        if let Value::Func(f) = &sym_ctor {
            let mut statics = HashMap::new();
            self.sym_seq += 1;
            let iter_sym = Value::Obj(Rc::new(RefCell::new(Obj {
                props: HashMap::new(),
                kind: ObjKind::Symbol("Symbol.iterator".into(), self.sym_seq),
            })));
            statics.insert("iterator".to_string(), iter_sym);
            self.sym_seq += 1;
            let to_str = Value::Obj(Rc::new(RefCell::new(Obj {
                props: HashMap::new(),
                kind: ObjKind::Symbol("Symbol.toStringTag".into(), self.sym_seq),
            })));
            statics.insert("toStringTag".to_string(), to_str);
            // Func 的 class 字段用来挂静态成员
            let f = Value::Func(Rc::new(Func {
                name: f.name.clone(),
                params: f.params.clone(),
                body: None,
                env: self.globals.clone(),
                native: Some("Symbol.ctor"),
                class: Some(ClassVal {
                    proto: Rc::new(RefCell::new(Obj { props: HashMap::new(), kind: ObjKind::Plain })),
                    statics,
                    parent: None,
                }),
                is_async: false,
            }));
            self.globals.declare("Symbol", f);
        } else {
            self.globals.declare("Symbol", sym_ctor);
        }
    }

    /// 排空微任务队列（`.then` 回调）。`src` 若是 Promise 就取它此刻的值，
    /// 这样链式 `.then(f).then(g)` 里 g 能拿到 f 的结果。
    pub fn drain_microtasks(&mut self) {
        let mut rounds = 0;
        while !self.micro.is_empty() && rounds < 256 {
            rounds += 1;
            let batch = std::mem::take(&mut self.micro);
            for (target, src, cb) in batch {
                let val = unwrap_promise(&src);
                let saved = self.this_val.take();
                let r = self.call_value(cb, vec![val]);
                self.this_val = saved;
                let out = match r {
                    Ok(v) => unwrap_promise(&v),
                    Err(e) => {
                        self.errors.push(e);
                        Value::Undef
                    }
                };
                if let Value::Obj(o) = &target {
                    o.borrow_mut().props.insert("__value".into(), out);
                }
            }
        }
    }

    /// 把值包成已完成的 Promise
    fn make_promise(&mut self, v: Value) -> Value {
        let then = self.native("promise.then", 1);
        let catch = self.native("promise.catch", 1);
        self.make_obj_with(
            ObjKind::Plain,
            vec![
                ("__promise", Value::Bool(true)),
                ("__value", v),
                ("then", then),
                ("catch", catch),
            ],
        )
    }

    fn make_obj(&mut self, kind: ObjKind) -> Value {
        Value::Obj(Rc::new(RefCell::new(Obj { props: HashMap::new(), kind })))
    }

    fn make_obj_with(&mut self, kind: ObjKind, props: Vec<(&str, Value)>) -> Value {
        let mut h = HashMap::new();
        for (k, v) in props {
            h.insert(k.to_string(), v);
        }
        Value::Obj(Rc::new(RefCell::new(Obj { props: h, kind })))
    }

    /// `<canvas>` 的 `getContext('2d')`：同一个节点只建一次上下文
    fn fonts(&mut self) -> Rc<RefCell<crate::font::Fonts>> {
        if self.fonts.is_none() {
            self.fonts = Some(Rc::new(RefCell::new(crate::font::Fonts::load_default())));
        }
        self.fonts.as_ref().unwrap().clone()
    }

    /// 从 ctx.font（如 "16px sans-serif"）里抠出像素字号
    fn canvas_font_size(&self) -> f32 {
        let s = self.this_prop("font").to_js_string();
        let digits: String = s
            .chars()
            .take_while(|c| c.is_ascii_digit() || *c == '.')
            .collect();
        digits.parse().unwrap_or(10.0)
    }

    fn canvas_ctx(&mut self, node: usize) -> Value {
        let rc = match self.canvases.get(&node) {
            Some(rc) => rc.clone(),
            None => {
                let w = self
                    .host
                    .get_attr(node, "width")
                    .and_then(|v| v.trim().parse::<usize>().ok())
                    .unwrap_or(300);
                let h = self
                    .host
                    .get_attr(node, "height")
                    .and_then(|v| v.trim().parse::<usize>().ok())
                    .unwrap_or(150);
                let rc = Rc::new(RefCell::new(crate::canvas::Canvas::new(w, h)));
                self.canvases.insert(node, rc.clone());
                rc
            }
        };
        let mut obj = Obj { props: HashMap::new(), kind: ObjKind::Canvas(node, rc) };
        obj.props.insert("fillStyle".to_string(), Value::str("#000000"));
        obj.props.insert("strokeStyle".to_string(), Value::str("#000000"));
        obj.props.insert("lineWidth".to_string(), Value::Num(1.0));
        obj.props.insert("font".to_string(), Value::str("10px sans-serif"));
        obj.props.insert("globalAlpha".to_string(), Value::Num(1.0));
        let methods: [(&str, &'static str, usize); 24] = [
            ("fillText", "canvas.fillText", 3),
            ("measureText", "canvas.measureText", 1),
            ("save", "canvas.save", 0),
            ("restore", "canvas.restore", 0),
            ("fillRect", "canvas.fillRect", 4),
            ("clearRect", "canvas.clearRect", 4),
            ("beginPath", "canvas.beginPath", 0),
            ("moveTo", "canvas.moveTo", 2),
            ("lineTo", "canvas.lineTo", 2),
            ("rect", "canvas.rect", 4),
            ("arc", "canvas.arc", 5),
            ("closePath", "canvas.closePath", 0),
            ("fill", "canvas.fill", 0),
            ("stroke", "canvas.stroke", 0),
            ("translate", "canvas.translate", 2),
            ("scale", "canvas.scale", 2),
            ("rotate", "canvas.rotate", 1),
            ("transform", "canvas.transform", 6),
            ("setTransform", "canvas.setTransform", 6),
            ("resetTransform", "canvas.resetTransform", 0),
            ("clip", "canvas.clip", 0),
            ("drawImage", "canvas.drawImage", 3),
            ("createLinearGradient", "canvas.createLinearGradient", 4),
            ("createRadialGradient", "canvas.createRadialGradient", 6),
        ];
        for (prop, native, arity) in methods {
            let f = self.native(native, arity);
            obj.props.insert(prop.to_string(), f);
        }
        Value::Obj(Rc::new(RefCell::new(obj)))
    }

    fn gradient_obj(&mut self, g: crate::canvas::Gradient) -> Value {
        let rc = Rc::new(RefCell::new(g));
        let mut obj = Obj { props: HashMap::new(), kind: ObjKind::Gradient(rc) };
        let f = self.native("gradient.addColorStop", 2);
        obj.props.insert("addColorStop".to_string(), f);
        Value::Obj(Rc::new(RefCell::new(obj)))
    }

    fn this_map(&self) -> Option<Rc<RefCell<MapStore>>> {
        if let Some(Value::Obj(o)) = &self.this_val {
            if let ObjKind::Map(m) = &o.borrow().kind {
                return Some(m.clone());
            }
        }
        None
    }

    fn this_set(&self) -> Option<Rc<RefCell<SetStore>>> {
        if let Some(Value::Obj(o)) = &self.this_val {
            if let ObjKind::Set(st) = &o.borrow().kind {
                return Some(st.clone());
            }
        }
        None
    }

    /// 当前 `this` 指向的 canvas 位图
    fn this_canvas(&self) -> Option<Rc<RefCell<crate::canvas::Canvas>>> {
        let Some(Value::Obj(o)) = &self.this_val else {
            return None;
        };
        let k = o.borrow().kind.clone();
        if let ObjKind::Canvas(_, c) = k {
            Some(c)
        } else {
            None
        }
    }

    fn this_prop(&self, key: &str) -> Value {
        let Some(Value::Obj(o)) = &self.this_val else {
            return Value::Undef;
        };
        let borrowed = o.borrow();
        borrowed.props.get(key).cloned().unwrap_or(Value::Undef)
    }

    fn native(&mut self, name: &'static str, arity: usize) -> Value {
        Value::Func(Rc::new(Func {
            name: name.to_string(),
            params: (0..arity).map(|i| format!("a{i}")).collect(),
            body: None,
            env: self.globals.clone(),
            native: Some(name),
            class: None,
            is_async: false,
        }))
    }

    // ------------------------------------------------------------ 运行

    pub fn run_script(&mut self, src: &str) {
        canvas_reset();
        let toks = match tokenize(src) {
            Ok(t) => t,
            Err(e) => {
                self.errors.push(e.clone());
                self.host.fail(&e);
                return;
            }
        };
        let mut p = Parser { toks, pos: 0 };
        let prog = match p.program() {
            Ok(p) => p,
            Err(e) => {
                self.errors.push(e.clone());
                self.host.fail(&e);
                return;
            }
        };
        let env = self.globals.clone();
        // 函数声明先整体提升，这样脚本里先调用后定义也能跑
        self.hoist(&prog, &env);
        match self.exec_block(&prog, &env) {
            Ok(_) => {}
            Err(e) => {
                self.errors.push(e.clone());
                self.host.fail(&e);
            }
        }
        // 微任务：脚本同步部分跑完，再按入队顺序执行 Promise 回调
        self.drain_microtasks();
        // rAF 队列：脚本主体跑完后按注册顺序执行一次（最多 8 个，防自递归）
        for f in std::mem::take(&mut self.raf).into_iter().take(8) {
            let _ = self.call_value(f, Vec::new());
        }
        // 把画好的 canvas 交给布局层（节点 id 不变，渲染时当图片贴）
        for (node, rc) in &self.canvases {
            let c = rc.borrow();
            canvas_publish(*node, c.w, c.h, c.data.clone());
        }
    }

    /// 文件后端：`~/.prism-storage.json`（不是真正的 Web Storage 隔离域，够用）
    pub fn storage_snapshot(&self) -> &std::collections::HashMap<String, String> {
        &self.storage
    }

    fn hoist(&mut self, prog: &[Stmt], env: &Env) {
        for s in prog {
            if let Stmt::FnDecl(name, params, body) = s {
                let f = Rc::new(Func {
                    name: name.clone(),
                    params: params.clone(),
                    body: Some(body.clone()),
                    env: env.clone(),
                    native: None,
                    class: None,
                    is_async: false,
                });
                env.declare(name, Value::Func(f));
            }
            if let Stmt::Block(inner) = s {
                self.hoist(inner, env);
            }
        }
    }

    fn exec_block(&mut self, stmts: &[Stmt], env: &Env) -> Result<Flow, String> {
        for s in stmts {
            match self.exec(s, env)? {
                Flow::Normal => {}
                other => return Ok(other),
            }
        }
        Ok(Flow::Normal)
    }

    fn exec(&mut self, s: &Stmt, env: &Env) -> Result<Flow, String> {
        self.ops += 1;
        if self.ops > 20_000_000 {
            return Err("脚本执行步数超限（疑似死循环）".into());
        }
        match s {
            Stmt::Var(list) => {
                for (name, init) in list {
                    let v = match init {
                        Some(e) => self.eval(e, env)?,
                        None => Value::Undef,
                    };
                    env.declare(name, v);
                }
                Ok(Flow::Normal)
            }
            Stmt::FnDecl(..) => Ok(Flow::Normal), // 已提升
            Stmt::Class(decl) => {
                let parent = match decl.parent.as_ref().and_then(|p| env.get(p)) {
                    Some(v @ Value::Func(_)) => Some(v),
                    _ => None,
                };
                let menv = Env::new(Some(env.clone()));
                if let Some(p) = &parent {
                    menv.declare("super", p.clone());
                }
                let mut proto_props: HashMap<String, Value> = HashMap::new();
                for (name, params, body) in &decl.methods {
                    let f = Rc::new(Func {
                        name: name.clone(),
                        params: params.clone(),
                        body: Some(body.clone()),
                        env: menv.clone(),
                        native: None,
                        class: None,
                        is_async: false,
                    });
                    proto_props.insert(name.clone(), Value::Func(f));
                }
                let proto = Rc::new(RefCell::new(Obj {
                    props: proto_props,
                    kind: ObjKind::Plain,
                }));
                if let Some(Value::Func(pf)) = &parent {
                    if let Some(pc) = &pf.class {
                        proto
                            .borrow_mut()
                            .props
                            .insert("__proto__".into(), Value::Obj(pc.proto.clone()));
                    }
                }
                let mut statics: HashMap<String, Value> = HashMap::new();
                for (name, params, body) in &decl.statics {
                    let f = Rc::new(Func {
                        name: name.clone(),
                        params: params.clone(),
                        body: Some(body.clone()),
                        env: menv.clone(),
                        native: None,
                        class: None,
                        is_async: false,
                    });
                    statics.insert(name.clone(), Value::Func(f));
                }
                let ctor = Value::Func(Rc::new(Func {
                    name: decl.name.clone(),
                    params: decl.ctor_params.clone(),
                    body: if decl.ctor_body.is_empty() {
                        None
                    } else {
                        Some(decl.ctor_body.clone())
                    },
                    env: menv.clone(),
                    native: None,
                    class: Some(ClassVal {
                        proto,
                        statics,
                        parent,
                    }),
                    is_async: false,
                }));
                env.declare(&decl.name, ctor);
                Ok(Flow::Normal)
            }
            Stmt::Try(body, handler, fin) => {
                let r = self.exec(body, env);
                match r {
                    Ok(fl) => {
                        if let Some(f) = fin {
                            self.exec(f, env)?;
                        }
                        Ok(fl)
                    }
                    Err(msg) => {
                        let handled = if let Some((name, stmts)) = handler {
                            let e2 = Env::new(Some(env.clone()));
                            e2.declare(name, Value::str(msg.clone()));
                            Some(self.exec_block(stmts, &e2)?)
                        } else {
                            None
                        };
                        if let Some(f) = fin {
                            self.exec(f, env)?;
                        }
                        match handled {
                            Some(fl) => Ok(fl),
                            None => Err(msg),
                        }
                    }
                }
            }
            Stmt::Throw(e) => Err(self.eval(e, env)?.to_js_string()),
            Stmt::If(c, t, e) => {
                if self.eval(c, env)?.truthy() {
                    self.exec(t, env)
                } else if let Some(e) = e {
                    self.exec(e, env)
                } else {
                    Ok(Flow::Normal)
                }
            }
            Stmt::While(c, body) => {
                loop {
                    if !self.eval(c, env)?.truthy() {
                        break;
                    }
                    match self.exec(body, env)? {
                        Flow::Break => break,
                        Flow::Return(v) => return Ok(Flow::Return(v)),
                        _ => {}
                    }
                }
                Ok(Flow::Normal)
            }
            Stmt::For(init, cond, step, body) => {
                let inner = Env::new(Some(env.clone()));
                if let Some(i) = init {
                    self.exec(i, &inner)?;
                }
                loop {
                    if let Some(c) = cond {
                        if !self.eval(c, &inner)?.truthy() {
                            break;
                        }
                    }
                    match self.exec(body, &inner)? {
                        Flow::Break => break,
                        Flow::Return(v) => return Ok(Flow::Return(v)),
                        _ => {}
                    }
                    if let Some(st) = step {
                        self.eval(st, &inner)?;
                    }
                }
                Ok(Flow::Normal)
            }
            Stmt::ForIn(vars, iter, body, is_in) => {
                let coll = self.eval(iter, env)?;
                let items = if *is_in { keys_of(&coll) } else { iterate(&coll) };
                for item in items {
                    let inner = Env::new(Some(env.clone()));
                    if vars.len() == 1 {
                        inner.declare(&vars[0], item);
                    } else {
                        let (a, b) = split_pair(&item);
                        inner.declare(&vars[0], a);
                        inner.declare(&vars[1], b);
                    }
                    match self.exec(body, &inner)? {
                        Flow::Break => break,
                        Flow::Return(v) => return Ok(Flow::Return(v)),
                        _ => {}
                    }
                }
                Ok(Flow::Normal)
            }
            Stmt::Block(b) => {
                let inner = Env::new(Some(env.clone()));
                self.hoist(b, &inner);
                self.exec_block(b, &inner)
            }
            Stmt::Return(e) => {
                let v = match e {
                    Some(e) => self.eval(e, env)?,
                    None => Value::Undef,
                };
                Ok(Flow::Return(v))
            }
            Stmt::Break => Ok(Flow::Break),
            Stmt::Continue => Ok(Flow::Continue),
            Stmt::Expr(e) => {
                self.eval(e, env)?;
                Ok(Flow::Normal)
            }
            Stmt::Empty => Ok(Flow::Normal),
        }
    }

    fn eval(&mut self, e: &Expr, env: &Env) -> Result<Value, String> {
        self.ops += 1;
        if self.ops > 20_000_000 {
            return Err("脚本执行步数超限（疑似死循环）".into());
        }
        Ok(match e {
            Expr::Num(n) => Value::Num(*n),
            Expr::Str(s) => Value::str(s.clone()),
            Expr::Bool(b) => Value::Bool(*b),
            Expr::Null => Value::Null,
            Expr::Undef => Value::Undef,
            Expr::This => self.this_val.clone().unwrap_or(Value::Undef),
            Expr::Ident(n) => env.get(n).unwrap_or_else(|| {
                // 未知标识符统一当 undefined，页面脚本常写 window.xxx
                Value::Undef
            }),
            Expr::Array(items) => {
                let mut h = HashMap::new();
                for (i, it) in items.iter().enumerate() {
                    let v = self.eval(it, env)?;
                    h.insert(i.to_string(), v);
                }
                h.insert("length".into(), Value::Num(items.len() as f64));
                Value::Obj(Rc::new(RefCell::new(Obj { props: h, kind: ObjKind::Arr })))
            }
            Expr::Object(props) => {
                let mut h = HashMap::new();
                for (k, v) in props {
                    let val = self.eval(v, env)?;
                    h.insert(k.clone(), val);
                }
                Value::Obj(Rc::new(RefCell::new(Obj { props: h, kind: ObjKind::Plain })))
            }
            Expr::FnExpr(name, params, body) => Value::Func(Rc::new(Func {
                name: name.clone().unwrap_or_else(|| "anonymous".into()),
                params: params.clone(),
                body: Some(body.clone()),
                env: env.clone(),
                native: None,
                class: None,
                is_async: false,
            })),
            Expr::Unary(op, inner) => {
                let v = self.eval(inner, env)?;
                match op.as_str() {
                    "!" => Value::Bool(!v.truthy()),
                    "-" => Value::Num(-v.to_num()),
                    "+" => Value::Num(v.to_num()),
                    "typeof" => Value::str(match &v {
                        Value::Undef => "undefined",
                        Value::Bool(_) => "boolean",
                        Value::Num(_) => "number",
                        Value::Str(_) => "string",
                        Value::Func(_) => "function",
                        _ => "object",
                    }),
                    _ => Value::Undef,
                }
            }
            Expr::Logical(op, a, b) => {
                let av = self.eval(a, env)?;
                if op == "&&" {
                    if !av.truthy() {
                        av
                    } else {
                        self.eval(b, env)?
                    }
                } else if av.truthy() {
                    av
                } else {
                    self.eval(b, env)?
                }
            }
            Expr::Binary(op, a, b) => {
                let av = self.eval(a, env)?;
                let bv = self.eval(b, env)?;
                self.binop(op, av, bv)
            }
            Expr::Assign(op, target, value) => {
                let v = self.eval(value, env)?;
                let newv = if op == "=" {
                    v
                } else {
                    let cur = self.eval(target, env)?;
                    let sym = &op[..op.len() - 1];
                    self.binop(sym, cur, v)
                };
                self.assign(target, newv.clone(), env)?;
                newv
            }
            Expr::Postfix(op, target) => {
                let cur = self.eval(target, env)?.to_num();
                let nv = if op == "++" { cur + 1.0 } else { cur - 1.0 };
                self.assign(target, Value::Num(nv), env)?;
                Value::Num(cur)
            }
            Expr::Member(obj, key) => {
                let o = self.eval(obj, env)?;
                let k = self.eval(key, env)?;
                self.get_prop(&o, &k.to_js_string())
            }
            Expr::Call(callee, args) => {
                // this 绑定：obj.method(...) 时 this 指向 obj
                let (func, this) = match &**callee {
                    Expr::Member(o, k) => {
                        let ov = self.eval(o, env)?;
                        let kv = self.eval(k, env)?;
                        let f = self.get_prop(&ov, &kv.to_js_string());
                        (f, Some(ov))
                    }
                    // super(...) 调父类构造器：this 仍是当前实例
                    Expr::Ident(n) if n == "super" => {
                        (self.eval(callee, env)?, self.this_val.clone())
                    }
                    _ => (self.eval(callee, env)?, None),
                };
                let mut av = Vec::with_capacity(args.len());
                for a in args {
                    av.push(self.eval(a, env)?);
                }
                let saved = self.this_val.take();
                self.this_val = this;
                let r = self.call_value(func, av)?;
                self.this_val = saved;
                r
            }
            Expr::New(callee, args) => {
                let f = self.eval(callee, env)?;
                let mut av = Vec::with_capacity(args.len());
                for a in args {
                    av.push(self.eval(a, env)?);
                }
                self.construct(f, av)?
            }
            Expr::Await(inner) => {
                let v = self.eval(inner, env)?;
                // await 会让出控制权：先把已排队的微任务跑完，再取 Promise 的值
                if matches!(&v, Value::Obj(o) if matches!(o.borrow().kind, ObjKind::Plain)) {
                    self.drain_microtasks();
                }
                unwrap_promise(&v)
            }
            Expr::Regex(pat, flags) => {
                let mut h = HashMap::new();
                h.insert("source".into(), Value::str(pat.clone()));
                h.insert("flags".into(), Value::str(flags.clone()));
                Value::Obj(Rc::new(RefCell::new(Obj {
                    props: h,
                    kind: ObjKind::Regex(pat.clone(), flags.clone()),
                })))
            }
            Expr::Ternary(c, a, b) => {
                if self.eval(c, env)?.truthy() {
                    self.eval(a, env)?
                } else {
                    self.eval(b, env)?
                }
            }
        })
    }

    fn binop(&mut self, op: &str, a: Value, b: Value) -> Value {
        if op == "in" {
            let hit = match (&a, &b) {
                (Value::Str(k), Value::Obj(rc)) => rc.borrow().props.contains_key(&**k),
                _ => false,
            };
            return Value::Bool(hit);
        }
        if op == "instanceof" {
            let hit = match (&a, &b) {
                (Value::Obj(rc), Value::Func(f)) => match &f.class {
                    Some(cv) => {
                        let mut cur = Some(rc.clone());
                        let mut found = false;
                        for _ in 0..64 {
                            match cur {
                                Some(o) => {
                                    if Rc::ptr_eq(&o, &cv.proto) {
                                        found = true;
                                        break;
                                    }
                                    let next = o.borrow().props.get("__proto__").cloned();
                                    cur = match next {
                                        Some(Value::Obj(n)) => Some(n),
                                        _ => None,
                                    };
                                }
                                None => break,
                            }
                        }
                        found
                    }
                    None => false,
                },
                _ => false,
            };
            return Value::Bool(hit);
        }
        match op {
            "+" => {
                if matches!(a, Value::Str(_)) || matches!(b, Value::Str(_)) {
                    Value::str(format!("{}{}", a.to_js_string(), b.to_js_string()))
                } else {
                    Value::Num(a.to_num() + b.to_num())
                }
            }
            "-" => Value::Num(a.to_num() - b.to_num()),
            "*" => Value::Num(a.to_num() * b.to_num()),
            "/" => Value::Num(a.to_num() / b.to_num()),
            "%" => Value::Num(a.to_num() % b.to_num()),
            "==" | "===" => {
                let eq = match (&a, &b) {
                    (Value::Str(x), Value::Str(y)) => x == y,
                    (Value::Num(x), Value::Num(y)) => x == y,
                    (Value::Bool(x), Value::Bool(y)) => x == y,
                    (Value::Null, Value::Null) | (Value::Undef, Value::Undef) => true,
                    (Value::Undef, Value::Null) | (Value::Null, Value::Undef) => op == "==",
                    (Value::Obj(x), Value::Obj(y)) => Rc::ptr_eq(x, y),
                    (Value::Func(x), Value::Func(y)) => Rc::ptr_eq(x, y),
                    _ => {
                        if op == "==" {
                            a.to_js_string() == b.to_js_string()
                        } else {
                            false
                        }
                    }
                };
                Value::Bool(eq)
            }
            "!=" | "!==" => {
                let v = self.binop(if op == "!=" { "==" } else { "===" }, a, b);
                Value::Bool(!v.truthy())
            }
            "<" => Value::Bool(a.to_num() < b.to_num()),
            ">" => Value::Bool(a.to_num() > b.to_num()),
            "<=" => Value::Bool(a.to_num() <= b.to_num()),
            ">=" => Value::Bool(a.to_num() >= b.to_num()),
            _ => Value::Undef,
        }
    }

    fn assign(&mut self, target: &Expr, v: Value, env: &Env) -> Result<(), String> {
        match target {
            Expr::Ident(name) => {
                if env.get(name).is_some() {
                    env.set(name, v);
                } else {
                    self.globals.set(name, v);
                }
                Ok(())
            }
            Expr::Member(o, k) => {
                let ov = self.eval(o, env)?;
                let kv = self.eval(k, env)?;
                self.set_prop(&ov, &kv.to_js_string(), v);
                Ok(())
            }
            other => Err(format!("不能赋值的左值：{other:?}")),
        }
    }

    // ------------------------------------------------------- 属性读写

    fn get_prop(&mut self, o: &Value, key: &str) -> Value {
        match o {
            Value::Obj(rc) => {
                let kind = rc.borrow().kind.clone();
                match kind {
                    ObjKind::Element(id) => match key {
                        "getContext" if self.host.tag(id) == "canvas" => self.native("canvas.getContext", 1),
                        "style" => self.make_obj(ObjKind::Style(id)),
                        "classList" => self.make_obj(ObjKind::Classes(id)),
                        "textContent" | "innerText" => Value::str(self.host.get_text(id)),
                        "innerHTML" => Value::str(self.host.get_text(id)),
                        "tagName" => Value::str(self.host.tag(id).to_uppercase()),
                        "id" => Value::str(self.host.get_attr(id, "id").unwrap_or_default()),
                        "dataset" => self.make_obj(ObjKind::Plain),
                        "addEventListener" => self.native("element.addEventListener", 2),
                        "getAttribute" => self.native("element.getAttribute", 1),
                        "setAttribute" => self.native("element.setAttribute", 2),
                        "appendChild" | "append" => self.native("element.append", 1),
                        "remove" => self.native("element.remove", 0),
                        "querySelector" => self.native("document.querySelector", 1),
                        "querySelectorAll" => self.native("document.querySelectorAll", 1),
                        "children" | "firstChild" => Value::Undef,
                        _ => {
                            let p = rc.borrow().props.get(key).cloned();
                            p.unwrap_or(Value::Undef)
                        }
                    },
                    ObjKind::Style(id) => match key {
                        "setProperty" => self.native("style.setProperty", 2),
                        "removeProperty" => self.native("style.removeProperty", 1),
                        _ => Value::str(self.host.style_get(id, &camel_to_kebab(key))),
                    },
                    ObjKind::Classes(id) => match key {
                        "add" => self.native("classList.add", 1),
                        "remove" => self.native("classList.remove", 1),
                        "toggle" => self.native("classList.toggle", 2),
                        "contains" => self.native("classList.contains", 1),
                        _ => Value::Undef,
                    },
                    ObjKind::Math => {
                        let math = Rc::new(RefCell::new(Obj { props: HashMap::new(), kind: ObjKind::Math }));
                        let _ = math;
                        let id = match key {
                            "floor" => "Math.floor",
                            "ceil" => "Math.ceil",
                            "round" => "Math.round",
                            "abs" => "Math.abs",
                            "max" => "Math.max",
                            "min" => "Math.min",
                            "sqrt" => "Math.sqrt",
                            "pow" => "Math.pow",
                            "random" => "Math.random",
                            _ => return Value::Undef,
                        };
                        self.native(id, 1)
                    }
                    ObjKind::Document => match key {
                        "querySelector" => self.native("document.querySelector", 1),
                        "querySelectorAll" => self.native("document.querySelectorAll", 1),
                        "getElementById" => self.native("document.getElementById", 1),
                        "getElementsByTagName" | "getElementsByClassName" => {
                            self.native("document.querySelectorAll", 1)
                        }
                        "addEventListener" => self.native("document.addEventListener", 2),
                        "body" => Value::Obj(Rc::new(RefCell::new(Obj {
                            props: HashMap::new(),
                            kind: ObjKind::Element(usize::MAX),
                        }))),
                        _ => Value::Undef,
                    },
                    ObjKind::Arr => {
                        if key == "length" {
                            let n = rc.borrow().props.get("length").cloned().unwrap_or(Value::Num(0.0));
                            return n;
                        }
                        if key == "push" {
                            return self.native("array.push", 1);
                        }
                        if key == "join" {
                            return self.native("array.join", 1);
                        }
                        if let Ok(i) = key.parse::<usize>() {
                            let v = rc.borrow().props.get(&i.to_string()).cloned();
                            return v.unwrap_or(Value::Undef);
                        }
                        // 其它键（比如正则结果的 index / input）走普通属性
                        rc.borrow().props.get(key).cloned().unwrap_or(Value::Undef)
                    }
                    ObjKind::Map(ref store) => match key {
                        "size" => Value::Num(store.borrow().items.len() as f64),
                        "set" => self.native("map.set", 2),
                        "get" => self.native("map.get", 1),
                        "has" => self.native("map.has", 1),
                        "delete" => self.native("map.delete", 1),
                        "clear" => self.native("map.clear", 0),
                        "forEach" => self.native("map.forEach", 1),
                        "keys" => self.native("map.keys", 0),
                        "values" => self.native("map.values", 0),
                        "entries" => self.native("map.entries", 0),
                        _ => Value::Undef,
                    },
                    ObjKind::Set(ref store) => match key {
                        "size" => Value::Num(store.borrow().items.len() as f64),
                        "add" => self.native("set.add", 1),
                        "has" => self.native("set.has", 1),
                        "delete" => self.native("set.delete", 1),
                        "clear" => self.native("set.clear", 0),
                        "forEach" => self.native("set.forEach", 1),
                        "keys" | "values" => self.native("set.values", 0),
                        "entries" => self.native("set.entries", 0),
                        _ => Value::Undef,
                    },
                    ObjKind::Proxy(ref target, ref handler) => {
                        // handler.get(target, key, receiver) 存在就调用，否则透传目标对象
                        if let Value::Obj(h) = handler {
                            let trap = h.borrow().props.get("get").cloned();
                            if let Some(f) = trap {
                                if matches!(f, Value::Func(_)) {
                                    let saved = self.this_val.take();
                                    self.this_val = Some(handler.clone());
                                    let r = self.call_value(
                                        f,
                                        vec![
                                            target.clone(),
                                            Value::str(key.to_string()),
                                            o.clone(),
                                        ],
                                    );
                                    self.this_val = saved;
                                    if let Ok(v) = r {
                                        return v;
                                    }
                                }
                            }
                        }
                        return self.get_prop(target, key);
                    }
                    ObjKind::Symbol(_, _) => match key {
                        "description" => Value::str(match &rc.borrow().kind {
                            ObjKind::Symbol(d, _) => d.clone(),
                            _ => String::new(),
                        }),
                        "toString" => self.native("symbol.toString", 0),
                        _ => Value::Undef,
                    },
                    ObjKind::Regex(pat, fl) => match key {
                        "test" => self.native("regex.test", 1),
                        "exec" => self.native("regex.exec", 1),
                        "source" => Value::str(pat),
                        "flags" => Value::str(fl),
                        _ => Value::Undef,
                    },
                    _ => {
                        // 顺着 __proto__ 链找属性（class 实例的方法都挂在原型上）
                        let mut cur = rc.clone();
                        for _ in 0..32 {
                            let (val, next) = {
                                let b = cur.borrow();
                                (
                                    b.props.get(key).cloned(),
                                    b.props.get("__proto__").cloned(),
                                )
                            };
                            if let Some(v) = val {
                                return v;
                            }
                            match next {
                                Some(Value::Obj(n)) => cur = n,
                                _ => return Value::Undef,
                            }
                        }
                        Value::Undef
                    }
                }
            }
            Value::Func(fun) => match key {
                _ if fun
                    .class
                    .as_ref()
                    .map(|c| c.statics.contains_key(key))
                    .unwrap_or(false) =>
                {
                    fun.class
                        .as_ref()
                        .and_then(|c| c.statics.get(key).cloned())
                        .unwrap_or(Value::Undef)
                }
                "prototype" => fun
                    .class
                    .as_ref()
                    .map(|c| Value::Obj(c.proto.clone()))
                    .unwrap_or(Value::Undef),
                "name" => Value::str(fun.name.clone()),
                "call" => self.native("func.call", 1),
                "apply" => self.native("func.apply", 2),
                _ => {
                    if let Some(c) = &fun.class {
                        if let Some(v) = c.statics.get(key) {
                            return v.clone();
                        }
                    }
                    Value::Undef
                }
            },
            Value::Str(s) => match key {
                "length" => Value::Num(s.chars().count() as f64),
                "toUpperCase" => self.native("string.toUpperCase", 0),
                "toLowerCase" => self.native("string.toLowerCase", 0),
                "trim" => self.native("string.trim", 0),
                "indexOf" => self.native("string.indexOf", 1),
                "slice" => self.native("string.slice", 2),
                "split" => self.native("string.split", 1),
                "replace" => self.native("string.replace", 2),
                "match" => self.native("string.match", 1),
                "search" => self.native("string.search", 1),
                "replaceAll" => self.native("string.replaceAll", 2),
                "includes" => self.native("string.includes", 1),
                "startsWith" => self.native("string.startsWith", 1),
                "endsWith" => self.native("string.endsWith", 1),
                "repeat" => self.native("string.repeat", 1),
                "padStart" => self.native("string.padStart", 2),
                "charAt" => self.native("string.charAt", 1),
                _ => Value::Undef,
            },
            Value::Num(_) => match key {
                "toFixed" => self.native("number.toFixed", 1),
                _ => Value::Undef,
            },
            _ => Value::Undef,
        }
    }

    fn set_prop(&mut self, o: &Value, key: &str, v: Value) {
        if let Value::Obj(rc) = o {
            let kind = rc.borrow().kind.clone();
            match kind {
                ObjKind::Proxy(ref target, ref handler) => {
                    // handler.set(target, key, value, receiver) 存在就调用并返回
                    if let Value::Obj(h) = handler {
                        let trap = h.borrow().props.get("set").cloned();
                        if let Some(f) = trap {
                            if matches!(f, Value::Func(_)) {
                                let saved = self.this_val.take();
                                self.this_val = Some(handler.clone());
                                let _ = self.call_value(
                                    f,
                                    vec![
                                        target.clone(),
                                        Value::str(key.to_string()),
                                        v.clone(),
                                        o.clone(),
                                    ],
                                );
                                self.this_val = saved;
                                return;
                            }
                        }
                    }
                    self.set_prop(target, key, v);
                    return;
                }
                ObjKind::Element(id) => match key {
                    "textContent" | "innerText" => self.host.set_text(id, &v.to_js_string()),
                    "innerHTML" => self.host.set_html(id, &v.to_js_string()),
                    "id" => self.host.set_attr(id, "id", &v.to_js_string()),
                    "className" => self.host.set_attr(id, "class", &v.to_js_string()),
                    _ => {
                        rc.borrow_mut().props.insert(key.to_string(), v);
                    }
                },
                ObjKind::Style(id) => {
                    let prop = camel_to_kebab(key);
                    let val = v.to_js_string();
                    self.host.style_set(id, &prop, &val);
                }
                ObjKind::Arr => {
                    if key == "length" {
                        let n = v.to_num().max(0.0) as usize;
                        let mut ob = rc.borrow_mut();
                        for i in n..4096 {
                            ob.props.remove(&i.to_string());
                        }
                        ob.props.insert("length".into(), Value::Num(n as f64));
                        return;
                    }
                    if let Ok(i) = key.parse::<usize>() {
                        let mut ob = rc.borrow_mut();
                        ob.props.insert(i.to_string(), v);
                        let len = ob
                            .props
                            .get("length")
                            .map(|x| x.to_num() as usize)
                            .unwrap_or(0);
                        if i >= len {
                            ob.props.insert("length".into(), Value::Num((i + 1) as f64));
                        }
                        return;
                    }
                    rc.borrow_mut().props.insert(key.to_string(), v);
                }
                _ => {
                    rc.borrow_mut().props.insert(key.to_string(), v);
                }
            }
        }
    }

    // ----------------------------------------------------------- 函数调用

    fn call_value(&mut self, f: Value, args: Vec<Value>) -> Result<Value, String> {
        let Value::Func(fun) = f else {
            return Err(format!("{} 不是函数", f.to_js_string()));
        };
        if let Some(name) = fun.native {
            return self.call_native(name, args);
        }
        let env = Env::new(Some(fun.env.clone()));
        for (i, p) in fun.params.iter().enumerate() {
            env.declare(p, args.get(i).cloned().unwrap_or(Value::Undef));
        }
        let body = fun.body.clone().unwrap_or_default();
        self.hoist(&body, &env);
        match self.exec_block(&body, &env)? {
            Flow::Return(v) => Ok(v),
            _ => Ok(Value::Undef),
        }
    }

    /// `new F(...)`：建实例、把原型挂上、以实例为 this 执行构造函数
    fn construct(&mut self, f: Value, args: Vec<Value>) -> Result<Value, String> {
        let Value::Func(fun) = f else {
            return Err(format!("{} 不是一个构造器", f.to_js_string()));
        };
        if let Some(name) = fun.native {
            return self.call_native(name, args);
        }
        let inst = Rc::new(RefCell::new(Obj {
            props: HashMap::new(),
            kind: ObjKind::Plain,
        }));
        if let Some(cv) = &fun.class {
            inst.borrow_mut()
                .props
                .insert("__proto__".into(), Value::Obj(cv.proto.clone()));
        }
        let env = Env::new(Some(fun.env.clone()));
        for (i, p) in fun.params.iter().enumerate() {
            env.declare(p, args.get(i).cloned().unwrap_or(Value::Undef));
        }
        let body = fun.body.clone().unwrap_or_default();
        self.hoist(&body, &env);
        let saved = self.this_val.take();
        self.this_val = Some(Value::Obj(inst.clone()));
        let r = self.exec_block(&body, &env);
        self.this_val = saved;
        if let Ok(Flow::Return(v @ (Value::Obj(_) | Value::Func(_)))) = &r {
            return Ok(v.clone());
        }
        r?;
        Ok(Value::Obj(inst))
    }

    fn arg(args: &[Value], i: usize) -> Value {
        args.get(i).cloned().unwrap_or(Value::Undef)
    }

    fn this_node(&self) -> Option<usize> {
        match self.this_val.clone() {
            Some(Value::Obj(rc)) => match rc.borrow().kind {
                ObjKind::Element(id) | ObjKind::Classes(id) | ObjKind::Style(id) => {
                    if id == usize::MAX {
                        None
                    } else {
                        Some(id)
                    }
                }
                _ => None,
            },
            _ => None,
        }
    }

    fn call_native(&mut self, name: &str, args: Vec<Value>) -> Result<Value, String> {
        if name == "canvas.getContext" {
            let node = match &self.this_val {
                Some(Value::Obj(o)) => match o.borrow().kind {
                    ObjKind::Element(id) => Some(id),
                    _ => None,
                },
                _ => None,
            };
            return match node {
                Some(id) => Ok(self.canvas_ctx(id)),
                None => Ok(Value::Undef),
            };
        }
        if name == "gradient.addColorStop" {
            if let Some(Value::Obj(o)) = &self.this_val {
                let g = match &o.borrow().kind {
                    ObjKind::Gradient(g) => Some(g.clone()),
                    _ => None,
                };
                if let Some(g) = g {
                    let off = match args.first() {
                        Some(Value::Num(n)) => *n as f32,
                        _ => 0.0,
                    };
                    let c = crate::canvas::color_of(&Self::arg(&args, 1).to_js_string());
                    g.borrow_mut().add_stop(off, c);
                }
            }
            return Ok(Value::Undef);
        }
        if let Some(op) = name.strip_prefix("canvas.") {
            let num = |i: usize| -> f32 {
                match args.get(i) {
                    Some(Value::Num(n)) => *n as f32,
                    _ => 0.0,
                }
            };
            let Some(rc) = self.this_canvas() else {
                return Ok(Value::Undef);
            };
            let fill_prop = self.this_prop("fillStyle");
            let stroke_prop = self.this_prop("strokeStyle");
            let grad_of = |v: &Value| -> Option<Rc<RefCell<crate::canvas::Gradient>>> {
                if let Value::Obj(o) = v {
                    if let ObjKind::Gradient(g) = &o.borrow().kind {
                        return Some(g.clone());
                    }
                }
                None
            };
            // 渐变走 ink，纯色走 color；fillText 只用纯色
            let fill = crate::canvas::color_of(&fill_prop.to_js_string());
            let stroke = crate::canvas::color_of(&stroke_prop.to_js_string());
            let fill_grad = grad_of(&fill_prop);
            let stroke_grad = grad_of(&stroke_prop);
            let ga = match self.this_prop("globalAlpha") {
                Value::Num(n) => (n as f32).clamp(0.0, 1.0),
                _ => 1.0,
            };
            let lw = match self.this_prop("lineWidth") {
                Value::Num(n) => n as f32,
                _ => 1.0,
            };
            let mut cv = rc.borrow_mut();
            cv.global_alpha = ga;
            match op {
                "fillRect" => match &fill_grad {
                    Some(g) => {
                        let gb = g.borrow();
                        cv.fill_rect_ink(num(0), num(1), num(2), num(3), crate::canvas::Ink::Grad(&gb));
                    }
                    None => cv.fill_rect(num(0), num(1), num(2), num(3), fill),
                },
                "clearRect" => cv.clear_rect(num(0), num(1), num(2), num(3)),
                "beginPath" => cv.begin_path(),
                "moveTo" => cv.move_to(num(0), num(1)),
                "lineTo" => cv.line_to(num(0), num(1)),
                "rect" => cv.rect(num(0), num(1), num(2), num(3)),
                "arc" => cv.arc(num(0), num(1), num(2), num(3), num(4)),
                "closePath" => cv.close_path(),
                "fill" => match &fill_grad {
                    Some(g) => {
                        let gb = g.borrow();
                        cv.fill_ink(crate::canvas::Ink::Grad(&gb));
                    }
                    None => cv.fill(fill),
                },
                "stroke" => match &stroke_grad {
                    Some(g) => {
                        let gb = g.borrow();
                        cv.stroke_ink(crate::canvas::Ink::Grad(&gb), lw);
                    }
                    None => cv.stroke(stroke, lw),
                },
                "translate" => cv.translate(num(0), num(1)),
                "scale" => cv.scale(num(0), num(1)),
                "rotate" => cv.rotate(num(0)),
                "transform" => cv.transform(num(0), num(1), num(2), num(3), num(4), num(5)),
                "setTransform" => cv.set_transform(num(0), num(1), num(2), num(3), num(4), num(5)),
                "resetTransform" => cv.reset_transform(),
                "clip" => cv.clip(),
                "drawImage" => {
                    // 参数既可以是 <canvas> 元素，也可以是另一个 ctx（规范两种都收）
                    let src = match args.first() {
                        Some(Value::Obj(o)) => {
                            let k = o.borrow().kind.clone();
                            match k {
                                ObjKind::Canvas(_, c) => Some(c),
                                ObjKind::Element(id) => self.canvases.get(&id).cloned(),
                                _ => None,
                            }
                        }
                        _ => None,
                    };
                    if let Some(src) = src {
                        if !Rc::ptr_eq(&src, &rc) {
                            let sb = src.borrow();
                            let dw = if args.len() >= 5 { Some(num(3)) } else { None };
                            let dh = if args.len() >= 6 { Some(num(4)) } else { None };
                            // drawImage(img, dx, dy) / (img, dx, dy, dw, dh)
                            let (dw, dh) = if args.len() >= 5 {
                                (Some(num(3)), Some(num(4)))
                            } else {
                                (dw, dh)
                            };
                            cv.draw_image(&sb, num(1), num(2), dw, dh);
                        }
                    }
                }
                "createLinearGradient" => {
                    let g = crate::canvas::Gradient::linear(num(0), num(1), num(2), num(3));
                    drop(cv);
                    return Ok(self.gradient_obj(g));
                }
                "createRadialGradient" => {
                    let g = crate::canvas::Gradient::radial(
                        num(0), num(1), num(2), num(3), num(4), num(5),
                    );
                    drop(cv);
                    return Ok(self.gradient_obj(g));
                }
                "save" => {
                    cv.save();
                    drop(cv);
                    if let Some(id) = self.this_node() {
                        let snap = (
                            self.this_prop("fillStyle").to_js_string(),
                            self.this_prop("strokeStyle").to_js_string(),
                            self.this_prop("lineWidth").to_js_string(),
                            self.this_prop("font").to_js_string(),
                        );
                        self.ctx_stack.entry(id).or_default().push(snap);
                    }
                    return Ok(Value::Undef);
                }
                "restore" => {
                    cv.restore();
                    drop(cv);
                    if let Some(id) = self.this_node() {
                        let popped = self.ctx_stack.get_mut(&id).and_then(|v| v.pop());
                        if let Some((f, s2, l, fo)) = popped {
                            if let Some(Value::Obj(o)) = &self.this_val {
                                let mut b = o.borrow_mut();
                                b.props.insert("fillStyle".into(), Value::str(f));
                                b.props.insert("strokeStyle".into(), Value::str(s2));
                                b.props.insert("lineWidth".into(), Value::str(l));
                                b.props.insert("font".into(), Value::str(fo));
                            }
                        }
                    }
                    return Ok(Value::Undef);
                }
                "fillText" => {
                    let text = Self::arg(&args, 0).to_js_string();
                    let size = self.canvas_font_size();
                    let rc2 = rc.clone();
                    drop(cv);
                    let f = self.fonts();
                    let mut fb = f.borrow_mut();
                    rc2.borrow_mut().fill_text(&mut fb, &text, num(1), num(2), size, fill);
                    return Ok(Value::Undef);
                }
                "measureText" => {
                    let text = Self::arg(&args, 0).to_js_string();
                    let size = self.canvas_font_size();
                    drop(cv);
                    let f = self.fonts();
                    let mut fb = f.borrow_mut();
                    let w = rc.borrow_mut().measure_text(&mut fb, &text, size);
                    let mut obj = Obj { props: HashMap::new(), kind: ObjKind::Plain };
                    obj.props.insert("width".to_string(), Value::Num(w as f64));
                    return Ok(Value::Obj(Rc::new(RefCell::new(obj))));
                }
                _ => {}
            }
            return Ok(Value::Undef);
        }
        // ---- Map / Set ----
        if let Some(op) = name.strip_prefix("map.") {
            let Some(store) = self.this_map() else {
                return Ok(Value::Undef);
            };
            match op {
                "set" => {
                    let k = Self::arg(&args, 0);
                    let v = Self::arg(&args, 1);
                    let kk = key_of(&k);
                    let mut b = store.borrow_mut();
                    match b.items.iter_mut().find(|(x, _)| key_of(x) == kk) {
                        Some(slot) => slot.1 = v,
                        None => b.items.push((k, v)),
                    }
                    drop(b);
                    return Ok(self.this_val.clone().unwrap_or(Value::Undef));
                }
                "get" => {
                    let kk = key_of(&Self::arg(&args, 0));
                    let b = store.borrow();
                    return Ok(b
                        .items
                        .iter()
                        .find(|(x, _)| key_of(x) == kk)
                        .map(|(_, v)| v.clone())
                        .unwrap_or(Value::Undef));
                }
                "has" => {
                    let kk = key_of(&Self::arg(&args, 0));
                    return Ok(Value::Bool(store.borrow().items.iter().any(|(x, _)| key_of(x) == kk)));
                }
                "delete" => {
                    let kk = key_of(&Self::arg(&args, 0));
                    let mut b = store.borrow_mut();
                    let before = b.items.len();
                    b.items.retain(|(x, _)| key_of(x) != kk);
                    return Ok(Value::Bool(b.items.len() != before));
                }
                "clear" => {
                    store.borrow_mut().items.clear();
                }
                "keys" => {
                    let ks: Vec<Value> = store.borrow().items.iter().map(|(k, _)| k.clone()).collect();
                    return Ok(array_of(ks));
                }
                "values" => {
                    let vs: Vec<Value> = store.borrow().items.iter().map(|(_, v)| v.clone()).collect();
                    return Ok(array_of(vs));
                }
                "entries" => {
                    let es: Vec<Value> = store
                        .borrow()
                        .items
                        .iter()
                        .map(|(k, v)| pair_value(k.clone(), v.clone()))
                        .collect();
                    return Ok(array_of(es));
                }
                "forEach" => {
                    let pairs: Vec<(Value, Value)> = store.borrow().items.clone();
                    let cb = Self::arg(&args, 0);
                    let me = self.this_val.clone().unwrap_or(Value::Undef);
                    let saved = self.this_val.take();
                    for (k, v) in pairs {
                        if let Err(e) = self.call_value(cb.clone(), vec![v, k, me.clone()]) {
                            self.this_val = saved;
                            return Err(e);
                        }
                    }
                    self.this_val = saved;
                }
                _ => {}
            }
            return Ok(Value::Undef);
        }
        if let Some(op) = name.strip_prefix("set.") {
            let Some(store) = self.this_set() else {
                return Ok(Value::Undef);
            };
            match op {
                "add" => {
                    let v = Self::arg(&args, 0);
                    let kk = key_of(&v);
                    let mut b = store.borrow_mut();
                    if !b.items.iter().any(|x| key_of(x) == kk) {
                        b.items.push(v);
                    }
                    drop(b);
                    return Ok(self.this_val.clone().unwrap_or(Value::Undef));
                }
                "has" => {
                    let kk = key_of(&Self::arg(&args, 0));
                    return Ok(Value::Bool(store.borrow().items.iter().any(|x| key_of(x) == kk)));
                }
                "delete" => {
                    let kk = key_of(&Self::arg(&args, 0));
                    let mut b = store.borrow_mut();
                    let before = b.items.len();
                    b.items.retain(|x| key_of(x) != kk);
                    return Ok(Value::Bool(b.items.len() != before));
                }
                "clear" => {
                    store.borrow_mut().items.clear();
                }
                "values" => {
                    let vs = store.borrow().items.clone();
                    return Ok(array_of(vs));
                }
                "entries" => {
                    let es: Vec<Value> = store
                        .borrow()
                        .items
                        .iter()
                        .map(|v| pair_value(v.clone(), v.clone()))
                        .collect();
                    return Ok(array_of(es));
                }
                "forEach" => {
                    let items = store.borrow().items.clone();
                    let cb = Self::arg(&args, 0);
                    let me = self.this_val.clone().unwrap_or(Value::Undef);
                    let saved = self.this_val.take();
                    for v in items {
                        if let Err(e) = self.call_value(cb.clone(), vec![v.clone(), v, me.clone()]) {
                            self.this_val = saved;
                            return Err(e);
                        }
                    }
                    self.this_val = saved;
                }
                _ => {}
            }
            return Ok(Value::Undef);
        }
        if let Some(op) = name.strip_prefix("event.") {
            if let Some(Value::Obj(o)) = &self.this_val {
                let o = o.clone();
                match op {
                    "stopPropagation" => {
                        o.borrow_mut().props.insert("__stop".into(), Value::Bool(true));
                    }
                    "stopImmediatePropagation" => {
                        let mut b = o.borrow_mut();
                        b.props.insert("__stop".into(), Value::Bool(true));
                        b.props.insert("__stop_immediate".into(), Value::Bool(true));
                    }
                    "preventDefault" => {
                        let mut b = o.borrow_mut();
                        b.props.insert("defaultPrevented".into(), Value::Bool(true));
                        b.props.insert("__prevented".into(), Value::Bool(true));
                    }
                    _ => {}
                }
            }
            return Ok(Value::Undef);
        }
        if name == "symbol.toString" {
            return Ok(self.this_val.clone().unwrap_or(Value::Undef));
        }
        match name {
            "Map.ctor" => {
                let store = Rc::new(RefCell::new(MapStore::default()));
                if let Some(init) = args.first() {
                    for pair in iterate(init) {
                        let (k, v) = split_pair(&pair);
                        store.borrow_mut().items.push((k, v));
                    }
                }
                return Ok(Value::Obj(Rc::new(RefCell::new(Obj {
                    props: HashMap::new(),
                    kind: ObjKind::Map(store),
                }))));
            }
            "Proxy.ctor" => {
                let target = Self::arg(&args, 0);
                let handler = Self::arg(&args, 1);
                return Ok(Value::Obj(Rc::new(RefCell::new(Obj {
                    props: HashMap::new(),
                    kind: ObjKind::Proxy(target, handler),
                }))));
            }
            "Set.ctor" => {
                let store = Rc::new(RefCell::new(SetStore::default()));
                if let Some(init) = args.first() {
                    let mut b = store.borrow_mut();
                    for v in iterate(init) {
                        let kk = key_of(&v);
                        if !b.items.iter().any(|x| key_of(x) == kk) {
                            b.items.push(v);
                        }
                    }
                }
                return Ok(Value::Obj(Rc::new(RefCell::new(Obj {
                    props: HashMap::new(),
                    kind: ObjKind::Set(store),
                }))));
            }
            "Symbol.ctor" => {
                let desc = match args.first() {
                    Some(v) if !matches!(v, Value::Undef) => v.to_js_string(),
                    _ => String::new(),
                };
                self.sym_seq += 1;
                return Ok(Value::Obj(Rc::new(RefCell::new(Obj {
                    props: HashMap::new(),
                    kind: ObjKind::Symbol(desc, self.sym_seq),
                }))));
            }
            "storage.getItem" => {
                let k = Self::arg(&args, 0).to_js_string();
                Ok(self
                    .storage
                    .get(&k)
                    .map(|v| Value::str(v.clone()))
                    .unwrap_or(Value::Null))
            }
            "storage.setItem" => {
                let k = Self::arg(&args, 0).to_js_string();
                let v = Self::arg(&args, 1).to_js_string();
                self.storage.insert(k, v);
                save_storage(&self.storage);
                Ok(Value::Undef)
            }
            "storage.removeItem" => {
                let k = Self::arg(&args, 0).to_js_string();
                self.storage.remove(&k);
                save_storage(&self.storage);
                Ok(Value::Undef)
            }
            "storage.clear" => {
                self.storage.clear();
                save_storage(&self.storage);
                Ok(Value::Undef)
            }
            "requestAnimationFrame" => {
                if let Some(f) = args.first().cloned() {
                    self.raf.push(f);
                }
                Ok(Value::Num(1.0))
            }
            "console.log" => {
                let s = args
                    .iter()
                    .map(|v| v.to_js_string())
                    .collect::<Vec<_>>()
                    .join(" ");
                self.logs.push(s.clone());
                self.host.log(&s);
                Ok(Value::Undef)
            }
            "alert" => {
                let s = Self::arg(&args, 0).to_js_string();
                self.logs.push(format!("[alert] {s}"));
                self.host.log(&format!("[alert] {s}"));
                Ok(Value::Undef)
            }
            "parseInt" => {
                let s = Self::arg(&args, 0).to_js_string();
                let t: String = s
                    .trim()
                    .chars()
                    .take_while(|c| c.is_ascii_digit() || *c == '-' || *c == '+')
                    .collect();
                Ok(Value::Num(t.parse::<f64>().unwrap_or(f64::NAN)))
            }
            "parseFloat" => {
                let s = Self::arg(&args, 0).to_js_string();
                Ok(Value::Num(s.trim().parse::<f64>().unwrap_or(f64::NAN)))
            }
            "isNaN" => Ok(Value::Bool(Self::arg(&args, 0).to_num().is_nan())),
            "String" => Ok(Value::str(Self::arg(&args, 0).to_js_string())),
            "Number" => Ok(Value::Num(Self::arg(&args, 0).to_num())),
            "Math.floor" => Ok(Value::Num(Self::arg(&args, 0).to_num().floor())),
            "Math.ceil" => Ok(Value::Num(Self::arg(&args, 0).to_num().ceil())),
            "Math.round" => Ok(Value::Num(Self::arg(&args, 0).to_num().round())),
            "Math.abs" => Ok(Value::Num(Self::arg(&args, 0).to_num().abs())),
            "Math.sqrt" => Ok(Value::Num(Self::arg(&args, 0).to_num().sqrt())),
            "Math.pow" => Ok(Value::Num(
                Self::arg(&args, 0).to_num().powf(Self::arg(&args, 1).to_num()),
            )),
            "Math.random" => {
                // 自带的 xorshift，避免引入 rand 依赖，行为也够随机
                let mut x = self.ops as u64 ^ 0x9E3779B97F4A7C15;
                x ^= x << 13;
                x ^= x >> 7;
                x ^= x << 17;
                Ok(Value::Num((x % 1_000_000) as f64 / 1_000_000.0))
            }
            "Math.max" => Ok(Value::Num(
                args.iter().map(|v| v.to_num()).fold(f64::NEG_INFINITY, f64::max),
            )),
            "Math.min" => Ok(Value::Num(
                args.iter().map(|v| v.to_num()).fold(f64::INFINITY, f64::min),
            )),
            "document.querySelector" => {
                let sel = Self::arg(&args, 0).to_js_string();
                let hit = self.host.select(&sel);
                Ok(hit.first().map(|id| self.element(*id)).unwrap_or(Value::Null))
            }
            "document.querySelectorAll" => {
                let sel = Self::arg(&args, 0).to_js_string();
                let hits = self.host.select(&sel);
                let mut h = HashMap::new();
                for (i, id) in hits.iter().enumerate() {
                    h.insert(i.to_string(), self.element(*id));
                }
                h.insert("length".into(), Value::Num(hits.len() as f64));
                Ok(Value::Obj(Rc::new(RefCell::new(Obj { props: h, kind: ObjKind::Arr }))))
            }
            "document.getElementById" => {
                let id = Self::arg(&args, 0).to_js_string();
                let hit = self.host.select(&format!("#{id}"));
                Ok(hit.first().map(|n| self.element(*n)).unwrap_or(Value::Null))
            }
            "document.addEventListener" => {
                // 页面脚本常用 DOMContentLoaded，直接忽略（脚本已在文档解析完后执行）
                Ok(Value::Undef)
            }
            "element.addEventListener" => {
                if let Some(node) = self.this_node() {
                    let ev = Self::arg(&args, 0).to_js_string();
                    // 第三参数可以是 boolean，也可以是 {capture:true}
                    let capture = match args.get(2) {
                        Some(Value::Bool(b)) => *b,
                        Some(Value::Obj(o)) => matches!(
                            o.borrow().props.get("capture"),
                            Some(Value::Bool(true))
                        ),
                        _ => false,
                    };
                    if let Value::Func(f) = Self::arg(&args, 1) {
                        self.listeners.push(Listener { node, event: ev, func: f, capture });
                    }
                }
                Ok(Value::Undef)
            }
            "element.getAttribute" => {
                let k = Self::arg(&args, 0).to_js_string();
                let v = self.this_node().and_then(|n| self.host.get_attr(n, &k));
                Ok(v.map(Value::str).unwrap_or(Value::Null))
            }
            "element.setAttribute" => {
                let k = Self::arg(&args, 0).to_js_string();
                let v = Self::arg(&args, 1).to_js_string();
                if let Some(n) = self.this_node() {
                    self.host.set_attr(n, &k, &v);
                }
                Ok(Value::Undef)
            }
            "element.append" => {
                if let Some(n) = self.this_node() {
                    let v = Self::arg(&args, 0).to_js_string();
                    if !v.is_empty() {
                        self.host.set_html(n, &format!("{}{}", self.host.get_text(n), v));
                    }
                }
                Ok(Value::Undef)
            }
            "element.remove" => Ok(Value::Undef),
            "style.setProperty" => {
                let p = Self::arg(&args, 0).to_js_string();
                let v = Self::arg(&args, 1).to_js_string();
                if let Some(n) = self.this_node() {
                    self.host.style_set(n, &p, &v);
                }
                Ok(Value::Undef)
            }
            "style.removeProperty" => {
                let p = Self::arg(&args, 0).to_js_string();
                if let Some(n) = self.this_node() {
                    self.host.style_set(n, &p, "");
                }
                Ok(Value::Undef)
            }
            "classList.add" => {
                let c = Self::arg(&args, 0).to_js_string();
                if let Some(n) = self.this_node() {
                    let mut cur: Vec<String> = self
                        .host
                        .get_attr(n, "class")
                        .unwrap_or_default()
                        .split_whitespace()
                        .map(|s| s.to_string())
                        .collect();
                    if !cur.iter().any(|x| x == &c) {
                        cur.push(c);
                    }
                    self.host.set_attr(n, "class", &cur.join(" "));
                }
                Ok(Value::Undef)
            }
            "classList.remove" => {
                let c = Self::arg(&args, 0).to_js_string();
                if let Some(n) = self.this_node() {
                    let cur: Vec<String> = self
                        .host
                        .get_attr(n, "class")
                        .unwrap_or_default()
                        .split_whitespace()
                        .map(|s| s.to_string())
                        .filter(|x| x != &c)
                        .collect();
                    self.host.set_attr(n, "class", &cur.join(" "));
                }
                Ok(Value::Undef)
            }
            "classList.toggle" => {
                let c = Self::arg(&args, 0).to_js_string();
                if let Some(n) = self.this_node() {
                    let cur: Vec<String> = self
                        .host
                        .get_attr(n, "class")
                        .unwrap_or_default()
                        .split_whitespace()
                        .map(|s| s.to_string())
                        .collect();
                    let has = cur.iter().any(|x| x == &c);
                    let mut next: Vec<String> = cur.into_iter().filter(|x| x != &c).collect();
                    if !has {
                        next.push(c);
                    }
                    self.host.set_attr(n, "class", &next.join(" "));
                    return Ok(Value::Bool(!has));
                }
                Ok(Value::Bool(false))
            }
            "classList.contains" => {
                let c = Self::arg(&args, 0).to_js_string();
                let has = self
                    .this_node()
                    .map(|n| {
                        self.host
                            .get_attr(n, "class")
                            .unwrap_or_default()
                            .split_whitespace()
                            .any(|x| x == c)
                    })
                    .unwrap_or(false);
                Ok(Value::Bool(has))
            }
            "array.push" => {
                if let Some(Value::Obj(rc)) = self.this_val.clone() {
                    let mut ob = rc.borrow_mut();
                    let len = ob.props.get("length").map(|v| v.to_num() as usize).unwrap_or(0);
                    for (i, v) in args.iter().enumerate() {
                        ob.props.insert((len + i).to_string(), v.clone());
                    }
                    ob.props
                        .insert("length".into(), Value::Num((len + args.len()) as f64));
                    return Ok(Value::Num((len + args.len()) as f64));
                }
                Ok(Value::Undef)
            }
            "array.join" => {
                let sep = Self::arg(&args, 0).to_js_string();
                let s = self.this_val.clone().map(|v| v.to_js_string()).unwrap_or_default();
                Ok(Value::Str(Rc::new(s.replace(',', &sep))))
            }
            "string.toUpperCase" => Ok(Value::str(
                self.this_val.clone().map(|v| v.to_js_string()).unwrap_or_default().to_uppercase(),
            )),
            "string.toLowerCase" => Ok(Value::str(
                self.this_val.clone().map(|v| v.to_js_string()).unwrap_or_default().to_lowercase(),
            )),
            "string.trim" => Ok(Value::str(
                self.this_val.clone().map(|v| v.to_js_string()).unwrap_or_default().trim().to_string(),
            )),
            "string.indexOf" => {
                let s = self.this_val.clone().map(|v| v.to_js_string()).unwrap_or_default();
                let sub = Self::arg(&args, 0).to_js_string();
                Ok(Value::Num(s.find(&sub).map(|i| i as f64).unwrap_or(-1.0)))
            }
            "string.slice" => {
                let s = self.this_val.clone().map(|v| v.to_js_string()).unwrap_or_default();
                let n = s.chars().count() as i64;
                let mut a = Self::arg(&args, 0).to_num() as i64;
                let mut b = if args.len() > 1 {
                    Self::arg(&args, 1).to_num() as i64
                } else {
                    n
                };
                if a < 0 {
                    a += n;
                }
                if b < 0 {
                    b += n;
                }
                let a = a.clamp(0, n) as usize;
                let b = b.clamp(0, n) as usize;
                let out: String = s.chars().skip(a).take(b.saturating_sub(a)).collect();
                Ok(Value::str(out))
            }
            "string.split" => {
                let s = self.this_val.clone().map(|v| v.to_js_string()).unwrap_or_default();
                let sep = Self::arg(&args, 0).to_js_string();
                let parts: Vec<Value> = if sep.is_empty() {
                    s.chars().map(|c| Value::str(c.to_string())).collect()
                } else {
                    s.split(&sep as &str).map(Value::str).collect()
                };
                let mut h = HashMap::new();
                for (i, v) in parts.iter().enumerate() {
                    h.insert(i.to_string(), v.clone());
                }
                h.insert("length".into(), Value::Num(parts.len() as f64));
                Ok(Value::Obj(Rc::new(RefCell::new(Obj { props: h, kind: ObjKind::Arr }))))
            }
            "string.replace" => {
                let s = self.this_val.clone().map(|v| v.to_js_string()).unwrap_or_default();
                let a0 = Self::arg(&args, 0);
                let b = Self::arg(&args, 1).to_js_string();
                if let Value::Obj(rc) = &a0 {
                    if let ObjKind::Regex(p, f) = rc.borrow().kind.clone() {
                        // 替换串可以是函数：repl(match, $1, $2, ...)
                        if let Value::Func(func) = Self::arg(&args, 1) {
                            let mut out = String::new();
                            let mut pos = 0usize;
                            loop {
                                let rest = &s[pos..];
                                let Some(c) = re::find_caps(&p, &f, rest) else { break };
                                let a = pos + c.a;
                                let b = pos + c.b;
                                out.push_str(&s[pos..a]);
                                let mut argv: Vec<Value> = vec![Value::str(s[a..b].to_string())];
                                for g in &c.groups {
                                    argv.push(match g {
                                        Some((x, y)) => Value::str(s[pos + x..pos + y].to_string()),
                                        None => Value::Undef,
                                    });
                                }
                                let saved = self.this_val.take();
                                let r = self.call_value(Value::Func(func.clone()), argv);
                                self.this_val = saved;
                                out.push_str(&r?.to_js_string());
                                pos = b;
                                if a == b {
                                    if pos >= s.len() {
                                        break;
                                    }
                                    let l = s[pos..].chars().next().map(|ch| ch.len_utf8()).unwrap_or(1);
                                    out.push_str(&s[pos..pos + l]);
                                    pos += l;
                                }
                                if !f.contains('g') {
                                    break;
                                }
                            }
                            out.push_str(&s[pos.min(s.len())..]);
                            return Ok(Value::str(out));
                        }
                        return Ok(Value::str(re::replace_caps(&p, &f, &s, &b)));
                    }
                }
                let a = a0.to_js_string();
                Ok(Value::str(s.replacen(&a as &str, &b, 1)))
            }
            "string.charAt" => {
                let s = self.this_val.clone().map(|v| v.to_js_string()).unwrap_or_default();
                let i = Self::arg(&args, 0).to_num() as usize;
                Ok(Value::str(s.chars().nth(i).map(|c| c.to_string()).unwrap_or_default()))
            }
            "number.toFixed" => {
                let n = self.this_val.clone().map(|v| v.to_num()).unwrap_or(0.0);
                let d = Self::arg(&args, 0).to_num().clamp(0.0, 10.0) as usize;
                Ok(Value::str(format!("{:.*}", d, n)))
            }
            // ---- 正则 ----
            "regex.test" => {
                let (pat, flags) = self.regex_of_this();
                let s = Self::arg(&args, 0).to_js_string();
                Ok(Value::Bool(re::find(&pat, &flags, &s).is_some()))
            }
            "regex.exec" => {
                let (pat, flags) = self.regex_of_this();
                let s = Self::arg(&args, 0).to_js_string();
                Ok(match re::find_caps(&pat, &flags, &s) {
                    Some(c) => match_array(&s, &c),
                    None => Value::Null,
                })
            }
            "string.match" => {
                let s = self.this_val.clone().map(|v| v.to_js_string()).unwrap_or_default();
                let (pat, flags) = self.pattern_of(&Self::arg(&args, 0));
                if flags.contains('g') {
                    let all = re::find_all(&pat, &flags, &s);
                    if all.is_empty() {
                        return Ok(Value::Null);
                    }
                    let mut h = HashMap::new();
                    for (i, (a, b)) in all.iter().enumerate() {
                        h.insert(i.to_string(), Value::str(s[*a..*b].to_string()));
                    }
                    h.insert("length".into(), Value::Num(all.len() as f64));
                    return Ok(Value::Obj(Rc::new(RefCell::new(Obj {
                        props: h,
                        kind: ObjKind::Arr,
                    }))));
                }
                Ok(match re::find_caps(&pat, &flags, &s) {
                    Some(c) => match_array(&s, &c),
                    None => Value::Null,
                })
            }
            "string.search" => {
                let s = self.this_val.clone().map(|v| v.to_js_string()).unwrap_or_default();
                let (pat, flags) = self.pattern_of(&Self::arg(&args, 0));
                Ok(match re::find(&pat, &flags, &s) {
                    Some((a, _)) => Value::Num(s[..a].chars().count() as f64),
                    None => Value::Num(-1.0),
                })
            }
            "string.replaceAll" => {
                let s = self.this_val.clone().map(|v| v.to_js_string()).unwrap_or_default();
                let (pat, mut flags) = self.pattern_of(&Self::arg(&args, 0));
                if !flags.contains('g') {
                    flags.push('g');
                }
                let rep = Self::arg(&args, 1).to_js_string();
                Ok(Value::str(re::replace_all(&pat, &flags, &s, &rep)))
            }
            "string.includes" => {
                let s = self.this_val.clone().map(|v| v.to_js_string()).unwrap_or_default();
                Ok(Value::Bool(s.contains(&Self::arg(&args, 0).to_js_string())))
            }
            "string.startsWith" => {
                let s = self.this_val.clone().map(|v| v.to_js_string()).unwrap_or_default();
                Ok(Value::Bool(s.starts_with(&Self::arg(&args, 0).to_js_string())))
            }
            "string.endsWith" => {
                let s = self.this_val.clone().map(|v| v.to_js_string()).unwrap_or_default();
                Ok(Value::Bool(s.ends_with(&Self::arg(&args, 0).to_js_string())))
            }
            "string.repeat" => {
                let s = self.this_val.clone().map(|v| v.to_js_string()).unwrap_or_default();
                let n = Self::arg(&args, 0).to_num().max(0.0).min(1000.0) as usize;
                Ok(Value::str(s.repeat(n)))
            }
            "string.padStart" => {
                let s = self.this_val.clone().map(|v| v.to_js_string()).unwrap_or_default();
                let n = Self::arg(&args, 0).to_num().max(0.0) as usize;
                let fill = Self::arg(&args, 1).to_js_string();
                let fill = if fill.is_empty() { " ".to_string() } else { fill };
                let mut out = s.clone();
                while out.chars().count() < n {
                    out = format!("{fill}{out}");
                    if fill.len() > 64 {
                        break;
                    }
                }
                Ok(Value::str(out))
            }
            // ---- Promise ----
            "promise.resolve" => {
                let v = Self::arg(&args, 0);
                Ok(self.make_promise(v))
            }
            "promise.reject" => {
                let v = Self::arg(&args, 0);
                let then = self.native("promise.then", 1);
                Ok(self.make_obj_with(
                    ObjKind::Plain,
                    vec![
                        ("__promise", Value::Bool(true)),
                        ("__rejected", v),
                        ("then", then),
                    ],
                ))
            }
            "promise.all" => {
                let items = Self::arg(&args, 0);
                let mut vals: Vec<Value> = Vec::new();
                if let Value::Obj(rc) = &items {
                    let len = rc
                        .borrow()
                        .props
                        .get("length")
                        .map(|v| v.to_num() as usize)
                        .unwrap_or(0);
                    for i in 0..len {
                        let v = rc
                            .borrow()
                            .props
                            .get(&i.to_string())
                            .cloned()
                            .unwrap_or(Value::Undef);
                        vals.push(unwrap_promise(&v));
                    }
                }
                let mut h = HashMap::new();
                for (i, v) in vals.iter().enumerate() {
                    h.insert(i.to_string(), v.clone());
                }
                h.insert("length".into(), Value::Num(vals.len() as f64));
                Ok(self.make_promise(Value::Obj(Rc::new(RefCell::new(Obj {
                    props: h,
                    kind: ObjKind::Arr,
                })))))
            }
            "promise.then" => {
                let cur = self.this_val.clone().unwrap_or(Value::Undef);
                let cb = Self::arg(&args, 0);
                let next = self.make_promise(Value::Undef);
                if matches!(cb, Value::Undef) {
                    let v = unwrap_promise(&cur);
                    if let Value::Obj(o) = &next {
                        o.borrow_mut().props.insert("__value".into(), v);
                    }
                    return Ok(next);
                }
                // 真异步：回调排进微任务队列，脚本同步部分跑完才执行
                self.micro.push((next.clone(), cur, cb));
                Ok(next)
            }
            "promise.catch" => Ok(self.this_val.clone().unwrap_or(Value::Undef)),
            "func.call" => {
                let f = self.this_val.clone().unwrap_or(Value::Undef);
                let this = Self::arg(&args, 0);
                let rest: Vec<Value> = args.iter().skip(1).cloned().collect();
                let saved = self.this_val.take();
                self.this_val = if matches!(this, Value::Undef) {
                    None
                } else {
                    Some(this)
                };
                let r = self.call_value(f, rest);
                self.this_val = saved;
                r
            }
            "func.apply" => {
                let f = self.this_val.clone().unwrap_or(Value::Undef);
                let this = Self::arg(&args, 0);
                let arr = Self::arg(&args, 1);
                let mut rest: Vec<Value> = Vec::new();
                if let Value::Obj(rc) = &arr {
                    let len = rc
                        .borrow()
                        .props
                        .get("length")
                        .map(|v| v.to_num() as usize)
                        .unwrap_or(0);
                    for i in 0..len {
                        rest.push(
                            rc.borrow()
                                .props
                                .get(&i.to_string())
                                .cloned()
                                .unwrap_or(Value::Undef),
                        );
                    }
                }
                let saved = self.this_val.take();
                self.this_val = Some(this);
                let r = self.call_value(f, rest);
                self.this_val = saved;
                r
            }
            // ---- fetch（同步请求，包成已完成 Promise） ----
            "fetch" => {
                let url = Self::arg(&args, 0).to_js_string();
                let base = self
                    .base_url
                    .as_ref()
                    .and_then(|b| crate::url::Url::parse(b).ok());
                let full = match base.as_ref().and_then(|b| b.resolve(&url)) {
                    Some(u) => u,
                    None => match crate::url::Url::parse(&url) {
                        Ok(u) => u,
                        Err(e) => return Err(format!("fetch 地址无效：{e}")),
                    },
                };
                let resp = crate::net::fetch(&full);
                let (body, status, ok) = match resp {
                    Ok(r) => {
                        let ok = r.status >= 200 && r.status < 400;
                        (String::from_utf8_lossy(&r.body).to_string(), r.status, ok)
                    }
                    Err(e) => (String::new(), 0, false),
                };
                let text_fn = self.native("response.text", 0);
                let json_fn = self.native("response.json", 0);
                let h = vec![
                    ("__promise", Value::Bool(true)),
                    ("__value", Value::Undef),
                    ("then", self.native("promise.then", 1)),
                ];
                let inner = self.make_obj_with(
                    ObjKind::Plain,
                    vec![
                        ("__body", Value::str(body)),
                        ("status", Value::Num(status as f64)),
                        ("ok", Value::Bool(ok)),
                        ("text", text_fn),
                        ("json", json_fn),
                    ],
                );
                let p = self.make_obj_with(ObjKind::Plain, h);
                if let Value::Obj(rc) = &p {
                    rc.borrow_mut()
                        .props
                        .insert("__value".into(), inner);
                }
                Ok(p)
            }
            "response.text" => {
                let cur = self.this_val.clone().unwrap_or(Value::Undef);
                Ok(match cur {
                    Value::Obj(rc) => rc
                        .borrow()
                        .props
                        .get("__body")
                        .cloned()
                        .unwrap_or(Value::str("")),
                    _ => Value::str(""),
                })
            }
            "response.json" => {
                let cur = self.this_val.clone().unwrap_or(Value::Undef);
                let body = match cur {
                    Value::Obj(rc) => rc
                        .borrow()
                        .props
                        .get("__body")
                        .cloned()
                        .unwrap_or(Value::str("")),
                    _ => Value::str(""),
                };
                Ok(json_parse(&body.to_js_string()))
            }
            other => Err(format!("未实现的内建函数 {other}")),
        }
    }

    /// this 若是正则对象，取出模式与标志
    fn regex_of_this(&self) -> (String, String) {
        if let Some(Value::Obj(rc)) = &self.this_val {
            if let ObjKind::Regex(p, f) = rc.borrow().kind.clone() {
                return (p, f);
            }
        }
        (String::new(), String::new())
    }

    /// 参数可能是正则对象，也可能只是一个字符串（按字面量处理）
    fn pattern_of(&self, v: &Value) -> (String, String) {
        match v {
            Value::Obj(rc) => match rc.borrow().kind.clone() {
                ObjKind::Regex(p, f) => (p, f),
                _ => (escape_literal(&v.to_js_string()), String::new()),
            },
            _ => (escape_literal(&v.to_js_string()), String::new()),
        }
    }

    fn element(&mut self, id: usize) -> Value {
        self.make_obj(ObjKind::Element(id))
    }

    /// 触发一次事件：捕获阶段（根→目标）→ 目标 → 冒泡阶段（目标→根）。
    /// 事件对象带 `stopPropagation` / `preventDefault`，
    /// `addEventListener` 第三参数为 true 或在 `{capture:true}` 时进捕获阶段。
    pub fn dispatch(&mut self, node: usize, event: &str, node_path: &[usize]) {
        self.dispatch_with(node, event, node_path, Vec::new());
    }

    /// 带额外字段的事件（如鼠标坐标 `clientX/clientY`）
    pub fn dispatch_with(
        &mut self,
        node: usize,
        event: &str,
        node_path: &[usize],
        extra: Vec<(&str, Value)>,
    ) {
        let stop = self.native("event.stopPropagation", 0);
        let stop_imm = self.native("event.stopImmediatePropagation", 0);
        let prevent = self.native("event.preventDefault", 0);
        let mut props = vec![
            ("type", Value::str(event)),
            ("target", self.element(node)),
            ("bubbles", Value::Bool(true)),
            ("cancelable", Value::Bool(true)),
            ("defaultPrevented", Value::Bool(false)),
            ("__stop", Value::Bool(false)),
            ("__stop_immediate", Value::Bool(false)),
            ("stopPropagation", stop),
            ("stopImmediatePropagation", stop_imm),
            ("preventDefault", prevent),
        ];
        for (k, v) in extra {
            props.push((k, v));
        }
        let ev = self.make_obj_with(ObjKind::Plain, props);

        // node_path 是"叶子→根"，捕获要从根往叶子走
        let mut chain: Vec<usize> = node_path.to_vec();
        if chain.is_empty() || chain[0] != node {
            chain.insert(0, node);
        }
        chain.dedup();
        let mut capture_order: Vec<usize> = chain.clone();
        capture_order.reverse();

        // 1) 捕获阶段（目标自身不在这里，避免重复触发）
        for target in &capture_order {
            if *target == node {
                continue;
            }
            if !self.fire(*target, event, &ev, true, node) {
                return;
            }
        }
        // 2) 目标阶段：捕获监听器先跑，再跑冒泡监听器
        if !self.fire(node, event, &ev, true, node) {
            return;
        }
        if !self.fire(node, event, &ev, false, node) {
            return;
        }
        // 3) 冒泡阶段：从目标的父节点往根
        for target in chain.iter().skip(1) {
            if !self.fire(*target, event, &ev, false, node) {
                return;
            }
        }
    }

    /// 在某个节点上跑同名同阶段的监听器；返回 false 表示停止派发
    fn fire(
        &mut self,
        target: usize,
        event: &str,
        ev: &Value,
        capture: bool,
        _origin: usize,
    ) -> bool {
        let hits: Vec<Rc<Func>> = self
            .listeners
            .iter()
            .filter(|l| l.node == target && l.event == event && l.capture == capture)
            .map(|l| l.func.clone())
            .collect();
        for f in hits {
            // currentTarget 必须是正在处理的那个节点
            if let (Value::Obj(o), Value::Obj(e)) = (self.element(target), ev) {
                e.borrow_mut()
                    .props
                    .insert("currentTarget".into(), Value::Obj(o));
            }
            let saved = self.this_val.take();
            self.this_val = Some(self.element(target));
            if let Err(e) = self.call_value(Value::Func(f), vec![ev.clone()]) {
                self.errors.push(e.clone());
                self.host.fail(&e);
            }
            self.this_val = saved;
            let (stop, stop_now) = if let Value::Obj(o) = ev {
                let b = o.borrow();
                (
                    matches!(b.props.get("__stop"), Some(Value::Bool(true))),
                    matches!(b.props.get("__stop_immediate"), Some(Value::Bool(true))),
                )
            } else {
                (false, false)
            };
            if stop_now {
                return false;
            }
            if stop {
                return false;
            }
        }
        true
    }
}

/// 正则匹配结果 → JS 数组：`[整体, $1, $2 ...]`，带 `index` / `input`
fn match_array(text: &str, c: &re::Caps) -> Value {
    let mut h = HashMap::new();
    h.insert("0".into(), Value::str(text[c.a..c.b].to_string()));
    for (i, g) in c.groups.iter().enumerate() {
        let v = match g {
            Some((a, b)) => Value::str(text[*a..*b].to_string()),
            None => Value::Null,
        };
        h.insert((i + 1).to_string(), v);
    }
    h.insert("length".into(), Value::Num(c.groups.len() as f64 + 1.0));
    h.insert("index".into(), Value::Num(text[..c.a].chars().count() as f64));
    h.insert("input".into(), Value::str(text.to_string()));
    Value::Obj(Rc::new(RefCell::new(Obj { props: h, kind: ObjKind::Arr })))
}

fn camel_to_kebab(s: &str) -> String {
    let mut out = String::new();
    for c in s.chars() {
        if c.is_uppercase() {
            out.push('-');
            out.push(c.to_ascii_lowercase());
        } else {
            out.push(c);
        }
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    struct NullHost {
        log: Vec<String>,
    }

    impl JsHost for NullHost {
        fn select(&mut self, _s: &str) -> Vec<usize> {
            vec![]
        }
        fn get_attr(&self, _n: usize, _k: &str) -> Option<String> {
            None
        }
        fn set_attr(&mut self, _n: usize, _k: &str, _v: &str) {}
        fn get_text(&self, _n: usize) -> String {
            String::new()
        }
        fn set_text(&mut self, _n: usize, _t: &str) {}
        fn set_html(&mut self, _n: usize, _h: &str) {}
        fn style_set(&mut self, _n: usize, _p: &str, _v: &str) {}
        fn style_get(&self, _n: usize, _p: &str) -> String {
            String::new()
        }
        fn tag(&self, _n: usize) -> String {
            "div".into()
        }
        fn log(&mut self, msg: &str) {
            self.log.push(msg.to_string());
        }
        fn fail(&mut self, msg: &str) {
            self.log.push(format!("ERR {msg}"));
        }
    }

    fn run(src: &str) -> Vec<String> {
        let mut h = NullHost { log: Vec::new() };
        {
            let mut it = Interp::new(&mut h);
            it.run_script(src);
        }
        h.log
    }

    #[test]
    fn arithmetic_and_loop() {
        let out = run("let s = 0; for (let i = 1; i <= 10; i++) { s += i; } console.log(s);");
        assert_eq!(out, vec!["55"]);
    }

    #[test]
    fn functions_and_recursion() {
        let out = run(
            "function fib(n){ if (n < 2) { return n; } return fib(n-1) + fib(n-2); }
             console.log(fib(10));",
        );
        assert_eq!(out, vec!["55"]);
    }

    #[test]
    fn strings_and_arrays() {
        let out = run(
            "let a = [1,2,3]; a.push(4); console.log(a.length, a.join('-'));\
             console.log('AbC'.toLowerCase());",
        );
        assert_eq!(out[0], "4 1-2-3-4");
        assert_eq!(out[1], "abc");
    }

    #[test]
    fn map_set_and_for_of() {
        let out = run(
            "let m = new Map(); m.set('a', 1).set('b', 2);\
             let s = ''; for (const [k, v] of m) { s += k + v; }\
             console.log(m.size, m.get('a'), m.has('z'), s);",
        );
        assert_eq!(out, vec!["2 1 false a1b2"]);
    }

    #[test]
    fn set_dedupes() {
        let out = run(
            "let st = new Set([1,2,2,3]); st.add(3); let n = 0;\
             for (const v of st) { n += v; } console.log(st.size, n);",
        );
        assert_eq!(out, vec!["3 6"]);
    }

    #[test]
    fn for_in_walks_keys() {
        let out = run("let o = {a:1, b:2}; let s = ''; for (const k in o) { s += k; } console.log(s);");
        assert_eq!(out, vec!["ab"]);
    }

    #[test]
    fn symbol_is_unique() {
        let out = run("let a = Symbol('x'); let b = Symbol('x'); console.log(a == b, a.toString());");
        assert_eq!(out, vec!["false Symbol(x)"]);
    }

    #[test]
    fn proxy_get_and_set_traps() {
        let out = run(
            "let t = {a: 1};\
             let p = new Proxy(t, {\
               get: function(o, k) { return k === 'b' ? 42 : o[k]; },\
               set: function(o, k, v) { o[k] = v * 2; return true; }\
             });\
             p.a = 5;\
             console.log(p.a, p.b, t.a);",
        );
        assert_eq!(out, vec!["10 42 10"]);
    }

    #[test]
    fn regex_capture_groups() {
        let out = run(
            "let m = /(\\d+)-(\\d+)/.exec('ab 12-34 cd');\
             console.log(m[0], m[1], m[2], m.index);",
        );
        assert_eq!(out, vec!["12-34 12 34 3"]);
    }

    #[test]
    fn regex_replace_with_groups() {
        let out = run(
            "console.log('a1 b22'.replace(/(\\d+)/g, '[$1]'));\
             console.log('x=5,y=7'.replace(/(\\w+)=(\\d+)/g, function(k, a, b){ return b + '<-' + a; }));",
        );
        assert_eq!(out[0], "a[1] b[22]");
        assert_eq!(out[1], "5<-x,7<-y");
    }

    #[test]
    fn promise_then_is_a_microtask() {
        let out = run(
            "console.log('a'); Promise.resolve(1).then(function(v){ console.log('b' + v); }); console.log('c');",
        );
        assert_eq!(out, vec!["a", "c", "b1"]);
    }

    #[test]
    fn promise_chain_sees_previous_result() {
        let out = run(
            "Promise.resolve(2).then(function(x){ return x * 3; }).then(function(y){ console.log(y); });",
        );
        assert_eq!(out, vec!["6"]);
    }

    #[test]
    fn events_run_capture_then_target_then_bubble() {
        let mut h = NullHost { log: Vec::new() };
        {
            let mut it = Interp::new(&mut h);
            it.run_script(
                "function cap(e){ console.log('cap-root'); }\
                 function bub(e){ console.log('bubble-root'); }\
                 function tgt(e){ console.log('target'); }",
            );
            let grab = |it: &Interp, n: &str| match it.globals.get(n) {
                Some(Value::Func(f)) => f,
                _ => panic!("拿不到函数 {n}"),
            };
            it.listeners.push(Listener { node: 1, event: "click".into(), func: grab(&it, "cap"), capture: true });
            it.listeners.push(Listener { node: 1, event: "click".into(), func: grab(&it, "bub"), capture: false });
            it.listeners.push(Listener { node: 5, event: "click".into(), func: grab(&it, "tgt"), capture: false });
            // 路径：目标 5 → 父 3 → 根 1
            it.dispatch(5, "click", &[5, 3, 1]);
        }
        assert_eq!(h.log, vec!["cap-root", "target", "bubble-root"]);
    }

    #[test]
    fn stop_propagation_halts_bubbling() {
        let mut h = NullHost { log: Vec::new() };
        {
            let mut it = Interp::new(&mut h);
            it.run_script(
                "function bub(e){ console.log('bubble-root'); }\
                 function tgt(e){ console.log('target'); e.stopPropagation(); }",
            );
            let grab = |it: &Interp, n: &str| match it.globals.get(n) {
                Some(Value::Func(f)) => f,
                _ => panic!("拿不到函数 {n}"),
            };
            it.listeners.push(Listener { node: 1, event: "click".into(), func: grab(&it, "bub"), capture: false });
            it.listeners.push(Listener { node: 5, event: "click".into(), func: grab(&it, "tgt"), capture: false });
            it.dispatch(5, "click", &[5, 3, 1]);
        }
        assert_eq!(h.log, vec!["target"]);
    }

    #[test]
    fn prevent_default_is_visible() {
        let mut h = NullHost { log: Vec::new() };
        {
            let mut it = Interp::new(&mut h);
            it.run_script(
                "function tgt(e){ e.preventDefault(); console.log(e.defaultPrevented); }",
            );
            let f = match it.globals.get("tgt") {
                Some(Value::Func(f)) => f,
                _ => panic!("拿不到函数"),
            };
            it.listeners.push(Listener { node: 5, event: "click".into(), func: f, capture: false });
            it.dispatch(5, "click", &[5]);
        }
        assert_eq!(h.log, vec!["true"]);
    }

    #[test]
    fn while_break_continue() {
        let out = run(
            "let i = 0; let n = 0; while (true) { i++; if (i > 10) break; if (i % 2 == 0) continue; n++; } console.log(n);",
        );
        assert_eq!(out, vec!["5"]);
    }
}

// --------------------------------------------------------------- Promise 拆包

/// 把 Promise 拆成值；非 Promise 原样返回
pub fn unwrap_promise(v: &Value) -> Value {
    if let Value::Obj(rc) = v {
        let b = rc.borrow();
        if matches!(b.props.get("__promise"), Some(Value::Bool(true))) {
            return b.props.get("__value").cloned().unwrap_or(Value::Undef);
        }
    }
    v.clone()
}

fn escape_literal(s: &str) -> String {
    let mut out = String::new();
    for c in s.chars() {
        if "\\.^$|?*+()[]{}".contains(c) {
            out.push('\\');
        }
        out.push(c);
    }
    out
}

// --------------------------------------------------------------- 正则引擎

/// 极简回溯正则：字面量、`.`、字符类、`\d\w\s`、量词 `* + ? {n,m}`、
/// 分支 `|`、分组 `()`、锚点 `^ $`、标志 i/g/s。
mod re {
    #[derive(Debug, Clone)]
    enum Node {
        Char(char),
        Any,
        Class(Vec<(char, char)>, bool),
        Start,
        End,
        /// 捕获组：组号（按 `(` 出现顺序从 0 计）+ 子表达式
        Group(usize, Vec<Node>),
        Alt(Vec<Vec<Node>>),
        Star(Box<Node>, bool),
        Plus(Box<Node>, bool),
        Opt(Box<Node>, bool),
        Repeat(Box<Node>, usize, Option<usize>, bool),
    }

    struct P<'a> {
        c: &'a [char],
        i: usize,
        icase: bool,
        /// 已分配的捕获组数，用来给 `(` 编号
        ng: usize,
    }

    impl<'a> P<'a> {
        fn peek(&self) -> Option<char> {
            self.c.get(self.i).copied()
        }
        fn alt(&mut self) -> Vec<Node> {
            let mut branches = vec![self.seq()];
            while self.peek() == Some('|') {
                self.i += 1;
                branches.push(self.seq());
            }
            if branches.len() == 1 {
                branches.pop().unwrap_or_default()
            } else {
                vec![Node::Alt(branches)]
            }
        }
        fn seq(&mut self) -> Vec<Node> {
            let mut out = Vec::new();
            while let Some(ch) = self.peek() {
                if ch == '|' || ch == ')' {
                    break;
                }
                let atom = match self.atom() {
                    Some(a) => a,
                    None => break,
                };
                let atom = self.quant(atom);
                out.push(atom);
            }
            out
        }
        fn quant(&mut self, atom: Node) -> Node {
            match self.peek() {
                Some('*') => {
                    self.i += 1;
                    let g = self.eat('?');
                    Node::Star(Box::new(atom), !g)
                }
                Some('+') => {
                    self.i += 1;
                    let g = self.eat('?');
                    Node::Plus(Box::new(atom), !g)
                }
                Some('?') => {
                    self.i += 1;
                    let g = self.eat('?');
                    Node::Opt(Box::new(atom), !g)
                }
                Some('{') => {
                    let save = self.i;
                    self.i += 1;
                    let mut n = String::new();
                    while let Some(c) = self.peek() {
                        if c.is_ascii_digit() {
                            n.push(c);
                            self.i += 1;
                        } else {
                            break;
                        }
                    }
                    let min: usize = n.parse().unwrap_or(0);
                    let max = if self.peek() == Some(',') {
                        self.i += 1;
                        let mut m = String::new();
                        while let Some(c) = self.peek() {
                            if c.is_ascii_digit() {
                                m.push(c);
                                self.i += 1;
                            } else {
                                break;
                            }
                        }
                        if m.is_empty() {
                            None
                        } else {
                            Some(m.parse().unwrap_or(min))
                        }
                    } else {
                        Some(min)
                    };
                    if self.peek() != Some('}') {
                        self.i = save;
                        atom
                    } else {
                        self.i += 1;
                        let g = self.eat('?');
                        Node::Repeat(Box::new(atom), min, max, !g)
                    }
                }
                _ => atom,
            }
        }
        fn eat(&mut self, ch: char) -> bool {
            if self.peek() == Some(ch) {
                self.i += 1;
                true
            } else {
                false
            }
        }
        fn atom(&mut self) -> Option<Node> {
            let ch = self.peek()?;
            self.i += 1;
            Some(match ch {
                '.' => Node::Any,
                '^' => Node::Start,
                '$' => Node::End,
                '(' => {
                    // (?: ...) 视同普通分组
                    if self.peek() == Some('?') {
                        self.i += 1;
                        if self.peek() == Some(':') {
                            self.i += 1;
                        }
                    }
                    let idx = self.ng;
                    self.ng += 1;
                    let inner = self.alt();
                    self.eat(')');
                    Node::Group(idx, inner)
                }
                '[' => {
                    let mut neg = false;
                    if self.peek() == Some('^') {
                        neg = true;
                        self.i += 1;
                    }
                    let mut ranges = Vec::new();
                    let mut first = true;
                    while let Some(c) = self.peek() {
                        if c == ']' && !first {
                            self.i += 1;
                            break;
                        }
                        first = false;
                        self.i += 1;
                        if c == '\\' {
                            if let Some(e) = self.peek() {
                                self.i += 1;
                                ranges.extend(escape_class(e));
                            }
                            continue;
                        }
                        if self.peek() == Some('-') {
                            let save = self.i;
                            self.i += 1;
                            match self.peek() {
                                Some(hi) if hi != ']' => {
                                    self.i += 1;
                                    ranges.push((c, hi));
                                    continue;
                                }
                                _ => {
                                    self.i = save;
                                }
                            }
                        }
                        ranges.push((c, c));
                    }
                    Node::Class(ranges, neg)
                }
                '\\' => {
                    let e = self.peek()?;
                    self.i += 1;
                    match e {
                        'd' | 'D' | 'w' | 'W' | 's' | 'S' => {
                            let (r, neg) = shortcut(e);
                            Node::Class(r, neg)
                        }
                        'b' => Node::Start, // 词边界简化：不做断言
                        'B' => Node::End,
                        'n' => Node::Char('\n'),
                        't' => Node::Char('\t'),
                        'r' => Node::Char('\r'),
                        other => Node::Char(other),
                    }
                }
                other => Node::Char(other),
            })
        }
    }

    fn shortcut(c: char) -> (Vec<(char, char)>, bool) {
        match c {
            'd' => (vec![('0', '9')], false),
            'D' => (vec![('0', '9')], true),
            'w' => (vec![('a', 'z'), ('A', 'Z'), ('0', '9'), ('_', '_')], false),
            'W' => (vec![('a', 'z'), ('A', 'Z'), ('0', '9'), ('_', '_')], true),
            's' => (vec![(' ', ' '), ('\t', '\t'), ('\n', '\n'), ('\r', '\r')], false),
            _ => (vec![(' ', ' '), ('\t', '\t'), ('\n', '\n'), ('\r', '\r')], true),
        }
    }

    fn escape_class(c: char) -> Vec<(char, char)> {
        match c {
            'd' => vec![('0', '9')],
            'w' => vec![('a', 'z'), ('A', 'Z'), ('0', '9'), ('_', '_')],
            's' => vec![(' ', ' '), ('\t', '\t'), ('\n', '\n'), ('\r', '\r')],
            other => vec![(other, other)],
        }
    }

    fn in_class(ch: char, ranges: &[(char, char)], icase: bool) -> bool {
        let mut hit = ranges.iter().any(|(a, b)| ch >= *a && ch <= *b);
        if !hit && icase {
            let lo = ch.to_ascii_lowercase();
            let up = ch.to_ascii_uppercase();
            hit = ranges.iter().any(|(a, b)| {
                (lo >= *a && lo <= *b) || (up >= *a && up <= *b)
            });
        }
        hit
    }

    fn ends(n: &Node, pos: usize, t: &[char], icase: bool, dotall: bool) -> Vec<usize> {
        match n {
            Node::Char(c) => {
                if pos < t.len() && (t[pos] == *c || (icase && t[pos].eq_ignore_ascii_case(c))) {
                    vec![pos + 1]
                } else {
                    Vec::new()
                }
            }
            Node::Any => {
                if pos < t.len() && (dotall || t[pos] != '\n') {
                    vec![pos + 1]
                } else {
                    Vec::new()
                }
            }
            Node::Class(r, neg) => {
                if pos < t.len() && (in_class(t[pos], r, icase) != *neg) {
                    vec![pos + 1]
                } else {
                    Vec::new()
                }
            }
            Node::Start => {
                if pos == 0 {
                    vec![pos]
                } else {
                    Vec::new()
                }
            }
            Node::End => {
                if pos == t.len() {
                    vec![pos]
                } else {
                    Vec::new()
                }
            }
            Node::Group(_, v) => seq(v, pos, t, icase, dotall),
            Node::Alt(bs) => {
                let mut out = Vec::new();
                for b in bs {
                    out.extend(seq(b, pos, t, icase, dotall));
                }
                out
            }
            Node::Star(inner, greedy) => rep(inner, pos, t, icase, dotall, 0, None, *greedy),
            Node::Plus(inner, greedy) => rep(inner, pos, t, icase, dotall, 1, None, *greedy),
            Node::Opt(inner, greedy) => rep(inner, pos, t, icase, dotall, 0, Some(1), *greedy),
            Node::Repeat(inner, min, max, greedy) => {
                rep(inner, pos, t, icase, dotall, *min, *max, *greedy)
            }
        }
    }

    fn rep(
        inner: &Node,
        pos: usize,
        t: &[char],
        icase: bool,
        dotall: bool,
        min: usize,
        max: Option<usize>,
        greedy: bool,
    ) -> Vec<usize> {
        let cap = max.unwrap_or(64).min(256);
        let mut levels: Vec<Vec<usize>> = vec![vec![pos]];
        let mut cur = vec![pos];
        for _ in 0..cap {
            let mut next = Vec::new();
            for p in &cur {
                for e in ends(inner, *p, t, icase, dotall) {
                    if e > *p && !next.contains(&e) {
                        next.push(e);
                    }
                }
            }
            if next.is_empty() {
                break;
            }
            cur = next.clone();
            levels.push(next);
        }
        let mut out = Vec::new();
        let hi = levels.len().saturating_sub(1);
        for k in min..=hi {
            if let Some(mx) = max {
                if k > mx {
                    break;
                }
            }
            out.extend(levels[k].iter().cloned());
        }
        out.sort();
        out.dedup();
        if greedy {
            out.reverse();
        }
        out
    }

    fn seq(nodes: &[Node], pos: usize, t: &[char], icase: bool, dotall: bool) -> Vec<usize> {
        let mut cur = vec![pos];
        for n in nodes {
            let mut next = Vec::new();
            for p in &cur {
                next.extend(ends(n, *p, t, icase, dotall));
            }
            // 保序去重：贪心/非贪婪的顺序由 rep 决定，排序会破坏它
            let mut uniq: Vec<usize> = Vec::new();
            for e in next {
                if !uniq.contains(&e) {
                    uniq.push(e);
                }
            }
            if uniq.is_empty() {
                return uniq;
            }
            cur = uniq;
            if cur.len() > 4096 {
                cur.truncate(4096);
            }
        }
        cur
    }

    fn parse2(pat: &str, flags: &str) -> (Vec<Node>, bool, bool, usize) {
        let chars: Vec<char> = pat.chars().collect();
        let mut p = P {
            c: &chars,
            i: 0,
            icase: flags.contains('i'),
            ng: 0,
        };
        let ast = p.alt();
        let ng = p.ng;
        (ast, flags.contains('i'), flags.contains('s'), ng)
    }

    fn parse(pat: &str, flags: &str) -> (Vec<Node>, bool, bool) {
        let chars: Vec<char> = pat.chars().collect();
        let mut p = P {
            c: &chars,
            i: 0,
            icase: flags.contains('i'),
            ng: 0,
        };
        let ast = p.alt();
        (ast, flags.contains('i'), flags.contains('s'))
    }

    fn byte_of(text: &str, ci: usize) -> usize {
        if ci == 0 {
            return 0;
        }
        text.char_indices()
            .nth(ci)
            .map(|(b, _)| b)
            .unwrap_or(text.len())
    }

    /// 一次匹配的结果，带捕获组
    pub struct Caps {
        pub a: usize,
        pub b: usize,
        /// 每个组一个字节区间；未参与匹配的组是 None
        pub groups: Vec<Option<(usize, usize)>>,
        pub ngroups: usize,
    }

    struct M<'a> {
        t: &'a [char],
        icase: bool,
        dotall: bool,
    }

    impl<'a> M<'a> {
        /// 回溯匹配：把可能的结束位置喂给续延 `k`，`k` 返回 true 表示整条匹配成立
        fn node(
            &self,
            n: &Node,
            i: usize,
            caps: &mut Vec<Option<(usize, usize)>>,
            k: &mut dyn FnMut(usize, &mut Vec<Option<(usize, usize)>>) -> bool,
        ) -> bool {
            match n {
                Node::Char(c) => {
                    if i < self.t.len()
                        && (self.t[i] == *c || (self.icase && self.t[i].eq_ignore_ascii_case(c)))
                    {
                        k(i + 1, caps)
                    } else {
                        false
                    }
                }
                Node::Any => {
                    if i < self.t.len() && (self.dotall || self.t[i] != '\n') {
                        k(i + 1, caps)
                    } else {
                        false
                    }
                }
                Node::Class(r, neg) => {
                    if i < self.t.len() && (in_class(self.t[i], r, self.icase) != *neg) {
                        k(i + 1, caps)
                    } else {
                        false
                    }
                }
                Node::Start => {
                    if i == 0 {
                        k(i, caps)
                    } else {
                        false
                    }
                }
                Node::End => {
                    if i == self.t.len() {
                        k(i, caps)
                    } else {
                        false
                    }
                }
                Node::Group(idx, inner) => {
                    let idx = *idx;
                    let start = i;
                    let mut ok = false;
                    {
                        let mut ik = |j: usize, c2: &mut Vec<Option<(usize, usize)>>| -> bool {
                            let prev = c2[idx];
                            c2[idx] = Some((start, j));
                            if k(j, c2) {
                                true
                            } else {
                                c2[idx] = prev;
                                false
                            }
                        };
                        ok = self.seq(inner, i, caps, &mut ik);
                    }
                    ok
                }
                Node::Alt(bs) => {
                    for b in bs {
                        if self.seq(b, i, caps, k) {
                            return true;
                        }
                    }
                    false
                }
                Node::Star(inner, greedy) => self.rep(inner, i, caps, 0, 0, None, *greedy, k),
                Node::Plus(inner, greedy) => self.rep(inner, i, caps, 0, 1, None, *greedy, k),
                Node::Opt(inner, greedy) => self.rep(inner, i, caps, 0, 0, Some(1), *greedy, k),
                Node::Repeat(inner, min, max, greedy) => {
                    self.rep(inner, i, caps, 0, *min, *max, *greedy, k)
                }
            }
        }

        fn seq(
            &self,
            nodes: &[Node],
            i: usize,
            caps: &mut Vec<Option<(usize, usize)>>,
            k: &mut dyn FnMut(usize, &mut Vec<Option<(usize, usize)>>) -> bool,
        ) -> bool {
            if nodes.is_empty() {
                return k(i, caps);
            }
            let (head, rest) = nodes.split_first().unwrap();
            self.node(head, i, caps, &mut |j: usize,
                                            c2: &mut Vec<Option<(usize, usize)>>|
             -> bool { self.seq(rest, j, c2, k) })
        }

        #[allow(clippy::too_many_arguments)]
        fn rep(
            &self,
            inner: &Node,
            i: usize,
            caps: &mut Vec<Option<(usize, usize)>>,
            count: usize,
            min: usize,
            max: Option<usize>,
            greedy: bool,
            k: &mut dyn FnMut(usize, &mut Vec<Option<(usize, usize)>>) -> bool,
        ) -> bool {
            let can_more = max.map_or(true, |m| count < m);
            if greedy {
                if can_more && count < 1024 {
                    let mut ok = false;
                    {
                        let mut ik = |j: usize, c2: &mut Vec<Option<(usize, usize)>>| -> bool {
                            if j == i {
                                return false; // 空转防死循环
                            }
                            self.rep(inner, j, c2, count + 1, min, max, greedy, k)
                        };
                        ok = self.node(inner, i, caps, &mut ik);
                    }
                    if ok {
                        return true;
                    }
                }
                if count >= min {
                    k(i, caps)
                } else {
                    false
                }
            } else {
                if count >= min && k(i, caps) {
                    return true;
                }
                if can_more && count < 1024 {
                    let mut ik = |j: usize, c2: &mut Vec<Option<(usize, usize)>>| -> bool {
                        if j == i {
                            return false;
                        }
                        self.rep(inner, j, c2, count + 1, min, max, greedy, k)
                    };
                    return self.node(inner, i, caps, &mut ik);
                }
                false
            }
        }
    }

    /// 带捕获组的查找：返回第一个匹配及其各组
    pub fn find_caps(pat: &str, flags: &str, text: &str) -> Option<Caps> {
        let (ast, icase, dotall, ngroups) = parse2(pat, flags);
        let chars: Vec<char> = text.chars().collect();
        let m = M { t: &chars, icase, dotall };
        for start in 0..=chars.len() {
            let mut caps: Vec<Option<(usize, usize)>> = vec![None; ngroups];
            let mut end: Option<usize> = None;
            {
                let mut k = |j: usize, _c: &mut Vec<Option<(usize, usize)>>| -> bool {
                    end = Some(j);
                    true
                };
                if m.seq(&ast, start, &mut caps, &mut k) {
                    let e = end.unwrap_or(start);
                    let groups = caps
                        .into_iter()
                        .map(|g| g.map(|(a, b)| (byte_of(text, a), byte_of(text, b))))
                        .collect();
                    return Some(Caps {
                        a: byte_of(text, start),
                        b: byte_of(text, e),
                        groups,
                        ngroups,
                    });
                }
            }
        }
        None
    }

    /// 替换串里展开 `$1` `$&` `$$`
    pub fn expand(rep: &str, text: &str, c: &Caps) -> String {
        let mut out = String::new();
        let chars: Vec<char> = rep.chars().collect();
        let mut i = 0;
        while i < chars.len() {
            if chars[i] == '$' && i + 1 < chars.len() {
                match chars[i + 1] {
                    '$' => {
                        out.push('$');
                        i += 2;
                        continue;
                    }
                    '&' => {
                        out.push_str(&text[c.a..c.b]);
                        i += 2;
                        continue;
                    }
                    d if d.is_ascii_digit() => {
                        let n = d.to_digit(10).unwrap() as usize;
                        let gi = if n == 0 { None } else { Some(n - 1) };
                        match gi {
                            None => out.push_str(&text[c.a..c.b]),
                            Some(k) => {
                                if let Some(Some((a, b))) = c.groups.get(k) {
                                    out.push_str(&text[*a..*b]);
                                }
                            }
                        }
                        i += 2;
                        continue;
                    }
                    _ => {}
                }
            }
            out.push(chars[i]);
            i += 1;
        }
        out
    }

    /// 替换（支持 `$1` `$&` `$$`，`g` 标志决定是否替换全部）
    pub fn replace_caps(pat: &str, flags: &str, text: &str, rep: &str) -> String {
        let global = flags.contains('g');
        let mut out = String::new();
        let mut pos = 0usize;
        loop {
            let rest = &text[pos..];
            let Some(c) = find_caps(pat, flags, rest) else {
                break;
            };
            let a = pos + c.a;
            let b = pos + c.b;
            out.push_str(&text[pos..a]);
            let whole = Caps {
                a,
                b,
                groups: c
                    .groups
                    .iter()
                    .map(|g| g.map(|(x, y)| (pos + x, pos + y)))
                    .collect(),
                ngroups: c.ngroups,
            };
            out.push_str(&expand(rep, text, &whole));
            pos = b;
            if a == b {
                if pos >= text.len() {
                    break;
                }
                let l = text[pos..].chars().next().map(|ch| ch.len_utf8()).unwrap_or(1);
                out.push_str(&text[pos..pos + l]);
                pos += l;
            }
            if !global {
                break;
            }
            if pos > text.len() {
                break;
            }
        }
        out.push_str(&text[pos.min(text.len())..]);
        out
    }

    /// 找到第一处匹配，返回字节区间
    pub fn find(pat: &str, flags: &str, text: &str) -> Option<(usize, usize)> {
        if pat.is_empty() {
            return Some((0, 0));
        }
        let (ast, icase, dotall) = parse(pat, flags);
        let chars: Vec<char> = text.chars().collect();
        for start in 0..=chars.len() {
            let e = seq(&ast, start, &chars, icase, dotall);
            if let Some(end) = e.first() {
                return Some((byte_of(text, start), byte_of(text, *end)));
            }
        }
        None
    }

    pub fn find_all(pat: &str, flags: &str, text: &str) -> Vec<(usize, usize)> {
        let (ast, icase, dotall) = parse(pat, flags);
        let chars: Vec<char> = text.chars().collect();
        let mut out = Vec::new();
        let mut start = 0usize;
        while start <= chars.len() {
            let mut hit = None;
            for s in start..=chars.len() {
                if let Some(end) = seq(&ast, s, &chars, icase, dotall).first() {
                    hit = Some((s, *end));
                    break;
                }
            }
            match hit {
                Some((s, e)) => {
                    out.push((byte_of(text, s), byte_of(text, e)));
                    start = if e > s { e } else { s + 1 };
                }
                None => break,
            }
            if out.len() > 1024 {
                break;
            }
        }
        out
    }

    pub fn replace_first(pat: &str, flags: &str, text: &str, rep: &str) -> String {
        match find(pat, flags, text) {
            Some((a, b)) => format!("{}{}{}", &text[..a], rep, &text[b..]),
            None => text.to_string(),
        }
    }

    pub fn replace_all(pat: &str, flags: &str, text: &str, rep: &str) -> String {
        let hits = find_all(pat, flags, text);
        if hits.is_empty() {
            return text.to_string();
        }
        let mut out = String::new();
        let mut last = 0usize;
        for (a, b) in hits {
            out.push_str(&text[last..a]);
            out.push_str(rep);
            last = b;
        }
        out.push_str(&text[last..]);
        out
    }
}

// --------------------------------------------------------------- JSON

/// 把 JSON 文本转成 JS 值；解析失败时返回 undefined
fn json_parse(src: &str) -> Value {
    fn skip(c: &[char], i: &mut usize) {
        while *i < c.len() && c[*i].is_whitespace() {
            *i += 1;
        }
    }
    fn val(c: &[char], i: &mut usize) -> Value {
        skip(c, i);
        let Some(ch) = c.get(*i).copied() else {
            return Value::Undef;
        };
        match ch {
            '{' => {
                *i += 1;
                let mut h = HashMap::new();
                loop {
                    skip(c, i);
                    match c.get(*i).copied() {
                        Some('}') => {
                            *i += 1;
                            break;
                        }
                        Some('"') => {
                            let k = str_(c, i);
                            skip(c, i);
                            if c.get(*i) == Some(&':') {
                                *i += 1;
                            }
                            let v = val(c, i);
                            h.insert(k, v);
                            skip(c, i);
                            if c.get(*i) == Some(&',') {
                                *i += 1;
                            }
                        }
                        _ => break,
                    }
                }
                Value::Obj(Rc::new(RefCell::new(Obj {
                    props: h,
                    kind: ObjKind::Plain,
                })))
            }
            '[' => {
                *i += 1;
                let mut h = HashMap::new();
                let mut n = 0usize;
                loop {
                    skip(c, i);
                    match c.get(*i).copied() {
                        Some(']') => {
                            *i += 1;
                            break;
                        }
                        None => break,
                        _ => {
                            let v = val(c, i);
                            h.insert(n.to_string(), v);
                            n += 1;
                            skip(c, i);
                            if c.get(*i) == Some(&',') {
                                *i += 1;
                            }
                        }
                    }
                }
                h.insert("length".into(), Value::Num(n as f64));
                Value::Obj(Rc::new(RefCell::new(Obj {
                    props: h,
                    kind: ObjKind::Arr,
                })))
            }
            '"' => Value::str(str_(c, i)),
            't' => {
                *i += 4;
                Value::Bool(true)
            }
            'f' => {
                *i += 5;
                Value::Bool(false)
            }
            'n' => {
                *i += 4;
                Value::Null
            }
            _ => {
                let st = *i;
                while *i < c.len()
                    && (c[*i].is_ascii_digit()
                        || c[*i] == '-'
                        || c[*i] == '+'
                        || c[*i] == '.'
                        || c[*i] == 'e'
                        || c[*i] == 'E')
                {
                    *i += 1;
                }
                let s: String = c[st..*i].iter().collect();
                Value::Num(s.parse().unwrap_or(0.0))
            }
        }
    }
    fn str_(c: &[char], i: &mut usize) -> String {
        *i += 1;
        let mut out = String::new();
        while *i < c.len() {
            let ch = c[*i];
            *i += 1;
            match ch {
                '"' => break,
                '\\' => {
                    if *i < c.len() {
                        let e = c[*i];
                        *i += 1;
                        match e {
                            'n' => out.push('\n'),
                            't' => out.push('\t'),
                            'r' => out.push('\r'),
                            'b' => out.push('\u{8}'),
                            'f' => out.push('\u{c}'),
                            'u' => {
                                let mut hex = String::new();
                                for _ in 0..4 {
                                    if *i < c.len() {
                                        hex.push(c[*i]);
                                        *i += 1;
                                    }
                                }
                                if let Ok(cp) = u32::from_str_radix(&hex, 16) {
                                    if let Some(ch) = char::from_u32(cp) {
                                        out.push(ch);
                                    }
                                }
                            }
                            other => out.push(other),
                        }
                    }
                }
                other => out.push(other),
            }
        }
        out
    }
    let chars: Vec<char> = src.chars().collect();
    let mut i = 0usize;
    let v = val(&chars, &mut i);
    v
}

#[cfg(test)]
mod js_more_tests {
    use super::*;

    struct H(Vec<String>);
    impl JsHost for H {
        fn select(&mut self, _s: &str) -> Vec<usize> {
            vec![]
        }
        fn get_attr(&self, _n: usize, _k: &str) -> Option<String> {
            None
        }
        fn set_attr(&mut self, _n: usize, _k: &str, _v: &str) {}
        fn get_text(&self, _n: usize) -> String {
            String::new()
        }
        fn set_text(&mut self, _n: usize, _t: &str) {}
        fn set_html(&mut self, _n: usize, _h: &str) {}
        fn style_set(&mut self, _n: usize, _p: &str, _v: &str) {}
        fn style_get(&self, _n: usize, _p: &str) -> String {
            String::new()
        }
        fn tag(&self, _n: usize) -> String {
            "div".into()
        }
        fn log(&mut self, msg: &str) {
            self.0.push(msg.to_string());
        }
        fn fail(&mut self, msg: &str) {
            self.0.push(format!("ERR {msg}"));
        }
    }

    fn run(src: &str) -> Vec<String> {
        let mut h = H(Vec::new());
        {
            let mut it = Interp::new(&mut h);
            it.run_script(src);
        }
        h.0
    }

    #[test]
    fn classes_and_prototypes() {
        let out = run(
            "class Shape { constructor(name){ this.name = name; } describe(){ return 'shape:' + this.name; } }
             class Circle extends Shape { constructor(r){ super(); this.r = r; } area(){ return 3 * this.r * this.r; } }
             let c = new Circle(2);
             console.log(typeof c.describe);
             console.log(typeof c.area);
             console.log(c instanceof Circle);
             console.log(typeof c);
             ",
        );
        assert_eq!(out, vec!["function", "function", "true", "object"]);
        let out2 = run(
            "class P { constructor(x){ this.x = x; } twice(){ return this.x * 2; } }
             let p = new P(21); console.log(p.twice());",
        );
        assert_eq!(out2, vec!["42"]);
    }

    #[test]
    fn try_catch_throw() {
        let out = run(
            "function boom(){ throw 'bad'; }
             let r = 'none';
             try { boom(); r = 'no'; } catch (e) { r = 'caught:' + e; } finally { r = r + '!'; }
             console.log(r);",
        );
        assert_eq!(out, vec!["caught:bad!"]);
    }

    #[test]
    fn regex_literal() {
        let out = run(
            "let re = /a(b+)c/;
             console.log(re.test('xxabbbcyy'));
             console.log('a1b2c3'.match(/\\d/g).join(','));
             console.log('hello world'.replace(/o/g, '0'));
             console.log('abc'.search(/c/));",
        );
        assert_eq!(out, vec!["true", "1,2,3", "hell0 w0rld", "2"]);
    }

    #[test]
    fn promise_and_await() {
        let out = run(
            "async function f(){ return 7; }
             let v = Promise.resolve(3).then(function(x){ return x * 2; });
             console.log(await v);
             let all = await Promise.all([1, 2]);
             console.log(all.length);",
        );
        assert_eq!(out, vec!["6", "2"]);
    }

    #[test]
    fn arrow_functions() {
        let out = run(
            "let add = (a, b) => a + b;
             let sq = x => x * x;
             console.log(add(2, 3));
             console.log([1,2,3].map);
             console.log(sq(4));",
        );
        assert_eq!(out, vec!["5", "undefined", "16"]);
    }

    #[test]
    fn regex_quantifiers_are_greedy() {
        // 同一位置取最远结束：\d+ 贪婪、a.*c 贪婪、a.*?c 非贪婪、a{2} 计数
        let out = run(
            "console.log('a1b22c333'.match(/\\d+/g).join('|'));
             console.log(/a.*c/.exec('axcxc')[0]);
             console.log(/a.*?c/.exec('axcxc')[0]);
             console.log('aaa'.replace(/a{2}/, 'b'));",
        );
        assert_eq!(out[0], "1|22|333");
        assert_eq!(out[1], "axcxc");
        assert_eq!(out[2], "axc");
        assert_eq!(out[3], "ba");
    }
}
