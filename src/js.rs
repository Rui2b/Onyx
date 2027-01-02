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
    /// P7：WebGL 上下文：绑定的节点 id + 软件光栅器
    WebGL(usize, Rc<RefCell<crate::webgl::WebGl>>),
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
    /// 函数对象上的扩展属性（displayName / default / __esModule 等）
    pub props: std::cell::RefCell<HashMap<String, Value>>,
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
    /// 模板字符串原文（含 ${...}）
    Template(String),
    Eof,
}

fn scan_tpl_body(chars: &[char], i: &mut usize, out: &mut String) {
    let len = chars.len();
    while *i < len {
        let c = chars[*i];
        if c == '\\' {
            out.push(c);
            *i += 1;
            if *i < len {
                out.push(chars[*i]);
                *i += 1;
            }
            continue;
        }
        if c == '`' {
            *i += 1;
            return;
        }
        if c == '$' && *i + 1 < len && chars[*i + 1] == '{' {
            out.push_str("${");
            *i += 2;
            let mut depth = 1i32;
            while *i < len && depth > 0 {
                let d = chars[*i];
                if d == '\\' {
                    out.push(d);
                    *i += 1;
                    if *i < len { out.push(chars[*i]); *i += 1; }
                    continue;
                }
                if d == '`' {
                    out.push('`');
                    *i += 1;
                    scan_tpl_body(chars, i, out);
                    out.push('`');
                    continue;
                }
                if d == '"' || d == '\'' {
                    out.push(d);
                    *i += 1;
                    while *i < len && chars[*i] != d {
                        if chars[*i] == '\\' { out.push(chars[*i]); *i += 1; }
                        if *i < len { out.push(chars[*i]); *i += 1; }
                    }
                    if *i < len { out.push(chars[*i]); *i += 1; }
                    continue;
                }
                if d == '{' { depth += 1; }
                if d == '}' { depth -= 1; }
                out.push(d);
                *i += 1;
            }
            continue;
        }
        out.push(c);
        *i += 1;
    }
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
                let mut in_class = false;
                while i < chars.len() {
                    let ch = chars[i];
                    if ch == '\\' && i + 1 < chars.len() {
                        pat.push(ch);
                        pat.push(chars[i + 1]);
                        i += 2;
                        continue;
                    }
                    if ch == '[' && !in_class {
                        in_class = true;
                    } else if ch == ']' && in_class {
                        in_class = false;
                    }
                    if ch == '/' && !in_class {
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
        if c == '0' && i + 1 < chars.len() && matches!(chars[i + 1], 'x' | 'X' | 'b' | 'B' | 'o' | 'O') {
            let radix = match chars[i + 1] {
                'x' | 'X' => 16,
                'b' | 'B' => 2,
                _ => 8,
            };
            i += 2;
            let st = i;
            let mut digits = String::new();
            while i < chars.len() && (chars[i].is_digit(radix) || chars[i] == '_') {
                if chars[i] != '_' { digits.push(chars[i]); }
                i += 1;
            }
            let _ = st;
            let val = i64::from_str_radix(&digits, radix).map_err(|_| format!("非法数字 0x{digits}"))?;
            out.push(Tok::Num(val as f64));
            continue;
        }
        if c.is_ascii_digit() || (c == '.' && i + 1 < chars.len() && chars[i + 1].is_ascii_digit()) {
            let st = i;
            while i < chars.len() && chars[i].is_ascii_digit() {
                i += 1;
            }
            // 小数点只能出现一次；`1..toString()` 的情形下只吃掉第一个点
            if i < chars.len() && chars[i] == '.' {
                i += 1;
                while i < chars.len() && chars[i].is_ascii_digit() {
                    i += 1;
                }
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
        if c == '`' {
            i += 1;
            let mut content = String::new();
            scan_tpl_body(&chars, &mut i, &mut content);
            out.push(Tok::Template(content));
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
        let four: String = chars[i..(i + 4).min(chars.len())].iter().collect();
        if four == ">>>=" {
            out.push(Tok::Punct(four));
            i += 4;
            continue;
        }
        let three: String = chars[i..(i + 3).min(chars.len())].iter().collect();
        if three == "===" || three == "!==" || three == "..." || three == ">>>" || three == "<<=" || three == ">>=" || three == "??=" {
            out.push(Tok::Punct(three));
            i += 3;
            continue;
        }
        let two: String = chars[i..(i + 2).min(chars.len())].iter().collect();
        if [
            "==", "!=", "<=", ">=", "&&", "||", "??", "++", "--", "+=", "-=", "*=", "/=", "%=", "=>",
            "?.", "&=", "|=", "^=", "<<", ">>",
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

fn with_prologue(mut prologue: Vec<Stmt>, mut body: Vec<Stmt>) -> Vec<Stmt> {
    if prologue.is_empty() {
        return body;
    }
    prologue.append(&mut body);
    prologue
}

#[derive(Debug, Clone)]
pub enum Stmt {
    Var(Vec<(String, Option<Expr>)>, bool),
    /// 解构声明：`let {a, b:c} = init` / `let [x, y] = init`（首项是临时变量名）
    Pat(String, Vec<(String, Expr)>, Expr),
    /// 同一作用域里顺序执行的多个声明（混合普通声明与解构声明）
    Multi(Vec<Stmt>),
    /// switch (disc) { case x: ... default: ... }
    Switch(Expr, Vec<(Option<Expr>, Vec<Stmt>)>),
    /// do { ... } while (cond)
    DoWhile(Box<Stmt>, Expr),
    FnDecl(String, Vec<String>, Vec<Stmt>, bool),
    If(Expr, Box<Stmt>, Option<Box<Stmt>>),
    While(Expr, Box<Stmt>),
    For(bool, Option<Box<Stmt>>, Option<Expr>, Option<Expr>, Box<Stmt>),
    /// `for (const a of x)` / `for (const k in o)`；`vars` 支持 `[k, v]` 两元解构
    ForIn(Vec<String>, Expr, Box<Stmt>, bool),
    Block(Vec<Stmt>),
    Return(Option<Expr>),
    Break(Option<String>),
    Continue,
    Expr(Expr),
    Empty,
    /// class 声明（也允许写成表达式，这里只做声明形式）
    Class(ClassDecl),
    /// try { } catch (e) { } finally { }
    Try(Box<Stmt>, Option<(String, Vec<Stmt>)>, Option<Box<Stmt>>),
    /// throw expr
    Throw(Expr),
    /// label: stmt
    Labeled(String, Box<Stmt>),
}

#[derive(Debug, Clone)]
pub struct ClassDecl {
    pub name: String,
    pub parent: Option<Expr>,
    pub ctor_params: Vec<String>,
    pub ctor_body: Vec<Stmt>,
    pub methods: Vec<(String, Vec<String>, Vec<Stmt>)>,
    pub statics: Vec<(String, Vec<String>, Vec<Stmt>)>,
    pub static_blocks: Vec<Vec<Stmt>>,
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
    /// 带计算键的对象字面量：{[expr]: value}
    ObjectDyn(Vec<(Expr, Expr)>),
    /// 展开参数/数组元素：...expr
    Spread(Box<Expr>),
    Unary(String, Box<Expr>),
    Binary(String, Box<Expr>, Box<Expr>),
    Logical(String, Box<Expr>, Box<Expr>),
    Assign(String, Box<Expr>, Box<Expr>),
    Call(Box<Expr>, Vec<Expr>),
    Member(Box<Expr>, Box<Expr>),
    OptMember(Box<Expr>, Box<Expr>),
    OptCall(Box<Expr>, Vec<Expr>),
    Postfix(String, Box<Expr>),
    Ternary(Box<Expr>, Box<Expr>, Box<Expr>),
    FnExpr(Option<String>, Vec<String>, Vec<Stmt>, bool),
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

    fn binding_pat(&mut self, base: Expr, out: &mut Vec<(String, Expr)>) -> Result<(), String> {
        if self.eat_punct("{") {
            while !self.at_punct("}") {
                if self.eat_punct("...") {
                    let local = self.ident()?;
                    out.push((local, base.clone()));
                } else {
                    let key = match self.peek().clone() {
                        Tok::Str(s) => { self.pos += 1; s }
                        Tok::Num(n) => { self.pos += 1; if n.fract() == 0.0 { format!("{}", n as i64) } else { n.to_string() } }
                        _ => self.ident()?,
                    };
                    let mut val = Expr::Member(Box::new(base.clone()), Box::new(Expr::Str(key.clone())));
                    if self.eat_punct(":") {
                        self.binding_pat(val.clone(), out)?;
                    } else {
                        if self.eat_punct("=") {
                            let def = self.assign_expr()?;
                            val = Expr::Ternary(
                                Box::new(Expr::Binary("===".into(), Box::new(val.clone()), Box::new(Expr::Ident("undefined".into())))),
                                Box::new(def), Box::new(val),
                            );
                        }
                        out.push((key, val));
                    }
                }
                if !self.eat_punct(",") { break; }
            }
            self.expect_punct("}")?;
        } else if self.eat_punct("[") {
            let mut ei = 0usize;
            while !self.at_punct("]") {
                if self.eat_punct(",") { ei += 1; continue; }
                let mut val = Expr::Member(Box::new(base.clone()), Box::new(Expr::Num(ei as f64)));
                if self.eat_punct("...") {
                    let local = self.ident()?;
                    out.push((local, base.clone()));
                } else if self.at_punct("{") || self.at_punct("[") {
                    self.binding_pat(val.clone(), out)?;
                } else {
                    let local = self.ident()?;
                    if self.eat_punct("=") {
                        let def = self.assign_expr()?;
                        val = Expr::Ternary(
                            Box::new(Expr::Binary("===".into(), Box::new(val.clone()), Box::new(Expr::Ident("undefined".into())))),
                            Box::new(def), Box::new(val),
                        );
                    }
                    out.push((local, val));
                }
                ei += 1;
                if !self.eat_punct(",") { break; }
            }
            self.expect_punct("]")?;
        } else {
            let local = self.ident()?;
            let mut val = base;
            if self.eat_punct("=") {
                let def = self.assign_expr()?;
                val = Expr::Ternary(
                    Box::new(Expr::Binary("===".into(), Box::new(val.clone()), Box::new(Expr::Ident("undefined".into())))),
                    Box::new(def), Box::new(val),
                );
            }
            out.push((local, val));
        }
        Ok(())
    }

    fn stmt(&mut self) -> Result<Stmt, String> {
        if self.eat_punct(";") {
            return Ok(Stmt::Empty);
        }
        if self.at_punct("{") {
            return Ok(Stmt::Block(self.block()?));
        }
        // 带标签的语句：label: stmt（保留标签，供 break label 使用）
        if matches!(self.peek(), Tok::Ident(_) | Tok::Kw(_))
            && matches!(self.toks.get(self.pos + 1), Some(Tok::Punct(p)) if p == ":")
        {
            let label = match self.peek().clone() { Tok::Ident(n) => n, Tok::Kw(k) => k.to_string(), _ => String::new() };
            self.pos += 2;
            let inner = self.stmt()?;
            return Ok(Stmt::Labeled(label, Box::new(inner)));
        }
        let decl_is_var = self.at_kw("var");
        if self.eat_kw("var") || self.eat_kw("let") || self.eat_kw("const") {
            let mut decls: Vec<Stmt> = Vec::new();
            loop {
                if self.at_punct("{") || self.at_punct("[") {
                    let tmp = format!("__pat{}", self.pos);
                    let mut assigns = Vec::new();
                    self.binding_pat(Expr::Ident(tmp.clone()), &mut assigns)?;
                    self.expect_punct("=")?;
                    let init = self.assign_expr()?;
                    decls.push(Stmt::Pat(tmp, assigns, init));
                } else {
                    let name = self.ident()?;
                    let init = if self.eat_punct("=") {
                        Some(self.assign_expr()?)
                    } else {
                        None
                    };
                    decls.push(Stmt::Var(vec![(name, init)], decl_is_var));
                }
                if !self.eat_punct(",") {
                    break;
                }
            }
            self.eat_punct(";");
            if decls.len() == 1 {
                return Ok(decls.pop().unwrap());
            }
            return Ok(Stmt::Multi(decls));
        }
        if self.eat_kw("function") {
            let name = self.ident()?;
            let (params, prologue) = self.params_ext()?;
            let body = with_prologue(prologue, self.block()?);
            return Ok(Stmt::FnDecl(name, params, body, false));
        }
        if self.eat_kw("class") {
            let name = self.ident()?;
            let parent = if self.eat_kw("extends") {
                let mut pe = Expr::Ident(self.ident()?);
                while self.eat_punct(".") {
                    let seg = self.ident()?;
                    pe = Expr::Member(Box::new(pe), Box::new(Expr::Str(seg)));
                }
                Some(pe)
            } else {
                None
            };
            self.expect_punct("{")?;
            let mut ctor_params: Vec<String> = Vec::new();
            let mut ctor_body: Vec<Stmt> = Vec::new();
            let mut methods: Vec<(String, Vec<String>, Vec<Stmt>)> = Vec::new();
            let mut statics: Vec<(String, Vec<String>, Vec<Stmt>)> = Vec::new();
            let mut static_blocks: Vec<Vec<Stmt>> = Vec::new();
            while !self.at_punct("}") {
                if matches!(self.peek(), Tok::Eof) {
                    return Err("语法错误：class 体未闭合".into());
                }
                // static 只有在后面不是 ( 或 = 时才是修饰符（方法名也可以叫 static）
                let is_static = self.at_kw("static")
                    && !matches!(self.toks.get(self.pos + 1), Some(Tok::Punct(p)) if p == "(" || p == "=" || p == ";");
                if is_static {
                    self.pos += 1;
                    if self.at_punct("{") {
                        static_blocks.push(self.block()?);
                        continue;
                    }
                }
                // get/set 仅在后面跟方法名时作为访问器前缀；get() 本身也是合法方法名
                let accessor_prefix = (self.at_kw("get") || self.at_kw("set") || self.at_kw("async")) && match self.toks.get(self.pos + 1) {
                    None => false,
                    Some(Tok::Punct(p)) => !matches!(p.as_str(), "(" | "=" | ";" | "}"),
                    Some(_) => true,
                };
                if accessor_prefix {
                    self.pos += 1;
                }
                let mname = self.ident()?;
                let (params, prologue) = self.params_ext()?;
                let body = with_prologue(prologue, self.block()?);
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
                static_blocks,
            }));
        }
        if self.eat_kw("do") {
            let body = self.stmt()?;
            if !self.eat_kw("while") {
                return Err(format!("语法错误：do 语句缺少 while，实际 {:?}", self.peek()));
            }
            self.expect_punct("(")?;
            let cond = self.expr()?;
            self.expect_punct(")")?;
            self.eat_punct(";");
            return Ok(Stmt::DoWhile(Box::new(body), cond));
        }
        if self.eat_kw("switch") {
            self.expect_punct("(")?;
            let disc = self.expr()?;
            self.expect_punct(")")?;
            self.expect_punct("{")?;
            let mut cases: Vec<(Option<Expr>, Vec<Stmt>)> = Vec::new();
            while !self.at_punct("}") {
                if matches!(self.peek(), Tok::Eof) {
                    return Err("语法错误：switch 未闭合".into());
                }
                let test = if self.eat_kw("case") {
                    let e = self.expr()?;
                    self.expect_punct(":")?;
                    Some(e)
                } else if self.eat_kw("default") {
                    self.expect_punct(":")?;
                    None
                } else {
                    return Err(format!("语法错误：switch 中出现意外记号 {:?}", self.peek()));
                };
                let mut body = Vec::new();
                while !self.at_punct("}") && !self.at_kw("case") && !self.at_kw("default") {
                    if matches!(self.peek(), Tok::Eof) {
                        return Err("语法错误：switch 未闭合".into());
                    }
                    body.push(self.stmt()?);
                }
                cases.push((test, body));
            }
            self.expect_punct("}")?;
            return Ok(Stmt::Switch(disc, cases));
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
                let (params, prologue) = self.params_ext()?;
                let body = with_prologue(prologue, self.block()?);
                return Ok(Stmt::FnDecl(name, params, body, true));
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
            let _ = self.eat_kw("await");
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
                    let mut parsed = true;
                    loop {
                        if self.at_punct("]") { break; }
                        if self.eat_punct(",") {
                            vars.push(String::new());
                            continue;
                        }
                        match self.peek().clone() {
                            Tok::Ident(a) => {
                                self.pos += 1;
                                vars.push(a);
                                ok = true;
                            }
                            Tok::Punct(ref p) if p == "..." => {
                                self.pos += 1;
                                if let Tok::Ident(a) = self.peek().clone() { self.pos += 1; vars.push(a); ok = true; }
                            }
                            _ => { parsed = false; break; }
                        }
                        if self.eat_punct(",") {
                            if self.at_punct("]") { break; }
                            continue;
                        }
                        break;
                    }
                    if parsed && self.eat_punct("]") && ok {
                        // ok
                    } else {
                        ok = false;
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
            let is_var_init = self.at_kw("var");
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
            return Ok(Stmt::For(is_var_init, init, cond, step, body));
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
            let mut label = None;
            if !self.at_punct(";") && !self.at_punct("}") {
                label = Some(self.ident()?);
            }
            self.eat_punct(";");
            return Ok(Stmt::Break(label));
        }
        if self.eat_kw("continue") {
            if !self.at_punct(";") && !self.at_punct("}") {
                let _ = self.ident()?;
            }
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

    /// 参数列表（支持 `{a, b: c}` 对象解构与 `[a, b]` 数组解构）：
    /// 解构参数改写成临时参数 + 函数体开头的赋值语句，求值器无需感知模式。
    fn params_ext(&mut self) -> Result<(Vec<String>, Vec<Stmt>), String> {
        self.expect_punct("(")?;
        let mut names: Vec<String> = Vec::new();
        let mut prologue: Vec<Stmt> = Vec::new();
        let mut idx = 0usize;
        while !self.at_punct(")") {
            let mut tmp = String::new();
            let mut temps: Vec<(String, Expr)> = Vec::new();
            match self.peek().clone() {
                Tok::Punct(p) if p == "{" => {
                    self.pos += 1;
                    tmp = format!("__p{idx}");
                    while !self.at_punct("}") {
                        if self.eat_punct("...") {
                            let _ = self.ident()?;
                        } else {
                            let key = match self.peek().clone() {
                                Tok::Str(s) => { self.pos += 1; s }
                                _ => self.ident()?,
                            };
                            let local = if self.eat_punct(":") {
                                self.ident()?
                            } else {
                                key.clone()
                            };
                            let mut val = Expr::Member(
                                Box::new(Expr::Ident(tmp.clone())),
                                Box::new(Expr::Str(key)),
                            );
                            if self.eat_punct("=") {
                                let def = self.assign_expr()?;
                                val = Expr::Ternary(
                                    Box::new(Expr::Binary(
                                        "===".into(),
                                        Box::new(val.clone()),
                                        Box::new(Expr::Ident("undefined".into())),
                                    )),
                                    Box::new(def),
                                    Box::new(val),
                                );
                            }
                            temps.push((local, val));
                        }
                        if !self.eat_punct(",") { break; }
                    }
                    self.expect_punct("}")?;
                }
                Tok::Punct(p) if p == "[" => {
                    self.pos += 1;
                    tmp = format!("__p{idx}");
                    let mut ei = 0usize;
                    while !self.at_punct("]") {
                        if self.eat_punct(",") { ei += 1; continue; }
                        let local = self.ident()?;
                        temps.push((local, Expr::Member(
                            Box::new(Expr::Ident(tmp.clone())),
                            Box::new(Expr::Num(ei as f64)),
                        )));
                        ei += 1;
                        if !self.eat_punct(",") { break; }
                    }
                    self.expect_punct("]")?;
                }
                Tok::Punct(p) if p == "..." => {
                    self.pos += 1;
                    let name = self.ident()?;
                    names.push(format!("...{}", name));
                    idx += 1;
                    if !self.eat_punct(",") { break; }
                    continue;
                }
                _ => {
                    let name = self.ident()?;
                    // 默认参数：`x = expr` 只有 undefined 时生效
                    if self.eat_punct("=") {
                        let def = self.assign_expr()?;
                        prologue.push(Stmt::If(
                            Expr::Binary("===".into(), Box::new(Expr::Ident(name.clone())), Box::new(Expr::Ident("undefined".into()))),
                            Box::new(Stmt::Expr(Expr::Assign("=".into(), Box::new(Expr::Ident(name.clone())), Box::new(def)))),
                            None,
                        ));
                    }
                    names.push(name);
                    idx += 1;
                    if !self.eat_punct(",") { break; }
                    continue;
                }
            }
            names.push(tmp.clone());
            for (local, val) in temps {
                prologue.push(Stmt::Expr(Expr::Assign(
                    "=".into(),
                    Box::new(Expr::Ident(local)),
                    Box::new(val),
                )));
            }
            idx += 1;
            if !self.eat_punct(",") { break; }
        }
        self.expect_punct(")")?;
        Ok((names, prologue))
    }

    fn expr(&mut self) -> Result<Expr, String> {
        let mut e = self.assign_expr()?;
        while self.eat_punct(",") {
            let r = self.assign_expr()?;
            e = Expr::Binary(",".into(), Box::new(e), Box::new(r));
        }
        Ok(e)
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
    fn try_arrow(&mut self) -> Result<Option<Expr>, String> {
        let save = self.pos;
        if let Tok::Ident(name) = self.peek().clone() {
            if matches!(self.toks.get(self.pos + 1), Some(Tok::Punct(p)) if p == "=>") {
                self.pos += 2;
                let body = self.arrow_body()?;
                return Ok(Some(Expr::FnExpr(None, vec![name], body, false)));
            }
        }
        if self.at_punct("(") {
            if let Ok((ps, prologue)) = self.params_ext() {
                if self.eat_punct("=>") {
                    let body = with_prologue(prologue, self.arrow_body()?);
                    return Ok(Some(Expr::FnExpr(None, ps, body, false)));
                }
            }
            self.pos = save;
        }
        Ok(None)
    }

    fn assign_expr(&mut self) -> Result<Expr, String> {
        if let Some(e) = self.try_arrow()? {
            return Ok(e);
        }
        let left = self.ternary()?;
        for op in ["=", "+=", "-=", "*=", "/=", "%=", "<<=", ">>=", ">>>=", "&=", "|=", "^=", "??="] {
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
            "??" => 1,
            "&&" => 2,
            "|" => 3,
            "^" => 4,
            "&" => 5,
            "==" | "!=" | "===" | "!==" | "instanceof" | "in" => 6,
            "<" | ">" | "<=" | ">=" => 7,
            "<<" | ">>" | ">>>" => 8,
            "+" | "-" => 9,
            "*" | "/" | "%" => 10,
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
            left = if op == "&&" || op == "||" || op == "??" {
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
            if self.eat_punct("...") {
                args.push(Expr::Spread(Box::new(self.assign_expr()?)));
            } else {
                args.push(self.assign_expr()?);
            }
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
            let mut e = Expr::New(Box::new(callee), args);
            loop {
                if self.eat_punct(".") {
                    let name = self.ident()?;
                    e = Expr::Member(Box::new(e), Box::new(Expr::Str(name)));
                } else if self.eat_punct("[") {
                    let idx = self.expr()?;
                    self.expect_punct("]")?;
                    e = Expr::Member(Box::new(e), Box::new(idx));
                } else if self.at_punct("(") {
                    let args = self.call_args()?;
                    e = Expr::Call(Box::new(e), args);
                } else {
                    break;
                }
            }
            return Ok(e);
        }
        if self.eat_kw("await") {
            let inner = self.unary()?;
            return Ok(Expr::Await(Box::new(inner)));
        }
        if self.eat_punct("++") {
            let inner = self.unary()?;
            return Ok(Expr::Assign("+=".into(), Box::new(inner), Box::new(Expr::Num(1.0))));
        }
        if self.eat_punct("--") {
            let inner = self.unary()?;
            return Ok(Expr::Assign("-=".into(), Box::new(inner), Box::new(Expr::Num(1.0))));
        }
        if self.eat_punct("~") {
            return Ok(Expr::Unary("~".into(), Box::new(self.unary()?)));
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
        if self.eat_kw("void") {
            return Ok(Expr::Unary("void".into(), Box::new(self.unary()?)));
        }
        if self.eat_kw("delete") {
            return Ok(Expr::Unary("delete".into(), Box::new(self.unary()?)));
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
            } else if self.eat_punct("?.") {
                if self.at_punct("(") {
                    let args = self.call_args()?;
                    e = Expr::OptCall(Box::new(e), args);
                } else if self.eat_punct("[") {
                    let idx = self.expr()?;
                    self.expect_punct("]")?;
                    e = Expr::OptMember(Box::new(e), Box::new(idx));
                } else {
                    let name = self.ident()?;
                    e = Expr::OptMember(Box::new(e), Box::new(Expr::Str(name)));
                }
            } else if self.eat_punct("[") {
                let idx = self.expr()?;
                self.expect_punct("]")?;
                e = Expr::Member(Box::new(e), Box::new(idx));
            } else if self.at_punct("(") {
                let args = self.call_args()?;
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

    fn template_expr(&mut self, raw: &str) -> Result<Expr, String> {
        let chars: Vec<char> = raw.chars().collect();
        let mut parts: Vec<Expr> = Vec::new();
        let mut lit = String::new();
        let unescape = |s: &str| -> String {
            let mut o = String::new();
            let mut it = s.chars();
            while let Some(c) = it.next() {
                if c == '\\' {
                    match it.next() {
                        Some('n') => o.push('\n'),
                        Some('t') => o.push('\t'),
                        Some('r') => o.push('\r'),
                        Some(x) => o.push(x),
                        None => {}
                    }
                } else {
                    o.push(c);
                }
            }
            o
        };
        let mut i = 0usize;
        while i < chars.len() {
            if chars[i] == '$' && i + 1 < chars.len() && chars[i + 1] == '{' {
                if !lit.is_empty() {
                    parts.push(Expr::Str(unescape(&lit)));
                    lit.clear();
                }
                i += 2;
                let mut depth = 1i32;
                let start = i;
                let mut quote: Option<char> = None;
                while i < chars.len() {
                    let c = chars[i];
                    if let Some(q) = quote {
                        if c == '\\' { i += 2; continue; }
                        if c == q { quote = None; }
                    } else if c == '"' || c == '\'' || c == '`' {
                        quote = Some(c);
                    } else if c == '{' {
                        depth += 1;
                    } else if c == '}' {
                        depth -= 1;
                        if depth == 0 { break; }
                    }
                    i += 1;
                }
                let inner: String = chars[start..i].iter().collect();
                if i < chars.len() { i += 1; }
                let toks = tokenize(&inner)?;
                let mut p = Parser { toks, pos: 0 };
                let e = p.expr()?;
                parts.push(e);
            } else {
                lit.push(chars[i]);
                i += 1;
            }
        }
        if !lit.is_empty() || parts.is_empty() {
            parts.push(Expr::Str(unescape(&lit)));
        }
        let mut iter = parts.into_iter();
        let mut acc = iter.next().unwrap_or(Expr::Str(String::new()));
        for e in iter {
            acc = Expr::Binary("+".into(), Box::new(acc), Box::new(e));
        }
        Ok(acc)
    }

    fn primary(&mut self) -> Result<Expr, String> {
        match self.peek().clone() {
            Tok::Num(n) => {
                self.pos += 1;
                Ok(Expr::Num(n))
            }
            Tok::Template(raw) => {
                self.pos += 1;
                self.template_expr(&raw)
            }
            Tok::Kw("async") => {
                self.pos += 1;
                if self.eat_kw("function") {
                    let name = match self.peek().clone() {
                        Tok::Ident(s) => { self.pos += 1; Some(s) }
                        _ => None,
                    };
                    let (ps, prologue) = self.params_ext()?;
                    let body = with_prologue(prologue, self.block()?);
                    Ok(Expr::FnExpr(name, ps, body, true))
                } else if self.at_punct("(") {
                    let (ps, prologue) = self.params_ext()?;
                    self.expect_punct("=>")?;
                    let body = with_prologue(prologue, self.arrow_body()?);
                    Ok(Expr::FnExpr(None, ps, body, true))
                } else if let Tok::Ident(name) = self.peek().clone() {
                    if matches!(self.toks.get(self.pos + 1), Some(Tok::Punct(p)) if p == "=>") {
                        self.pos += 2;
                        let body = self.arrow_body()?;
                        Ok(Expr::FnExpr(None, vec![name], body, true))
                    } else {
                        Ok(Expr::Ident("async".into()))
                    }
                } else {
                    Ok(Expr::Ident("async".into()))
                }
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
                let (ps, prologue) = self.params_ext()?;
                let body = with_prologue(prologue, self.block()?);
                Ok(Expr::FnExpr(name, ps, body, false))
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
                    if self.eat_punct("...") {
                        items.push(Expr::Spread(Box::new(self.assign_expr()?)));
                    } else {
                        items.push(self.assign_expr()?);
                    }
                    if !self.eat_punct(",") {
                        break;
                    }
                }
                self.expect_punct("]")?;
                Ok(Expr::Array(items))
            }
            Tok::Punct(p) if p == "{" => {
                self.pos += 1;
                let mut entries: Vec<(Option<String>, Option<Expr>, Expr)> = Vec::new();
                let mut computed = false;
                while !self.at_punct("}") {
                    if self.eat_punct("...") {
                        let v = self.assign_expr()?;
                        entries.push((Some(format!("__spread__{}", entries.len())), None, v));
                        if !self.eat_punct(",") { break; }
                        continue;
                    }
                    if self.eat_punct("[") {
                        computed = true;
                        let key = self.expr()?;
                        self.expect_punct("]")?;
                        let v = if self.eat_punct(":") {
                            self.assign_expr()?
                        } else {
                            return Err(format!("语法错误：计算键后缺少冒号，实际 {:?}", self.peek()));
                        };
                        entries.push((None, Some(key), v));
                        if !self.eat_punct(",") { break; }
                        continue;
                    }
                    let mut key = match self.peek().clone() {
                        Tok::Str(s) => { self.pos += 1; s }
                        Tok::Num(n) => {
                            self.pos += 1;
                            if n.fract() == 0.0 { format!("{}", n as i64) } else { n.to_string() }
                        }
                        _ => self.ident()?,
                    };
                    // async 方法简写：async foo() {}
                    let mut method_async = false;
                    if key == "async" && !matches!(self.peek(), Tok::Punct(p) if matches!(p.as_str(), ":" | "," | "}" | "(")) {
                        method_async = true;
                        key = self.ident()?;
                    }
                    let v = if self.eat_punct(":") {
                        self.assign_expr()?
                    } else if self.at_punct("(") {
                        // 对象方法简写：{ start(a) { ... } }
                        let (ps, prologue) = self.params_ext()?;
                        let body = with_prologue(prologue, self.block()?);
                        Expr::FnExpr(Some(key.clone()), ps, body, method_async)
                    } else {
                        Expr::Ident(key.clone())
                    };
                    entries.push((Some(key), None, v));
                    if !self.eat_punct(",") {
                        break;
                    }
                }
                self.expect_punct("}")?;
                if !computed {
                    let props = entries.into_iter().map(|(k, _, v)| (k.unwrap_or_default(), v)).collect();
                    Ok(Expr::Object(props))
                } else {
                    let props = entries.into_iter().map(|(k, ke, v)| {
                        let key = match k {
                            Some(s) => Expr::Str(s),
                            None => ke.unwrap_or(Expr::Str(String::new())),
                        };
                        (key, v)
                    }).collect();
                    Ok(Expr::ObjectDyn(props))
                }
            }
            Tok::Ident(s) => {
                self.pos += 1;
                Ok(Expr::Ident(s))
            }
            Tok::Kw(k) => {
                self.pos += 1;
                Ok(Expr::Ident(k.to_string()))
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
    /// 是否为函数/全局作用域（var 声明归属这里，而不是块级子作用域）
    func_scope: bool,
}

impl Env {
    fn new(parent: Option<Env>) -> Env {
        Env(Rc::new(RefCell::new(EnvData { vars: HashMap::new(), parent, func_scope: false })))
    }
    fn new_func(parent: Option<Env>) -> Env {
        Env(Rc::new(RefCell::new(EnvData { vars: HashMap::new(), parent, func_scope: true })))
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
    fn declare_if_absent(&self, name: &str, v: Value) {
        let mut e = self.0.borrow_mut();
        if !e.vars.contains_key(name) {
            e.vars.insert(name.to_string(), v);
        }
    }
    /// var 声明写进最近的函数/全局作用域（块作用域里也能跨出 if/try/for 读到）
    fn declare_var(&self, name: &str, v: Value) {
        let mut cur = Some(self.clone());
        while let Some(e) = cur {
            if e.0.borrow().func_scope {
                e.declare(name, v);
                return;
            }
            cur = e.0.borrow().parent.clone();
        }
        self.declare(name, v);
    }
    fn declare_var_if_absent(&self, name: &str, v: Value) {
        let mut cur = Some(self.clone());
        while let Some(e) = cur {
            if e.0.borrow().func_scope {
                e.declare_if_absent(name, v);
                return;
            }
            cur = e.0.borrow().parent.clone();
        }
        self.declare_if_absent(name, v);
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

    // ---- DOM 变更能力（React 等框架 hydration 需要）；测试用宿主可沿用默认空实现 ----
    fn create_element(&mut self, _tag: &str) -> usize { usize::MAX }
    fn create_text(&mut self, _text: &str) -> usize { usize::MAX }
    fn create_comment(&mut self, _text: &str) -> usize { usize::MAX }
    fn create_fragment(&mut self) -> usize { usize::MAX }
    fn parent_node(&self, _node: usize) -> Option<usize> { None }
    fn child_nodes(&self, _node: usize) -> Vec<usize> { Vec::new() }
    fn append_child(&mut self, _parent: usize, child: usize) -> usize { child }
    fn insert_before(&mut self, _parent: usize, child: usize, _reference: Option<usize>) -> usize { child }
    fn remove_child(&mut self, _parent: usize, child: usize) -> usize { child }
    fn remove_node(&mut self, _node: usize) {}
    fn next_sibling(&self, _node: usize) -> Option<usize> { None }
    fn prev_sibling(&self, _node: usize) -> Option<usize> { None }
    fn node_type(&self, _node: usize) -> u8 { 0 }
    fn node_name(&self, _node: usize) -> String { String::new() }
    fn node_value(&self, _node: usize) -> String { String::new() }
    fn set_node_value(&mut self, _node: usize, _text: &str) {}
    fn remove_attr(&mut self, _node: usize, _name: &str) {}
    fn body_node(&self) -> usize { 0 }
    fn head_node(&self) -> usize { 0 }
    fn html_node(&self) -> usize { 0 }
    fn document_node(&self) -> usize { 0 }
    // P1：作用域查询 / 克隆 / 全量节点 / innerHTML 序列化
    fn select_in(&mut self, _root: usize, selector: &str) -> Vec<usize> { self.select(selector) }
    fn clone_dom(&mut self, _node: usize, _deep: bool) -> usize { usize::MAX }
    fn all_nodes(&self) -> Vec<usize> { Vec::new() }
    fn inner_html(&self, node: usize) -> String { self.get_text(node) }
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
    Break(Option<String>),
    Continue,
    Return(Value),
}

thread_local! {
    static PAGE_URL: RefCell<Option<String>> = RefCell::new(None);
    /// 脚本刚画完的 canvas 位图，供 `layout.rs` 当成图片贴进页面
    static CANVASES: RefCell<std::collections::HashMap<usize, (usize, usize, Vec<u8>)>> =
        RefCell::new(std::collections::HashMap::new());
}

pub fn set_page_url(url: &str) {
    PAGE_URL.with(|p| *p.borrow_mut() = Some(url.to_string()));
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

/// 把媒体元素的 src 解析为本地路径：支持绝对路径、file://、以及相对当前页面文件目录。
pub(crate) fn resolve_media_path(src: &str) -> Option<std::path::PathBuf> {
    let src = src.trim();
    if src.is_empty() || src.starts_with("http://") || src.starts_with("https://") || src.starts_with("data:") {
        return None;
    }
    let raw = if let Some(p) = src.strip_prefix("file://") { p } else { src };
    let raw = raw.split(['?', '#']).next().unwrap_or(raw);
    let p = std::path::PathBuf::from(raw);
    if p.is_absolute() {
        return if p.exists() { Some(p) } else { None };
    }
    let base = PAGE_URL.with(|u| u.borrow().clone()).unwrap_or_default();
    if let Some(local) = base.strip_prefix("file://") {
        let bp = std::path::Path::new(local);
        if let Some(dir) = bp.parent() {
            let c = dir.join(p);
            if c.exists() { return Some(c); }
        }
    }
    None
}

fn load_storage() -> std::collections::HashMap<String, String> {
    let mut out = std::collections::HashMap::new();
    if crate::net::is_private_mode() {
        return out;
    }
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
    if crate::net::is_private_mode() {
        return;
    }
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

thread_local! {
    /// 跨 Interp 实例共享的 DOM 包装与 document 对象：交互时新建 Interp 仍保持节点身份和 expando 属性
    static SHARED_ELEMENTS: RefCell<HashMap<usize, Value>> = RefCell::new(HashMap::new());
    static SHARED_DOCUMENT: RefCell<Option<Value>> = RefCell::new(None);
}

/// 新页面加载时清空共享 DOM 包装，避免上一页的节点身份/属性串页
pub fn reset_dom_objects() {
    SHARED_ELEMENTS.with(|m| m.borrow_mut().clear());
    SHARED_DOCUMENT.with(|d| *d.borrow_mut() = None);
}

#[derive(Clone)]
pub struct TimerEntry {
    pub id: u64,
    pub callback: Value,
    pub args: Vec<Value>,
    pub due: std::time::Instant,
    pub interval: Option<std::time::Duration>,
}

/// 跨多次脚本执行/事件派发/定时器回调持久保存的 JS 运行时状态。
/// 每个页面一份：全局变量、事件监听、定时器、canvas 上下文都留在这里。
pub struct JsState {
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
    /// `requestAnimationFrame` 排的回调
    raf: Vec<Value>,
    /// setTimeout / setInterval 定时器表
    timers: Vec<TimerEntry>,
    next_timer_id: u64,
    /// 本页的 canvas 上下文（节点 id → 位图）
    canvases: std::collections::HashMap<usize, Rc<RefCell<crate::canvas::Canvas>>>,
    /// P7：本页的 WebGL 上下文（节点 id → 软件光栅器）
    webgls: std::collections::HashMap<usize, Rc<RefCell<crate::webgl::WebGl>>>,
    /// P7：最近一次 `new TypeArray(...)` 的构造器名（typed.ctor 据此定标签/原型）
    native_ctor: String,
    /// P7：WebGL 上下文对象缓存（同一画布重复 getContext 返回同一对象）
    webgl_objs: HashMap<usize, Value>,
    /// 懒加载的字体集（canvas 的 fillText 用）
    fonts: Option<Rc<RefCell<crate::font::Fonts>>>,
    /// canvas 上下文 save/restore 的样式栈
    ctx_stack: std::collections::HashMap<usize, Vec<(String, String, String, String)>>,
    /// 微任务队列：`.then` 的回调不再同步执行，而是排到脚本/事件之后
    micro: Vec<(Value, Value, Value)>,
    /// Symbol 的唯一编号源
    sym_seq: u64,
    /// 当前正在执行的脚本 src（document.currentScript 用）
    current_script: Option<String>,
    /// Symbol.for 的注册表
    sym_registry: HashMap<String, Value>,
    /// window/self/globalThis 对应的对象；它的属性读写代理到全局作用域
    window_obj: Rc<RefCell<Obj>>,
    last_switch: String,
    recent_switches: Vec<String>,
    call_stack: Vec<String>,
    start_time: std::time::Instant,
    // ---- P1：SPA / Web Components / MutationObserver ----
    ready_state: String,
    history_entries: Vec<(String, Value)>,
    history_idx: usize,
    history_inited: bool,
    pub spa_url: Option<String>,
    observers: Vec<MutationObsState>,
    obs_seq: u64,
    custom_elements: HashMap<String, Value>,
    custom_instances: HashMap<usize, Value>,
    shadows: HashMap<usize, (usize, bool)>,
    /// P3：WebSocket 连接与事件监听
    ws: HashMap<u64, WsJs>,
    ws_listeners: HashMap<u64, HashMap<String, Vec<Value>>>,
    next_ws_id: u64,
    sse: HashMap<u64, SseJs>,
    sse_listeners: HashMap<u64, HashMap<String, Vec<Value>>>,
    next_sse_id: u64,
    workers: HashMap<u64, WorkerJs>,
    worker_listeners: HashMap<u64, HashMap<String, Vec<Value>>>,
    next_worker_id: u64,
    /// P5：ES module 缓存（模块 id → 命名空间对象）与当前模块栈（解析相对 import 用）
    modules: HashMap<String, Value>,
    module_stack: Vec<String>,
    module_inline_seq: u64,
}

struct WsJs {
    handle: crate::net::WsHandle,
    obj: Value,
}

struct SseJs {
    handle: crate::net::SseHandle,
    obj: Value,
}

#[derive(Clone)]
struct MutationObsState {
    id: u64,
    target: usize,
    callback: Value,
    obj: Value,
    child_list: bool,
    subtree: bool,
    attributes: bool,
    character_data: bool,
    pending: Vec<Value>,
}

impl JsState {
    pub fn take_spa_url(&mut self) -> Option<String> { self.spa_url.take() }
    pub fn has_timers(&self) -> bool { !self.timers.is_empty() }
    /// 页面是否还有需要主循环轮询的异步工作（定时器或 WebSocket）
    pub fn has_pending_work(&self) -> bool { !self.timers.is_empty() || !self.ws.is_empty() || !self.sse.is_empty() || !self.workers.is_empty() }
    pub fn next_timer_due(&self) -> Option<std::time::Instant> { self.timers.iter().map(|t| t.due).min() }
    fn empty() -> Self {
        JsState {
            listeners: Vec::new(),
            globals: Env::new_func(None),
            this_val: None,
            ops: 0,
            base_url: None,
            logs: Vec::new(),
            errors: Vec::new(),
            storage: load_storage(),
            raf: Vec::new(),
            timers: Vec::new(),
            next_timer_id: 1,
            canvases: std::collections::HashMap::new(),
            webgls: std::collections::HashMap::new(),
            native_ctor: String::new(),
            webgl_objs: HashMap::new(),
            fonts: None,
            ctx_stack: std::collections::HashMap::new(),
            micro: Vec::new(),
            sym_seq: 0,
            current_script: None,
            sym_registry: HashMap::new(),
            window_obj: Rc::new(RefCell::new(Obj { props: HashMap::new(), kind: ObjKind::Plain })),
            last_switch: String::new(),
            recent_switches: Vec::new(),
            call_stack: Vec::new(),
            start_time: std::time::Instant::now(),
            ready_state: "loading".into(),
            history_entries: Vec::new(),
            history_idx: 0,
            history_inited: false,
            spa_url: None,
            observers: Vec::new(),
            obs_seq: 1,
            custom_elements: HashMap::new(),
            custom_instances: HashMap::new(),
            shadows: HashMap::new(),
            ws: HashMap::new(),
            ws_listeners: HashMap::new(),
            next_ws_id: 1,
            sse: HashMap::new(),
            sse_listeners: HashMap::new(),
            next_sse_id: 1,
            workers: HashMap::new(),
            worker_listeners: HashMap::new(),
            next_worker_id: 1,
            modules: HashMap::new(),
            module_stack: Vec::new(),
            module_inline_seq: 1,
        }
    }
}

pub struct Interp<'h> {
    pub host: &'h mut dyn JsHost,
    pub state: JsState,
}

impl<'h> std::ops::Deref for Interp<'h> {
    type Target = JsState;
    fn deref(&self) -> &JsState { &self.state }
}
impl<'h> std::ops::DerefMut for Interp<'h> {
    fn deref_mut(&mut self) -> &mut JsState { &mut self.state }
}

impl<'h> Interp<'h> {
    /// 给某个页面创建新的 JS 运行时（安装内建对象）
    pub fn new(host: &'h mut dyn JsHost) -> Self {
        let mut it = Interp { host, state: JsState::empty() };
        it.install_builtins();
        it
    }

    /// 用已有页面运行时继续执行脚本/事件（不重新安装内建对象、不清全局变量）
    pub fn with_state(host: &'h mut dyn JsHost, state: JsState) -> Self {
        Interp { host, state }
    }

    pub fn take_state(self) -> JsState { self.state }

    /// P8：按名字读取全局变量（扩展后台派发用）
    pub fn get_global(&self, name: &str) -> Option<Value> {
        self.state.globals.get(name)
    }

    /// P8：调用全局函数（this 绑定到 self/window），不存在或不是函数返回 None
    pub fn call_global(&mut self, name: &str, args: Vec<Value>) -> Option<Result<Value, String>> {
        let f = self.state.globals.get(name)?;
        if !matches!(f, Value::Func(_)) {
            return None;
        }
        let saved = self.this_val.take();
        self.this_val = self.state.globals.get("self");
        let r = self.call_value(f, args);
        self.this_val = saved;
        Some(r)
    }

    fn install_builtins(&mut self) {
        let cached = SHARED_DOCUMENT.with(|d| d.borrow().clone());
        let doc = match cached {
            Some(d) => d,
            None => {
                let d = self.make_obj(ObjKind::Document);
                SHARED_DOCUMENT.with(|c| *c.borrow_mut() = Some(d.clone()));
                d
            }
        };
        self.globals.declare("document", doc);
        // 浏览器全局别名：window / self / globalThis 指向同一个对象，读写代理到全局作用域
        let win = self.make_obj(ObjKind::Plain);
        if let Value::Obj(rc) = &win { self.window_obj = rc.clone(); }
        self.globals.declare("window", win.clone());
        self.globals.declare("self", win.clone());
        self.globals.declare("globalThis", win);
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
        let console = self.make_obj_with(
            ObjKind::Plain,
            vec![
                ("log", log_fn.clone()),
                ("error", log_fn.clone()),
                ("warn", log_fn.clone()),
                ("info", log_fn.clone()),
                ("debug", log_fn.clone()),
                ("trace", log_fn),
            ],
        );
        self.globals.declare("console", console);
        // 调度与浏览器基础对象：Next/React 启动依赖这些
        let set_timeout = self.native("setTimeout", 2);
        let clear_timeout = self.native("clearTimeout", 1);
        let queue_micro = self.native("queueMicrotask", 1);
        let set_interval = self.native("setInterval", 2);
        let clear_interval = self.native("clearInterval", 1);
        self.globals.declare("setTimeout", set_timeout.clone());
        self.globals.declare("clearTimeout", clear_timeout);
        self.globals.declare("setInterval", set_interval);
        self.globals.declare("clearInterval", clear_interval);
        self.globals.declare("queueMicrotask", queue_micro.clone());
        let json_parse_fn = self.native("JSON.parse", 1);
        let json_stringify_fn = self.native("JSON.stringify", 2);
        let json_obj = self.make_obj_with(
            ObjKind::Plain,
            vec![("parse", json_parse_fn), ("stringify", json_stringify_fn)],
        );
        self.globals.declare("JSON", json_obj);
        let perf_now = self.native("performance.now", 0);
        let perf = self.make_obj_with(ObjKind::Plain, vec![("now", perf_now)]);
        self.globals.declare("performance", perf);
        let nav = self.make_obj_with(
            ObjKind::Plain,
            vec![
                ("userAgent", Value::str("Mozilla/5.0 (Macintosh; Intel Mac OS X 10_15_7) AppleWebKit/537.36 (KHTML, like Gecko) Prism/1.0")),
                ("language", Value::str("en-US")),
                ("platform", Value::str("MacIntel")),
                ("onLine", Value::Bool(true)),
            ],
        );
        // P7：Service Worker / Cache Storage 全局对象
        let caches_open = self.native("caches.open", 1);
        let caches_has = self.native("caches.has", 1);
        let caches_delete = self.native("caches.delete", 1);
        let caches_keys = self.native("caches.keys", 0);
        let caches_match = self.native("caches.match", 1);
        let caches = self.make_obj_with(
            ObjKind::Plain,
            vec![
                ("open", caches_open),
                ("has", caches_has),
                ("delete", caches_delete),
                ("keys", caches_keys),
                ("match", caches_match),
            ],
        );
        self.globals.declare("caches", caches);
        let resp_ctor = self.make_ctor("Response", "sw.Response.ctor");
        self.globals.declare("Response", resp_ctor);
        let req_ctor = self.make_ctor("Request", "sw.Request.ctor");
        self.globals.declare("Request", req_ctor);
        let headers_ctor = self.make_ctor("Headers", "sw.Headers.ctor");
        self.globals.declare("Headers", headers_ctor);
        let sw_register = self.native("sw.register", 2);
        let sw_get_regs = self.native("sw.getRegistrations", 0);
        let sw_ready = self.make_promise(Value::Undef);
        let sw_obj = self.make_obj_with(
            ObjKind::Plain,
            vec![
                ("register", sw_register),
                ("getRegistrations", sw_get_regs),
                ("controller", Value::Null),
                ("ready", sw_ready),
            ],
        );
        if let Value::Obj(n) = &nav { n.borrow_mut().props.insert("serviceWorker".into(), sw_obj); }
        self.globals.declare("navigator", nav);
        // P8：扩展宿主原生钩子（chrome.* 兼容层背后的实现）
        for (gname, native) in [
            ("__prismExtStorageDump", "ext.storageDump"),
            ("__prismExtStorageWrite", "ext.storageWrite"),
            ("__prismExtSendMessage", "ext.sendMessage"),
            ("__prismExtTabsQuery", "ext.tabsQuery"),
            ("__prismExtTabsGet", "ext.tabsGet"),
            ("__prismExtAction", "ext.action"),
            ("__prismExtPermissionsContains", "ext.permissionsContains"),
        ] {
            let f = self.native(native, 4);
            self.globals.declare(gname, f);
        }
        // P1：Web Components / MutationObserver / Event 等构造器
        let ev_ctor = self.native("Event.ctor", 2);
        for name in ["Event", "CustomEvent"] {
            self.globals.declare(name, ev_ctor.clone());
        }
        let dom_noop = self.native("dom.noopctor", 1);
        for name in ["Node", "Element", "DocumentFragment", "Document", "Window"] {
            self.globals.declare(name, dom_noop.clone());
        }
        let html_el_ctor = self.native("HTMLElement.ctor", 1);
        self.globals.declare("HTMLElement", html_el_ctor);
        let mo_ctor = self.native("MutationObserver.ctor", 1);
        self.globals.declare("MutationObserver", mo_ctor);
        let ce_define = self.native("customElements.define", 2);
        let ce_get = self.native("customElements.get", 1);
        let ce_when = self.native("customElements.whenDefined", 1);
        let ce = self.make_obj_with(ObjKind::Plain, vec![
            ("define", ce_define),
            ("get", ce_get),
            ("whenDefined", ce_when),
        ]);
        self.globals.declare("customElements", ce);
        // location / history：单页应用路由初始化会读写
        let page_url = PAGE_URL.with(|p| p.borrow().clone()).unwrap_or_else(|| "http://localhost/".to_string());
        let (lproto, lhost, lport, lpath, lsearch, lhash) = Self::url_parse(&page_url, None);
        let lorigin = if lproto.is_empty() || lhost.is_empty() { "null".to_string() } else {
            let hostport = if lport.is_empty() { lhost.clone() } else { format!("{lhost}:{lport}") };
            format!("{lproto}//{hostport}")
        };
        let lhostport = if lport.is_empty() { lhost.clone() } else { format!("{lhost}:{lport}") };
        let lhref = format!("{lorigin}{lpath}{lsearch}{lhash}");
        let l_to_str = self.native("location.toString", 0);
        let l_noop1 = self.native("noop", 1);
        let l_noop0 = self.native("noop", 0);
        let location = self.make_obj_with(ObjKind::Plain, vec![
            ("href", Value::str(lhref.clone())),
            ("protocol", Value::str(lproto)),
            ("host", Value::str(lhostport)),
            ("hostname", Value::str(lhost)),
            ("port", Value::str(lport)),
            ("pathname", Value::str(lpath)),
            ("search", Value::str(lsearch)),
            ("hash", Value::str(lhash)),
            ("origin", Value::str(lorigin)),
            ("assign", l_noop1.clone()),
            ("replace", l_noop1.clone()),
            ("reload", l_noop0.clone()),
            ("toString", l_to_str),
        ]);
        // 让 location.toString 能回到 href
        if let Value::Obj(loc_rc) = &location {
            let _ = loc_rc;
        }
        self.globals.declare("location", location.clone());
        if let Some(Value::Obj(w)) = self.globals.get("window") {
            w.borrow_mut().props.insert("location".into(), location);
        }
        let h_repl = self.native("history.replaceState", 3);
        let h_push = self.native("history.pushState", 3);
        let h_back = self.native("history.back", 0);
        let h_forward = self.native("history.forward", 0);
        let h_go = self.native("history.go", 1);
        let history = self.make_obj_with(ObjKind::Plain, vec![
            ("state", Value::Null),
            ("length", Value::Num(1.0)),
            ("scrollRestoration", Value::str("auto")),
            ("replaceState", h_repl),
            ("pushState", h_push),
            ("back", h_back),
            ("forward", h_forward),
            ("go", h_go),
        ]);
        self.globals.declare("history", history.clone());
        if let Some(Value::Obj(w)) = self.globals.get("window") {
            w.borrow_mut().props.insert("history".into(), history);
        }
        // P3：Navigation API 基础能力（entries/currentEntry/navigate/back/forward）
        let n_entries = self.native("navigation.entries", 0);
        let n_nav = self.native("navigation.navigate", 2);
        let n_back = self.native("navigation.back", 0);
        let n_forward = self.native("navigation.forward", 0);
        let navigation = self.make_obj_with(ObjKind::Plain, vec![
            ("currentEntry", Value::Null),
            ("entries", n_entries),
            ("navigate", n_nav),
            ("back", n_back),
            ("forward", n_forward),
            ("canGoBack", Value::Bool(false)),
            ("canGoForward", Value::Bool(false)),
        ]);
        self.globals.declare("navigation", navigation.clone());
        if let Some(Value::Obj(w)) = self.globals.get("window") {
            w.borrow_mut().props.insert("navigation".into(), navigation);
        }
        // P3：WebSocket 构造器与常量
        let ws_ctor = self.native("ws.ctor", 1);
        if let Value::Func(f) = &ws_ctor {
            let mut p = f.props.borrow_mut();
            p.insert("CONNECTING".into(), Value::Num(0.0));
            p.insert("OPEN".into(), Value::Num(1.0));
            p.insert("CLOSING".into(), Value::Num(2.0));
            p.insert("CLOSED".into(), Value::Num(3.0));
        }
        self.globals.declare("WebSocket", ws_ctor);
        // P4：EventSource 构造器与常量
        let sse_ctor = self.native("sse.ctor", 1);
        if let Value::Func(f) = &sse_ctor {
            let mut p = f.props.borrow_mut();
            p.insert("CONNECTING".into(), Value::Num(0.0));
            p.insert("OPEN".into(), Value::Num(1.0));
            p.insert("CLOSED".into(), Value::Num(2.0));
        }
        self.globals.declare("EventSource", sse_ctor);
        // P4：Web Worker 构造器
        let worker_ctor = self.native("worker.ctor", 1);
        self.globals.declare("Worker", worker_ctor);
        let w_add = self.native("window.addEventListener", 2);
        let w_remove = self.native("window.removeEventListener", 2);
        let w_dispatch = self.native("window.dispatchEvent", 1);
        self.globals.declare("addEventListener", w_add);
        self.globals.declare("removeEventListener", w_remove);
        self.globals.declare("dispatchEvent", w_dispatch);
        {
            let skip_waiting = self.native("sw.skipWaiting", 0);
            let clients_claim = self.native("sw.clientsClaim", 0);
            let clients = self.make_obj_with(ObjKind::Plain, vec![("claim", clients_claim)]);
            let mut w = self.window_obj.borrow_mut();
            w.props.insert("skipWaiting".into(), skip_waiting);
            w.props.insert("clients".into(), clients);
        }
        // TextEncoder / TextDecoder
        let te_encode = self.native("textEncoder.encode", 1);
        let te_proto = Rc::new(RefCell::new(Obj {
            props: vec![("encode".to_string(), te_encode)].into_iter().collect(),
            kind: ObjKind::Plain,
        }));
        let te = Value::Func(Rc::new(Func {
            name: "TextEncoder".into(),
            params: vec![],
            body: None,
            env: self.globals.clone(),
            native: Some("textEncoder.ctor"),
            class: Some(ClassVal { proto: te_proto, statics: HashMap::new(), parent: None }),
            is_async: false,
            props: std::cell::RefCell::new(HashMap::new()),
        }));
        self.globals.declare("TextEncoder", te);
        let td_decode = self.native("textDecoder.decode", 2);
        let td_proto = Rc::new(RefCell::new(Obj {
            props: vec![("decode".to_string(), td_decode)].into_iter().collect(),
            kind: ObjKind::Plain,
        }));
        let td = Value::Func(Rc::new(Func {
            name: "TextDecoder".into(),
            params: vec![],
            body: None,
            env: self.globals.clone(),
            native: Some("textDecoder.ctor"),
            class: Some(ClassVal { proto: td_proto, statics: HashMap::new(), parent: None }),
            is_async: false,
            props: std::cell::RefCell::new(HashMap::new()),
        }));
        self.globals.declare("TextDecoder", td);
        // 类型化数组（目前 React Flight 主要用 Uint8Array / Uint32Array）
        for cname in ["Uint8Array", "Uint8ClampedArray", "Int8Array", "Uint16Array", "Int16Array", "Uint32Array", "Int32Array", "Float32Array", "Float64Array"] {
            let width = if cname.contains("16") { 2 } else if cname.contains("32") || cname.contains("Float32") { 4 } else if cname.contains("64") { 8 } else { 1 };
            let n_set = self.native("typed.set", 2);
            let n_sub = self.native("typed.subarray", 2);
            let n_slice = self.native("typed.slice", 2);
            let n_join = self.native("typed.join", 1);
            let n_foreach = self.native("typed.forEach", 1);
            let n_indexof = self.native("typed.indexOf", 1);
            let n_includes = self.native("typed.includes", 1);
            let n_from = self.native("Array.from", 1);
            let n_of = self.native("Array.of", 0);
            let proto = Rc::new(RefCell::new(Obj {
                props: vec![
                    ("set".to_string(), n_set),
                    ("subarray".to_string(), n_sub),
                    ("slice".to_string(), n_slice),
                    ("join".to_string(), n_join.clone()),
                    ("toString".to_string(), n_join),
                    ("forEach".to_string(), n_foreach),
                    ("indexOf".to_string(), n_indexof),
                    ("includes".to_string(), n_includes),
                ].into_iter().collect(),
                kind: ObjKind::Plain,
            }));
            let mut st = HashMap::new();
            st.insert("BYTES_PER_ELEMENT".to_string(), Value::Num(width as f64));
            st.insert("from".to_string(), n_from);
            st.insert("of".to_string(), n_of);
            let ctor = Value::Func(Rc::new(Func {
                name: cname.into(),
                params: vec!["a0".into()],
                body: None,
                env: self.globals.clone(),
                native: Some("typed.ctor"),
                class: Some(ClassVal { proto, statics: st, parent: None }),
                is_async: false,
                props: std::cell::RefCell::new(HashMap::new()),
            }));
            self.globals.declare(cname, ctor);
        }
        let ab_slice = self.native("arrayBuffer.slice", 0);
        let ab_isview = self.native("arrayBuffer.isView", 1);
        let ab_proto = Rc::new(RefCell::new(Obj {
            props: vec![("slice".to_string(), ab_slice)].into_iter().collect(),
            kind: ObjKind::Plain,
        }));
        let ab_ctor = Value::Func(Rc::new(Func {
            name: "ArrayBuffer".into(),
            params: vec!["a0".into()],
            body: None,
            env: self.globals.clone(),
            native: Some("arrayBuffer.ctor"),
            class: Some(ClassVal {
                proto: ab_proto,
                statics: vec![("isView".to_string(), ab_isview)].into_iter().collect(),
                parent: None,
            }),
            is_async: false,
            props: std::cell::RefCell::new(HashMap::new()),
        }));
        self.globals.declare("ArrayBuffer", ab_ctor);
        // ReadableStream（React Flight 的流式数据源）
        let rs_reader = self.native("readableStream.getReader", 0);
        let rs_cancel = self.native("readableStream.cancel", 0);
        let rs_proto = Rc::new(RefCell::new(Obj {
            props: vec![
                ("getReader".to_string(), rs_reader),
                ("cancel".to_string(), rs_cancel),
            ].into_iter().collect(),
            kind: ObjKind::Plain,
        }));
        let rs_ctor = Value::Func(Rc::new(Func {
            name: "ReadableStream".into(),
            params: vec!["a0".into()],
            body: None,
            env: self.globals.clone(),
            native: Some("readableStream.ctor"),
            class: Some(ClassVal {
                proto: rs_proto,
                statics: HashMap::new(),
                parent: None,
            }),
            is_async: false,
            props: std::cell::RefCell::new(HashMap::new()),
        }));
        self.globals.declare("ReadableStream", rs_ctor);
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
        // Promise：既可 new Promise(executor)，也带 resolve/all/reject 静态方法
        let resolve = self.native("promise.resolve", 1);
        let all = self.native("promise.all", 1);
        let rej = self.native("promise.reject", 1);
        let race = self.native("promise.race", 1);
        let mut pstatics = HashMap::new();
        pstatics.insert("resolve".to_string(), resolve);
        pstatics.insert("all".to_string(), all);
        pstatics.insert("reject".to_string(), rej);
        pstatics.insert("race".to_string(), race);
        let promise = Value::Func(Rc::new(Func {
            name: "Promise".into(),
            params: vec!["a0".into()],
            body: None,
            env: self.globals.clone(),
            native: Some("Promise.ctor"),
            class: Some(ClassVal {
                proto: Rc::new(RefCell::new(Obj { props: HashMap::new(), kind: ObjKind::Plain })),
                statics: pstatics,
                parent: None,
            }),
            is_async: false,
            props: std::cell::RefCell::new(HashMap::new()),
        }));
        self.globals.declare("Promise", promise);
        let settle_fn = self.native("__settlePromise", 3);
        self.globals.declare("__settlePromise", settle_fn);
        // Error 家族
        let err_ctor = self.native("Error.ctor", 1);
        for name in ["Error", "TypeError", "RangeError", "ReferenceError", "SyntaxError", "URIError", "EvalError"] {
            self.globals.declare(name, err_ctor.clone());
        }
        // Object 全局
        let mut op = HashMap::new();
        for (k, n) in [
            ("keys", "object.keys"),
            ("values", "object.values"),
            ("entries", "object.entries"),
            ("assign", "object.assign"),
            ("create", "object.create"),
            ("defineProperty", "object.defineProperty"),
            ("defineProperties", "object.defineProperties"),
            ("getOwnPropertyDescriptor", "object.getOwnPropertyDescriptor"),
            ("getOwnPropertyNames", "object.getOwnPropertyNames"),
            ("getOwnPropertySymbols", "object.getOwnPropertySymbols"),
            ("getPrototypeOf", "object.getPrototypeOf"),
            ("setPrototypeOf", "object.setPrototypeOf"),
            ("freeze", "object.freeze"),
            ("seal", "object.seal"),
            ("isFrozen", "object.isFrozen"),
            ("isSealed", "object.isSealed"),
            ("is", "object.is"),
            ("hasOwn", "object.hasOwn"),
            ("fromEntries", "object.fromEntries"),
        ] {
            op.insert(k.to_string(), self.native(n, 1));
        }
        let hp = self.native("object.hasOwnProperty", 1);
        let ts = self.native("object.toString", 0);
        let ipo = self.native("object.isPrototypeOf", 1);
        let pie = self.native("object.propertyIsEnumerable", 1);
        let proto = self.make_obj_with(
            ObjKind::Plain,
            vec![
                ("hasOwnProperty", hp),
                ("toString", ts),
                ("isPrototypeOf", ipo),
                ("propertyIsEnumerable", pie),
            ],
        );
        op.insert("prototype".to_string(), proto);
        let object_obj = Value::Obj(Rc::new(RefCell::new(Obj { props: op, kind: ObjKind::Plain })));
        self.globals.declare("Object", object_obj);
        // Date：只需要 now / parse 等静态方法
        let date_now = self.native("Date.now", 0);
        let date_parse = self.native("Date.parse", 1);
        let date_obj = self.make_obj_with(ObjKind::Plain, vec![("now", date_now), ("parse", date_parse)]);
        self.globals.declare("Date", date_obj);
        let fetch = self.native("fetch", 1);
        self.globals.declare("fetch", fetch);
        // P5：ES module 运行时入口（import/export 经 jsmod::transform 静态改写后调用）
        let imp = self.native("__prism_import", 1);
        self.globals.declare("__prism_import", imp);
        let dimp = self.native("__prism_dynamic_import", 1);
        self.globals.declare("__prism_dynamic_import", dimp);
        let imeta = self.native("__prism_import_meta", 0);
        self.globals.declare("__prism_import_meta", imeta);
        let estar = self.native("__prism_export_star", 2);
        self.globals.declare("__prism_export_star", estar);
        // Array 全局：isArray / from / of
        let is_array = self.native("Array.isArray", 1);
        let arr_from = self.native("Array.from", 1);
        let arr_of = self.native("Array.of", 0);
        let array_obj = self.make_obj_with(
            ObjKind::Plain,
            vec![("isArray", is_array), ("from", arr_from), ("of", arr_of)],
        );
        self.globals.declare("Array", array_obj);
        // Function 构造器：支持 Function("return this")() 这类取全局对象的写法
        let fn_ctor = self.native("Function.ctor", 1);
        self.globals.declare("Function", fn_ctor);
        for n in ["decodeURIComponent", "decodeURI", "encodeURIComponent", "encodeURI", "atob", "btoa"] {
            let f = self.native(match n {
                "decodeURIComponent" => "decodeURIComponent",
                "decodeURI" => "decodeURI",
                "encodeURIComponent" => "encodeURIComponent",
                "encodeURI" => "encodeURI",
                "atob" => "atob",
                _ => "btoa",
            }, 1);
            self.globals.declare(n, f);
        }
        // Map / Set / Symbol
        let map_ctor = self.native("Map.ctor", 1);
        self.globals.declare("Map", map_ctor);
        let weakmap_ctor = self.native("WeakMap.ctor", 1);
        self.globals.declare("WeakMap", weakmap_ctor);
        let weakset_ctor = self.native("WeakSet.ctor", 1);
        self.globals.declare("WeakSet", weakset_ctor);
        let set_ctor = self.native("Set.ctor", 1);
        self.globals.declare("Set", set_ctor);
        // Proxy(target, handler)：支持 get / set 陷阱
        let proxy_ctor = self.native("Proxy.ctor", 2);
        self.globals.declare("Proxy", proxy_ctor);
        let regexp_ctor = self.native("RegExp.ctor", 2);
        self.globals.declare("RegExp", regexp_ctor);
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
            statics.insert("for".to_string(), self.native("Symbol.for", 1));
            statics.insert("keyFor".to_string(), self.native("Symbol.keyFor", 1));
            statics.insert("hasInstance".to_string(), {
                self.sym_seq += 1;
                Value::Obj(Rc::new(RefCell::new(Obj {
                    props: HashMap::new(),
                    kind: ObjKind::Symbol("Symbol.hasInstance".into(), self.sym_seq),
                })))
            });
            statics.insert("asyncIterator".to_string(), {
                self.sym_seq += 1;
                Value::Obj(Rc::new(RefCell::new(Obj {
                    props: HashMap::new(),
                    kind: ObjKind::Symbol("Symbol.asyncIterator".into(), self.sym_seq),
                })))
            });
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
                props: std::cell::RefCell::new(HashMap::new()),
            }));
            self.globals.declare("Symbol", f);
        } else {
            self.globals.declare("Symbol", sym_ctor);
        }
        let url_ctor = self.native("URL.ctor", 2);
        self.globals.declare("URL", url_ctor);
        let usp_ctor = self.native("URLSearchParams.ctor", 1);
        self.globals.declare("URLSearchParams", usp_ctor);
    }

    /// 排空微任务队列（`.then` 回调）。`src` 若是 Promise 就取它此刻的值，
    /// 这样链式 `.then(f).then(g)` 里 g 能拿到 f 的结果。
    pub fn drain_microtasks(&mut self) {
        let mut rounds = 0;
        while !self.micro.is_empty() && rounds < 4096 {
            rounds += 1;
            let batch = std::mem::take(&mut self.micro);
            let mut requeue: Vec<(Value, Value, Value)> = Vec::new();
            let mut ran = 0usize;
            for (target, src, cb) in batch {
                // 前驱 Promise 还没落定：留到下一轮再跑（保持注册顺序）
                if value_pending(&src) {
                    requeue.push((target, src, cb));
                    continue;
                }
                ran += 1;
                let val = unwrap_promise(&src);
                let saved = self.this_val.take();
                let r = self.call_value(cb, vec![val]);
                self.this_val = saved;
                // 回调可能返回一个还没落定的 Promise（then 链嵌套）：记住原始返回值，
                // 由 unwrap_promise 在链头落定后继续往下拆（P7）。
                let raw = match r {
                    Ok(v) => v,
                    Err(e) => {
                        self.errors.push(e);
                        Value::Undef
                    }
                };
                let out = unwrap_promise(&raw);
                if let Value::Obj(o) = &target {
                    let mut b = o.borrow_mut();
                    b.props.insert("__value".into(), out);
                    b.props.insert("__follow".into(), raw);
                    b.props.insert("__settled".into(), Value::Bool(true));
                }
            }
            if !requeue.is_empty() {
                // 新排进来的微任务优先，等待前驱的放回队尾
                let mut all = std::mem::take(&mut self.micro);
                all.extend(requeue);
                self.micro = all;
                if ran == 0 {
                    // 这一轮没有任何进展（前驱要等定时器/IO 才有结果）：先退出，别空转
                    break;
                }
            }
        }
    }

    /// 把值包成已完成的 Promise
    fn make_promise(&mut self, v: Value) -> Value {
        let then = self.native("promise.then", 2);
        let catch = self.native("promise.catch", 1);
        let fin = self.native("promise.finally", 1);
        self.make_obj_with(
            ObjKind::Plain,
            vec![
                ("__promise", Value::Bool(true)),
                ("__value", v),
                ("__settled", Value::Bool(true)),
                ("then", then),
                ("catch", catch),
                ("finally", fin),
            ],
        )
    }

    fn make_deferred_promise(&mut self) -> Value {
        let then = self.native("promise.then", 2);
        let catch = self.native("promise.catch", 1);
        let fin = self.native("promise.finally", 1);
        self.make_obj_with(
            ObjKind::Plain,
            vec![
                ("__promise", Value::Bool(true)),
                ("__value", Value::Undef),
                ("__settled", Value::Bool(false)),
                ("then", then),
                ("catch", catch),
                ("finally", fin),
            ],
        )
    }

    fn make_settler(&mut self, p: Value, reject: bool) -> Value {
        let env = Env::new(Some(self.globals.clone()));
        env.declare("__p", p);
        let body = vec![Stmt::Expr(Expr::Call(
            Box::new(Expr::Ident("__settlePromise".into())),
            vec![
                Expr::Ident("__p".into()),
                Expr::Ident("v".into()),
                Expr::Bool(reject),
            ],
        ))];
        Value::Func(Rc::new(Func {
            name: if reject { "reject" } else { "resolve" }.into(),
            params: vec!["v".into()],
            body: Some(body),
            env,
            native: None,
            class: None,
            is_async: false,
            props: std::cell::RefCell::new(HashMap::new()),
        }))
    }

    fn set_ctor_proto(&mut self, obj: &Value, ctor_name: &str) {
        if let Some(Value::Func(f)) = self.globals.get(ctor_name) {
            if let Some(cv) = &f.class {
                if let Value::Obj(o) = obj {
                    o.borrow_mut().props.insert("__proto__".into(), Value::Obj(cv.proto.clone()));
                }
            }
        }
    }

    fn make_typed(&mut self, vals: Vec<f64>, _width: usize, tag: &str) -> Value {
        let mut h = HashMap::new();
        for (i, v) in vals.iter().enumerate() {
            h.insert(i.to_string(), Value::Num(*v));
        }
        h.insert("length".into(), Value::Num(vals.len() as f64));
        h.insert("__typed".into(), Value::str(tag));
        Value::Obj(Rc::new(RefCell::new(Obj { props: h, kind: ObjKind::Plain })))
    }

    fn make_array(items: &[Value]) -> Value {
        let mut h = HashMap::new();
        for (i, v) in items.iter().enumerate() {
            h.insert(i.to_string(), v.clone());
        }
        h.insert("length".into(), Value::Num(items.len() as f64));
        Value::Obj(Rc::new(RefCell::new(Obj { props: h, kind: ObjKind::Arr })))
    }

    fn this_array_items(&self) -> Vec<Value> {
        if let Some(Value::Obj(rc)) = &self.this_val {
            let b = rc.borrow();
            if matches!(b.kind, ObjKind::Arr) {
                let len = b.props.get("length").map(|v| v.to_num().max(0.0) as usize).unwrap_or(0);
                return (0..len).map(|i| b.props.get(&i.to_string()).cloned().unwrap_or(Value::Undef)).collect();
            }
        }
        Vec::new()
    }

    fn set_this_array(&mut self, items: Vec<Value>) {
        if let Some(Value::Obj(rc)) = &self.this_val {
            let mut b = rc.borrow_mut();
            if matches!(b.kind, ObjKind::Arr) {
                b.props.clear();
                for (i, v) in items.iter().enumerate() {
                    b.props.insert(i.to_string(), v.clone());
                }
                b.props.insert("length".into(), Value::Num(items.len() as f64));
            }
        }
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

    /// P7：`<canvas>` 的 `getContext('webgl')`：同一个节点只建一次上下文，挂上常量与方法表
    fn webgl_ctx(&mut self, node: usize) -> Value {
        if let Some(v) = self.webgl_objs.get(&node) {
            return v.clone();
        }
        let rc = match self.webgls.get(&node) {
            Some(rc) => rc.clone(),
            None => {
                let w = self
                    .host
                    .get_attr(node, "width")
                    .and_then(|v| v.trim().parse::<usize>().ok())
                    .unwrap_or(300)
                    .clamp(1, 4096);
                let h = self
                    .host
                    .get_attr(node, "height")
                    .and_then(|v| v.trim().parse::<usize>().ok())
                    .unwrap_or(150)
                    .clamp(1, 4096);
                let rc = Rc::new(RefCell::new(crate::webgl::WebGl::new(w, h)));
                self.webgls.insert(node, rc.clone());
                rc
            }
        };
        let mut obj = Obj { props: HashMap::new(), kind: ObjKind::WebGL(node, rc) };
        for (name, val) in crate::webgl::CONSTANTS {
            obj.props.insert((*name).to_string(), Value::Num(*val as f64));
        }
        for (prop, native) in crate::webgl::METHOD_TABLE {
            let f = self.native(native, 0);
            obj.props.insert((*prop).to_string(), f);
        }
        let v = Value::Obj(Rc::new(RefCell::new(obj)));
        self.webgl_objs.insert(node, v.clone());
        v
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

    /// P7：当前 `this` 指向的 WebGL 上下文
    fn this_webgl(&self) -> Option<Rc<RefCell<crate::webgl::WebGl>>> {
        let Some(Value::Obj(o)) = &self.this_val else {
            return None;
        };
        let k = o.borrow().kind.clone();
        if let ObjKind::WebGL(_, g) = k {
            Some(g)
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

    /// P5：element.part（DOMTokenList 风格）的 add/remove/toggle/contains 实现
    fn part_token_op(&mut self, op: &str, tok: &str) -> Value {
        let owner = match &self.this_val {
            Some(Value::Obj(o)) => o.borrow().props.get("__owner").map(|v| v.to_num() as usize),
            _ => None,
        };
        let Some(id) = owner else { return Value::Bool(false) };
        let cur = self.host.get_attr(id, "part").unwrap_or_default();
        let mut parts: Vec<String> = cur.split_whitespace().map(|x| x.to_string()).collect();
        let had = parts.iter().any(|x| x == tok);
        match op {
            "add" => {
                if !had { parts.push(tok.to_string()); }
            }
            "remove" => parts.retain(|x| x != tok),
            "toggle" => {
                if had { parts.retain(|x| x != tok); } else { parts.push(tok.to_string()); }
            }
            _ => {}
        }
        if op != "contains" {
            self.host.set_attr(id, "part", &parts.join(" "));
        }
        match op {
            "contains" => Value::Bool(had),
            "toggle" => Value::Bool(!had),
            _ => Value::Undef,
        }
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
            props: std::cell::RefCell::new(HashMap::new()),
        }))
    }

    // ------------------------------------------------------------ 运行

    pub fn set_current_script(&mut self, url: Option<String>) {
        self.current_script = url;
    }

    // ------------------------------------------------------------ P5: ES Modules

    fn page_url_for_modules(&self) -> String {
        PAGE_URL.with(|p| p.borrow().clone())
            .or_else(|| self.base_url.clone())
            .unwrap_or_default()
    }

    /// 当前模块（栈顶）或页面脚本的参照地址，用于解析相对 import
    fn module_referrer(&self) -> Option<String> {
        if let Some(top) = self.module_stack.last() {
            return Some(top.clone());
        }
        let s = self.current_script.clone();
        if s.as_deref().map(|x| x.starts_with("http://") || x.starts_with("https://")).unwrap_or(false) {
            return s;
        }
        None
    }

    fn load_module(&mut self, spec: &str, referrer: Option<&str>) -> Result<Value, String> {
        let page_url = self.page_url_for_modules();
        let http_base = self.base_url.clone();
        let (id, src) = crate::jsmod::resolve_and_read(spec, referrer, &page_url, http_base.as_deref())?;
        self.module_by_id(&id, &src)
    }

    fn module_by_id(&mut self, id: &str, src: &str) -> Result<Value, String> {
        if let Some(ns) = self.modules.get(id) {
            return Ok(ns.clone());
        }
        let ns = self.make_obj_with(ObjKind::Plain, vec![("__esModule", Value::Bool(true))]);
        // 先登记再执行：循环依赖时对方拿到的是同一个（可能还没填完的）命名空间对象
        self.modules.insert(id.to_string(), ns.clone());
        let rw = crate::jsmod::transform(src).map_err(|e| format!("模块 {id} 语法错误: {e}"))?;
        if let Err(e) = self.exec_module_body(id, &rw.code, ns.clone()) {
            self.errors.push(format!("模块 {id}: {e}"));
            self.host.fail(&e);
        }
        Ok(ns)
    }

    fn exec_module_body(&mut self, id: &str, code: &str, ns: Value) -> Result<(), String> {
        let toks = tokenize(code)?;
        let mut p = Parser { toks, pos: 0 };
        let prog = p.program()?;
        let env = Env::new_func(Some(self.globals.clone()));
        env.declare("__prism_exports", ns);
        self.module_stack.push(id.to_string());
        self.hoist(&prog, &env);
        self.hoist_vars(&prog, &env);
        let saved_this = self.this_val.take();
        self.this_val = Some(Value::Undef);
        let r = self.exec_block(&prog, &env);
        self.this_val = saved_this;
        self.module_stack.pop();
        self.drain_microtasks();
        match r {
            Ok(_) => Ok(()),
            Err(e) => Err(e),
        }
    }

    /// 执行 `<script type="module">`：src 传入的是脚本原始地址属性（内联为 None）
    pub fn run_module(&mut self, src: &str, url: Option<&str>) {
        self.ensure_history();
        canvas_reset();
        let page_url = self.page_url_for_modules();
        let id = match url {
            Some(u) => crate::jsmod::entry_id(u, &page_url, self.base_url.as_deref()),
            None => {
                let n = self.module_inline_seq;
                self.module_inline_seq += 1;
                format!("{page_url}#inline{n}")
            }
        };
        if self.modules.contains_key(&id) {
            return;
        }
        if let Err(e) = self.module_by_id(&id, src) {
            self.errors.push(e.clone());
            self.host.fail(&e);
        }
        self.drain_microtasks();
        self.flush_mutations();
        self.publish_canvases();
    }

    pub fn run_script(&mut self, src: &str) {
        self.ensure_history();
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
                if std::env::var("PRISM_JS_TRACE").is_ok() {
                    let snip: String = src.chars().take(100).collect::<String>().replace('\n', " ");
                    let lo = p.pos.saturating_sub(12);
                    let hi = (p.pos + 6).min(p.toks.len());
                    let around: Vec<String> = p.toks[lo..hi].iter().map(|t| format!("{t:?}")).collect();
                    eprintln!("[js:trace] {e} @{} | {} | {snip}", p.pos, around.join(" "));
                }
                self.errors.push(e.clone());
                self.host.fail(&e);
                return;
            }
        };
        let env = self.globals.clone();
        // 函数声明先整体提升，这样脚本里先调用后定义也能跑
        self.hoist(&prog, &env);
        self.hoist_vars(&prog, &env);
        match self.exec_block(&prog, &env) {
            Ok(_) => {}
            Err(e) => {
                if std::env::var("PRISM_JS_TRACE").is_ok() {
                    let snip: String = src.chars().take(260).collect::<String>().replace('\n', " ");
                    eprintln!("[js:run] {e} | len={} | {snip}", src.chars().count());
                }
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
        self.drain_microtasks();
        self.flush_mutations();
        self.publish_canvases();
    }

    /// 把画好的 canvas 交给布局层（节点 id 不变，渲染时当图片贴）
    pub fn publish_canvases(&self) {
        for (node, rc) in &self.canvases {
            let c = rc.borrow();
            canvas_publish(*node, c.w, c.h, c.data.clone());
        }
        for (node, rc) in &self.webgls {
            let g = rc.borrow();
            canvas_publish(*node, g.w, g.h, g.color.clone());
        }
    }

    /// 下一个还没到期的定时器时刻（会话层据此安排重绘/叫醒）
    pub fn next_timer_due(&self) -> Option<std::time::Instant> {
        self.timers.iter().map(|t| t.due).min()
    }

    pub fn has_timers(&self) -> bool {
        !self.timers.is_empty()
    }

    /// 真正的事件循环：只执行到期的定时器（按到期时间/注册顺序），
    /// setInterval 执行后按周期重新排期；返回执行的回调数。
    pub fn flush_due_timers(&mut self, now: std::time::Instant, max_callbacks: usize) -> usize {
        let mut ran = 0usize;
        for _ in 0..max_callbacks {
            // 找到最早已到期的定时器
            let mut best: Option<(usize, std::time::Instant, u64)> = None;
            for (i, t) in self.state.timers.iter().enumerate() {
                if t.due <= now {
                    let key = (t.due, t.id);
                    if best.map(|(_, d, id)| key < (d, id)).unwrap_or(true) {
                        best = Some((i, key.0, key.1));
                    }
                }
            }
            let Some((idx, _, _)) = best else { break };
            let entry = self.state.timers.remove(idx);
            if let Some(iv) = entry.interval {
                // 下一拍从当前时刻/原本到期时刻起算，避免落后时死循环补拍
                let next_due = if entry.due + iv > now { entry.due + iv } else { now + iv };
                self.state.timers.push(TimerEntry {
                    id: entry.id,
                    callback: entry.callback.clone(),
                    args: entry.args.clone(),
                    due: next_due,
                    interval: Some(iv),
                });
            }
            if std::env::var("PRISM_JS_TRACE").is_ok() {
                if let Value::Func(fun) = &entry.callback { eprintln!("[timer] run {} id={}", fun.name, entry.id); }
            }
            if let Err(e) = self.call_value(entry.callback, entry.args) {
                self.state.errors.push(e.clone());
                self.host.fail(&e);
            }
            // 每个宏任务后清空微任务队列
            self.drain_microtasks();
            self.flush_mutations();
            self.publish_canvases();
            ran += 1;
        }
        ran
    }

    /// 无窗口/首帧快照用：把当前已到期的定时器跑掉（0ms 的 setTimeout 等）
    pub fn flush_immediate_timers(&mut self, max_callbacks: usize) -> usize {
        self.flush_due_timers(std::time::Instant::now(), max_callbacks)
    }

    /// 文件后端：`~/.prism-storage.json`（不是真正的 Web Storage 隔离域，够用）
    pub fn storage_snapshot(&self) -> &std::collections::HashMap<String, String> {
        &self.storage
    }

    fn hoist(&mut self, prog: &[Stmt], env: &Env) {
        for s in prog {
            if let Stmt::FnDecl(name, params, body, is_async) = s {
                let f = Rc::new(Func {
                    name: name.clone(),
                    params: params.clone(),
                    body: Some(body.clone()),
                    env: env.clone(),
                    native: None,
                    class: Some(ClassVal {
                        proto: Rc::new(RefCell::new(Obj { props: HashMap::new(), kind: ObjKind::Plain })),
                        statics: HashMap::new(),
                        parent: None,
                    }),
                    is_async: *is_async,
                    props: std::cell::RefCell::new(HashMap::new()),
                });
                env.declare(name, Value::Func(f));
            }
            if let Stmt::Block(inner) = s {
                self.hoist(inner, env);
            }
        }
    }

    fn hoist_var_stmt(&mut self, s: &Stmt, env: &Env) {
        match s {
            Stmt::Var(list, true) => {
                for (name, _) in list { env.declare_var_if_absent(name, Value::Undef); }
            }
            Stmt::Multi(list) => { for x in list { self.hoist_var_stmt(x, env); } }
            Stmt::Block(list) => { for x in list { self.hoist_var_stmt(x, env); } }
            Stmt::Labeled(_, inner) => { self.hoist_var_stmt(inner, env); }
            Stmt::If(_, a, b) => { self.hoist_var_stmt(a, env); if let Some(b) = b { self.hoist_var_stmt(b, env); } }
            Stmt::While(_, b) | Stmt::DoWhile(b, _) => self.hoist_var_stmt(b, env),
            Stmt::For(_, init, _, _, body) => {
                if let Some(i) = init { self.hoist_var_stmt(i, env); }
                self.hoist_var_stmt(body, env);
            }
            Stmt::ForIn(_, _, body, _) => self.hoist_var_stmt(body, env),
            Stmt::Try(t, h, f) => {
                self.hoist_var_stmt(t, env);
                if let Some((_, hs)) = h { for x in hs { self.hoist_var_stmt(x, env); } }
                if let Some(fs) = f { self.hoist_var_stmt(fs, env); }
            }
            Stmt::Switch(_, cases) => {
                for (_, body) in cases { for x in body { self.hoist_var_stmt(x, env); } }
            }
            _ => {}
        }
    }

    fn hoist_vars(&mut self, prog: &[Stmt], env: &Env) {
        for s in prog { self.hoist_var_stmt(s, env); }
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
            Stmt::Var(list, is_var) => {
                for (name, init) in list {
                    let v = match init {
                        Some(e) => self.eval(e, env)?,
                        None => Value::Undef,
                    };
                    if *is_var { env.declare_var(name, v); } else { env.declare(name, v); }
                }
                Ok(Flow::Normal)
            }
            Stmt::Pat(tmp, assigns, init) => {
                let val = self.eval(init, env)?;
                env.declare(tmp, val);
                for (name, e) in assigns {
                    let v = self.eval(e, env)?;
                    env.declare(name, v);
                }
                Ok(Flow::Normal)
            }
            Stmt::Multi(decls) => self.exec_block(decls, env),
            Stmt::Switch(disc, cases) => {
                let dv = self.eval(disc, env)?;
                let mut start: Option<usize> = None;
                let mut default_idx: Option<usize> = None;
                for (i, (test, _)) in cases.iter().enumerate() {
                    match test {
                        Some(te) => {
                            let tv = self.eval(te, env)?;
                            if self.binop("===", dv.clone(), tv).truthy() {
                                start = Some(i);
                                break;
                            }
                        }
                        None => default_idx = Some(i),
                    }
                }
                if start.is_none() && std::env::var("PRISM_JS_TRACE").is_ok() && cases.len() > 15 {
                    let ty = |v: &Value| match v { Value::Num(_) => "num", Value::Str(_) => "str", Value::Bool(_) => "bool", Value::Undef => "undef", Value::Null => "null", _ => "obj" };
                    eprintln!("[switch] len={} disc={} disp={}", cases.len(), ty(&dv), dv.to_display());
                    for (i,(t,_)) in cases.iter().enumerate().take(12) {
                        if let Some(e) = t { let v = self.eval(e, env); if let Ok(v) = v { eprintln!("  case[{i}] => {} {} {}", format!("{:?}", e).chars().take(30).collect::<String>(), ty(&v), v.to_display()); } }
                    }
                }
                let interesting = matches!(dv, Value::Num(n) if n == 8.0) || cases.iter().enumerate().any(|(i,(t,_))| matches!((i,t), (8, Some(Expr::Num(n))) if *n==8.0) || matches!(t, Some(Expr::Num(n)) if *n==12.0 && cases.get(0).is_some()));
                let start = start.or(default_idx);
                self.last_switch = format!("len={} disc={} disp={} start={:?} interesting={}", cases.len(), match &dv { Value::Num(_)=>"num", Value::Str(_)=>"str", _=>"other" }, dv.to_display(), start, interesting);
                let __ls = self.last_switch.clone(); self.recent_switches.push(__ls); if self.recent_switches.len() > 6 { self.recent_switches.remove(0); }
                let trace_sw = interesting && std::env::var("PRISM_JS_TRACE").is_ok();
                if trace_sw {
                    eprintln!("[sw8] len={} disc={} disp={} start={:?}", cases.len(), match &dv { Value::Num(_)=>"num", Value::Str(_)=>"str", _=>"other" }, dv.to_display(), start);
                }
                if let Some(si) = start {
                    for (ci, (_, body)) in cases.iter().enumerate().skip(si) {
                        if trace_sw && start.map(|x| x>=10 && x<=13).unwrap_or(false) {
                            eprintln!("  exec caseidx={ci} bodylen={} first={:?}", body.len(), body.first().map(|s| format!("{:?}", s).chars().take(60).collect::<String>()));
                        }
                        let cb_res = self.exec_block(body, env);
                        if trace_sw && matches!(dv, Value::Num(n) if n == 8.0) {
                            match &cb_res { Ok(Flow::Return(v)) => eprintln!("  case{ci} -> Return {}", v.to_display().chars().take(20).collect::<String>()), Ok(Flow::Normal) => eprintln!("  case{ci} -> Normal"), Ok(Flow::Break(_)) => eprintln!("  case{ci} -> Break"), Ok(Flow::Continue) => eprintln!("  case{ci} -> Continue"), Err(e) => eprintln!("  case{ci} -> Err {}", e.chars().take(80).collect::<String>()) }
                        }
                        match cb_res? {
                            Flow::Normal => {}
                            Flow::Break(None) => return Ok(Flow::Normal),
                            other => return Ok(other),
                        }
                    }
                    if trace_sw { eprintln!("[sw8] loop finished without return"); }
                }
                Ok(Flow::Normal)
            }
            Stmt::FnDecl(..) => Ok(Flow::Normal), // 已提升
            Stmt::Class(decl) => {
                let parent = match decl.parent.as_ref() {
                    Some(pe) => match self.eval(pe, env)? {
                        v @ Value::Func(_) => Some(v),
                        _ => None,
                    },
                    None => None,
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
                        props: std::cell::RefCell::new(HashMap::new()),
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
                        props: std::cell::RefCell::new(HashMap::new()),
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
                    props: std::cell::RefCell::new(HashMap::new()),
                }));
                env.declare(&decl.name, ctor.clone());
                if !decl.static_blocks.is_empty() {
                    let saved = self.this_val.take();
                    self.this_val = Some(ctor.clone());
                    let mut err: Option<String> = None;
                    for blk in &decl.static_blocks {
                        match self.exec_block(blk, &menv) {
                            Ok(_) => {}
                            Err(e) => { err = Some(e); break; }
                        }
                    }
                    self.this_val = saved;
                    if let Some(e) = err { return Err(e); }
                }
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
            Stmt::Throw(e) => {
                let v = self.eval(e, env)?;
                if std::env::var("PRISM_JS_TRACE").is_ok() {
                    let d = if let Value::Obj(o) = &v { o.borrow().props.get("message").map(|m| m.to_js_string()).unwrap_or_default() } else { v.to_js_string() };
                    if d.contains("React error #156") { eprintln!("[throw156] recent={:?} msg={}", self.recent_switches, d.chars().take(30).collect::<String>()); }
                }
                let msg = if let Value::Obj(rc) = &v {
                    let b = rc.borrow();
                    if let Some(m) = b.props.get("message") {
                        let name = b.props.get("name").map(|x| x.to_js_string()).unwrap_or_else(|| "Error".into());
                        format!("{}: {}", name, m.to_js_string())
                    } else {
                        v.to_js_string()
                    }
                } else {
                    v.to_js_string()
                };
                Err(msg)
            }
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
                        Flow::Break(None) => break,
                        Flow::Break(l) => return Ok(Flow::Break(l)),
                        Flow::Return(v) => return Ok(Flow::Return(v)),
                        _ => {}
                    }
                }
                Ok(Flow::Normal)
            }
            Stmt::For(is_var_init, init, cond, step, body) => {
                // for (var ...) 的变量属于外层函数作用域，直接在外层作用域执行初始化；
                // for (let/const ...) 的变量只在循环内可见，新建子作用域。
                let inner = if *is_var_init { env.clone() } else { Env::new(Some(env.clone())) };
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
                        Flow::Break(None) => break,
                        Flow::Break(l) => return Ok(Flow::Break(l)),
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
                        if !vars[0].is_empty() {
                            inner.declare(&vars[0], item);
                        }
                    } else if vars.len() == 2 && !vars.iter().any(|s| s.is_empty()) {
                        let (a, b) = split_pair(&item);
                        inner.declare(&vars[0], a);
                        inner.declare(&vars[1], b);
                    } else {
                        let parts = iterate(&item);
                        for (i, v) in vars.iter().enumerate() {
                            if !v.is_empty() {
                                inner.declare(v, parts.get(i).cloned().unwrap_or(Value::Undef));
                            }
                        }
                    }
                    match self.exec(body, &inner)? {
                        Flow::Break(None) => break,
                        Flow::Break(l) => return Ok(Flow::Break(l)),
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
            Stmt::DoWhile(body, cond) => {
                loop {
                    match self.exec(body, env)? {
                        Flow::Break(None) => break,
                        Flow::Break(l) => return Ok(Flow::Break(l)),
                        Flow::Return(v) => return Ok(Flow::Return(v)),
                        _ => {}
                    }
                    if !self.eval(cond, env)?.truthy() {
                        break;
                    }
                }
                Ok(Flow::Normal)
            }
            Stmt::Break(l) => Ok(Flow::Break(l.clone())),
            Stmt::Continue => Ok(Flow::Continue),
            Stmt::Labeled(label, inner) => {
                match self.exec(inner, env)? {
                    Flow::Break(Some(l)) if l == *label => Ok(Flow::Normal),
                    Flow::Break(Some(l)) => Ok(Flow::Break(Some(l))),
                    Flow::Break(None) => Ok(Flow::Break(None)),
                    other => Ok(other),
                }
            }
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
                let mut idx = 0usize;
                for it in items.iter() {
                    if let Expr::Spread(inner) = it {
                        let v = self.eval(inner, env)?;
                        for x in iterate(&v) {
                            h.insert(idx.to_string(), x);
                            idx += 1;
                        }
                    } else {
                        let v = self.eval(it, env)?;
                        h.insert(idx.to_string(), v);
                        idx += 1;
                    }
                }
                h.insert("length".into(), Value::Num(idx as f64));
                Value::Obj(Rc::new(RefCell::new(Obj { props: h, kind: ObjKind::Arr })))
            }
            Expr::Spread(inner) => self.eval(inner, env)?,
            Expr::ObjectDyn(props) => {
                let mut h = HashMap::new();
                for (k, v) in props {
                    let kv = self.eval(k, env)?.to_js_string();
                    let val = self.eval(v, env)?;
                    if kv.starts_with("__spread__") {
                        if let Value::Obj(rc) = &val {
                            for (sk, sv) in &rc.borrow().props {
                                h.insert(sk.clone(), sv.clone());
                            }
                        }
                        continue;
                    }
                    h.insert(kv, val);
                }
                h.insert("length".into(), Value::Num(0.0));
                let h = { let mut m = h; m.remove("length"); m };
                Value::Obj(Rc::new(RefCell::new(Obj { props: h, kind: ObjKind::Plain })))
            }
            Expr::Object(props) => {
                let mut h = HashMap::new();
                for (k, v) in props {
                    let val = self.eval(v, env)?;
                    if k.starts_with("__spread__") {
                        if let Value::Obj(rc) = &val {
                            for (sk, sv) in &rc.borrow().props {
                                h.insert(sk.clone(), sv.clone());
                            }
                        }
                        continue;
                    }
                    h.insert(k.clone(), val);
                }
                Value::Obj(Rc::new(RefCell::new(Obj { props: h, kind: ObjKind::Plain })))
            }
            Expr::FnExpr(name, params, body, is_async) => Value::Func(Rc::new(Func {
                name: name.clone().unwrap_or_else(|| "anonymous".into()),
                params: params.clone(),
                body: Some(body.clone()),
                env: env.clone(),
                native: None,
                class: Some(ClassVal {
                    proto: Rc::new(RefCell::new(Obj { props: HashMap::new(), kind: ObjKind::Plain })),
                    statics: HashMap::new(),
                    parent: None,
                }),
                is_async: *is_async,
                props: std::cell::RefCell::new(HashMap::new()),
            })),
            Expr::Unary(op, inner) => {
                if op == "delete" {
                    if let Expr::Member(o, k) = &**inner {
                        let ov = self.eval(o, env)?;
                        let kv = self.eval(k, env)?;
                        let key = kv.to_js_string();
                        if let Value::Obj(rc) = &ov {
                            let kind = rc.borrow().kind.clone();
                            match kind {
                                ObjKind::Plain => { rc.borrow_mut().props.remove(&key); }
                                ObjKind::Arr => {
                                    if key == "length" { return Ok(Value::Bool(false)); }
                                    let mut ob = rc.borrow_mut();
                                    ob.props.remove(&key);
                                    if let Ok(idx) = key.parse::<usize>() {
                                        let len = ob.props.get("length").map(|v| v.to_num() as usize).unwrap_or(0);
                                        if idx < len {
                                            for i in idx..len.saturating_sub(1) {
                                                let nxt = ob.props.get(&(i + 1).to_string()).cloned().unwrap_or(Value::Undef);
                                                if matches!(nxt, Value::Undef) { ob.props.remove(&i.to_string()); } else { ob.props.insert(i.to_string(), nxt); }
                                            }
                                            ob.props.remove(&(len - 1).to_string());
                                            ob.props.insert("length".into(), Value::Num((len - 1) as f64));
                                        }
                                    }
                                }
                                ObjKind::Proxy(target, _) => { if let Value::Obj(trc) = target { trc.borrow_mut().props.remove(&key); } }
                                _ => { rc.borrow_mut().props.remove(&key); }
                            }
                        }
                        return Ok(Value::Bool(true));
                    }
                    if let Expr::Ident(_) = &**inner {
                        return Ok(Value::Bool(true));
                    }
                    let _ = self.eval(inner, env)?;
                    return Ok(Value::Bool(true));
                }
                let v = self.eval(inner, env)?;
                match op.as_str() {
                    "!" => Value::Bool(!v.truthy()),
                    "~" => Value::Num((!(v.to_num() as i64)) as f64),
                    "-" => Value::Num(-v.to_num()),
                    "+" => Value::Num(v.to_num()),
                    "void" => Value::Undef,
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
                } else if op == "??" {
                    if matches!(av, Value::Null | Value::Undef) {
                        self.eval(b, env)?
                    } else {
                        av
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
                // JS 要求先求左值引用（包括对象与键的副作用），再求右值。
                if let Expr::Member(oe, ke) = &**target {
                    let ov = self.eval(oe, env)?;
                    let key = self.eval(ke, env)?.to_js_string();
                    let newv = if op == "=" {
                        self.eval(value, env)?
                    } else if op == "??=" {
                        let cur = self.get_prop(&ov, &key);
                        if matches!(cur, Value::Null | Value::Undef) { self.eval(value, env)? } else { cur }
                    } else {
                        let cur = self.get_prop(&ov, &key);
                        let v = self.eval(value, env)?;
                        let sym = &op[..op.len() - 1];
                        self.binop(sym, cur, v)
                    };
                    self.set_prop(&ov, &key, newv.clone());
                    return Ok(newv);
                }
                let v = self.eval(value, env)?;
                let newv = if op == "=" {
                    v
                } else if op == "??=" {
                    let cur = self.eval(target, env)?;
                    if matches!(cur, Value::Null | Value::Undef) { v } else { cur }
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
            Expr::OptMember(obj, key) => {
                let o = self.eval(obj, env)?;
                if matches!(o, Value::Null | Value::Undef) {
                    Value::Undef
                } else {
                    let k = self.eval(key, env)?;
                    self.get_prop(&o, &k.to_js_string())
                }
            }
            Expr::OptCall(callee, args) => {
                let f = match &**callee {
                    Expr::Member(o, k) | Expr::OptMember(o, k) => {
                        let ov = self.eval(o, env)?;
                        if matches!(ov, Value::Null | Value::Undef) {
                            return Ok(Value::Undef);
                        }
                        let kv = self.eval(k, env)?;
                        self.get_prop(&ov, &kv.to_js_string())
                    }
                    _ => self.eval(callee, env)?,
                };
                if matches!(f, Value::Null | Value::Undef) {
                    return Ok(Value::Undef);
                }
                let av = self.eval_args(args, env)?;
                let saved = self.this_val.take();
                let r = self.call_value(f, av)?;
                self.this_val = saved;
                r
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
                let av = self.eval_args(args, env)?;
                if std::env::var("PRISM_TRACE_REQ").is_ok() {
                    let cs = format!("{:?}", callee);
                    if cs.contains("Str(\"r\")") || cs.contains("Str(\"L\")") || cs.contains("Str(\"l\")") {
                        let vals: Vec<String> = av.iter().map(|v| v.to_js_string().chars().take(90).collect()).collect();
                        eprintln!("[js:reqcall] {} args={:?}", &cs[..cs.len().min(160)], vals);
                    }
                }
                let saved = self.this_val.take();
                self.this_val = this;
                let cname = format!("{:?}", callee);
                self.call_stack.push(cname.chars().take(40).collect());
                let r = self.call_value(func, av);
                self.call_stack.pop();
                self.this_val = saved;
                r?
            }
            Expr::New(callee, args) => {
                let f = self.eval(callee, env)?;
                let av = self.eval_args(args, env)?;
                self.construct(f, av).map_err(|e| format!("new {:?}: {}", callee, e))?
            }
            Expr::Await(inner) => {
                let v = self.eval(inner, env)?;
                // 先把已排队的微任务跑完
                if matches!(&v, Value::Obj(o) if matches!(o.borrow().kind, ObjKind::Plain)) {
                    self.drain_microtasks();
                }
                // thenable（例如 React Flight 的 chunk 对象）：按 Promise 规范调用它的 then(resolve, reject)
                let then = self.get_prop(&v, "then");
                if let Value::Func(_) = then {
                    let p = self.make_deferred_promise();
                    let resolve = self.make_settler(p.clone(), false);
                    let reject = self.make_settler(p.clone(), true);
                    if std::env::var("PRISM_JS_TRACE").is_ok() {
                        let desc = if let Value::Obj(o) = &v {
                            let b = o.borrow();
                            let mut ks: Vec<String> = b.props.keys().filter(|k| !k.starts_with("__")).cloned().collect();
                            ks.sort();
                            let vt = match b.props.get("value") { Some(Value::Str(x)) => format!("str(len={}) {}", x.chars().count(), x.chars().take(50).collect::<String>()), Some(Value::Num(n))=>format!("num({n})"), Some(Value::Null)=>"null".into(), Some(Value::Obj(_))=>"obj".into(), Some(Value::Undef)|None=>"undef".into(), Some(Value::Bool(v))=>format!("bool({v})"), Some(Value::Func(_))=>"func".into() };
                            format!("keys={:?} status={:?} value={}", ks, b.props.get("status"), vt)
                        } else { "nonobj".into() };
                        eprintln!("[js:await:pre] {} v={}", desc, v.to_display().chars().take(120).collect::<String>());
                    }
                    let saved = self.this_val.take();
                    self.this_val = Some(v.clone());
                    let r = self.call_value(then, vec![resolve, reject]);
                    self.this_val = saved;
                    if std::env::var("PRISM_JS_TRACE").is_ok() {
                        if let Value::Obj(o) = &v {
                            let b = o.borrow();
                            eprintln!("[js:await:post-then] status={:?} value_type={:?} reason_type={:?} err={:?}",
                                b.props.get("status"),
                                b.props.get("value").map(|x| match x { Value::Undef=>"undef", Value::Null=>"null", Value::Bool(_)=>"bool", Value::Num(_)=>"num", Value::Str(_)=>"str", Value::Obj(_)=>"obj", Value::Func(_)=>"func" }),
                                b.props.get("reason").map(|x| match x { Value::Undef=>"undef", Value::Null=>"null", Value::Bool(_)=>"bool", Value::Num(_)=>"num", Value::Str(_)=>"str", Value::Obj(_)=>"obj", Value::Func(_)=>"func" }),
                                r.as_ref().err());
                            if let Some(Value::Obj(oo)) = b.props.get("value") {
                                let bb=oo.borrow(); let mut ks:Vec<String>=bb.props.keys().filter(|k| !k.starts_with("__")).cloned().collect(); ks.sort();
                                eprintln!("[js:await:post-then] value keys={:?} len={:?}", ks, bb.props.get("length"));
                            }
                        }
                    }
                    if let Err(e) = r {
                        if let Value::Obj(o) = &p {
                            let mut b = o.borrow_mut();
                            b.props.insert("__settled".into(), Value::Bool(true));
                            b.props.insert("__value".into(), Value::str(e));
                            b.props.insert("__rejected".into(), Value::Bool(true));
                        }
                    }
                    // 让微任务把流式数据解析完（React 的 chunk 解析是在 then 的回调里推进的）
                    let before = self.micro.len();
                    for _ in 0..64 {
                        let settled = matches!(&p, Value::Obj(o) if matches!(o.borrow().props.get("__settled"), Some(Value::Bool(true))));
                        if settled { break; }
                        if self.micro.is_empty() { break; }
                        self.drain_microtasks();
                    }
                    if std::env::var("PRISM_JS_TRACE").is_ok() {
                        let settled = matches!(&p, Value::Obj(o) if matches!(o.borrow().props.get("__settled"), Some(Value::Bool(true))));
                        let out = unwrap_promise(&p);
                        let extra = if let Value::Obj(o) = &out {
                            let b = o.borrow();
                            let mut ks: Vec<String> = b.props.keys().filter(|k| !k.starts_with("__")).cloned().collect();
                            ks.sort();
                            format!(" keys={:?} len={:?}", ks, b.props.get("length"))
                        } else { String::new() };
                        eprintln!("[js:await] thenable micro_before={} settled={} out={} {}", before, settled, out.to_display().chars().take(160).collect::<String>(), extra);
                    }
                    return Ok(unwrap_promise(&p));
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
                (Value::Str(k), Value::Obj(rc)) => Self::props_has_key(&rc.borrow().props, &**k),
                (Value::Str(k), Value::Func(f)) => Self::props_has_key(&f.props.borrow(), &**k),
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
            "," => b,
            "+" => {
                if matches!(a, Value::Str(_)) || matches!(b, Value::Str(_)) {
                    Value::str(format!("{}{}", a.to_js_string(), b.to_js_string()))
                } else {
                    Value::Num(a.to_num() + b.to_num())
                }
            }
            "&" => Value::Num(((a.to_num() as i64) & (b.to_num() as i64)) as f64),
            "|" => Value::Num(((a.to_num() as i64) | (b.to_num() as i64)) as f64),
            "^" => Value::Num(((a.to_num() as i64) ^ (b.to_num() as i64)) as f64),
            "<<" => Value::Num(((a.to_num() as i64) << ((b.to_num() as i64) & 63)) as f64),
            ">>" => Value::Num(((a.to_num() as i64) >> ((b.to_num() as i64) & 63)) as f64),
            ">>>" => Value::Num((((a.to_num() as i64 as u64) >> ((b.to_num() as i64) & 63)) as i64) as f64),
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
                if Rc::ptr_eq(rc, &self.window_obj) {
                    if let Some(v) = self.globals.get(key) { return v; }
                    return rc.borrow().props.get(key).cloned().unwrap_or(Value::Undef);
                }
                let kind = rc.borrow().kind.clone();
                // 类型化数组 / ArrayBuffer 的共享属性
                if let ObjKind::Plain = &kind {
                    let marker = rc.borrow().props.get("__typed").cloned();
                    if let Some(Value::Str(t)) = marker {
                        let width: usize = match &**t {
                            "i8" | "u8" | "u8c" => 1,
                            "i16" | "u16" => 2,
                            "i32" | "u32" | "f32" => 4,
                            _ => 8,
                        };
                        let len = rc.borrow().props.get("length").map(|v| v.to_num().max(0.0) as usize).unwrap_or(0);
                        match key {
                            "byteLength" | "length" => return Value::Num(len as f64),
                            "byteOffset" => return Value::Num(0.0),
                            "BYTES_PER_ELEMENT" => return Value::Num(width as f64),
                            "buffer" => {
                                let mut h = HashMap::new();
                                for i in 0..len {
                                    let v = rc.borrow().props.get(&i.to_string()).cloned().unwrap_or(Value::Num(0.0));
                                    h.insert(i.to_string(), v);
                                }
                                h.insert("byteLength".into(), Value::Num((len * width) as f64));
                                h.insert("length".into(), Value::Num((len * width) as f64));
                                h.insert("__arrayBuffer".into(), Value::Bool(true));
                                return Value::Obj(Rc::new(RefCell::new(Obj { props: h, kind: ObjKind::Plain })));
                            }
                            _ => {}
                        }
                    }
                    if rc.borrow().props.get("__arrayBuffer").is_some() {
                        if key == "byteLength" || key == "length" {
                            let n = rc.borrow().props.get("byteLength").cloned().unwrap_or(Value::Num(0.0));
                            return n;
                        }
                    }
                }
                match kind {
                    ObjKind::Element(id) => match key {
                        "getContext" if self.host.tag(id) == "canvas" => self.native("canvas.getContext", 1),
                        "play" | "pause" | "load" | "canPlayType" if matches!(self.host.tag(id).as_str(), "audio" | "video") => {
                            let n = match key { "play" => "media.play", "pause" => "media.pause", "load" => "media.load", _ => "media.canPlayType" };
                            self.native(n, 1)
                        }
                        "paused" | "ended" | "duration" | "currentTime" | "volume" | "muted" | "loop" | "readyState" | "error" | "currentSrc" if matches!(self.host.tag(id).as_str(), "audio" | "video") => {
                            let uid = self.host.get_attr(id, "data-prism-media-uid");
                            let info = uid.as_ref().and_then(|u| crate::media::info(u));
                            match key {
                                "paused" => Value::Bool(info.as_ref().map(|i| i.paused).unwrap_or(true)),
                                "ended" => Value::Bool(info.as_ref().map(|i| i.ended).unwrap_or(false)),
                                "duration" => Value::Num(info.as_ref().map(|i| i.duration).unwrap_or(f64::NAN)),
                                "currentTime" => Value::Num(info.as_ref().map(|i| i.current_time).unwrap_or(0.0)),
                                "volume" => Value::Num(info.as_ref().map(|i| i.volume).unwrap_or(1.0)),
                                "muted" => Value::Bool(info.as_ref().map(|i| i.muted).unwrap_or(false)),
                                "loop" => Value::Bool(self.host.get_attr(id, "loop").is_some() || info.as_ref().map(|i| i.looped).unwrap_or(false)),
                                "readyState" => Value::Num(if info.as_ref().map(|i| i.duration > 0.0).unwrap_or(false) { 4.0 } else { 1.0 }),
                                "error" => match info.as_ref().and_then(|i| i.error.clone()) {
                                    Some(e) => { let mut h = HashMap::new(); h.insert("message".into(), Value::str(e)); Value::Obj(Rc::new(RefCell::new(Obj { props: h, kind: ObjKind::Plain }))) }
                                    None => Value::Null,
                                },
                                _ => self.host.get_attr(id, "src").map(Value::str).unwrap_or(Value::str("")),
                            }
                        }
                        "style" => self.make_obj(ObjKind::Style(id)),
                        "classList" => self.make_obj(ObjKind::Classes(id)),
                        "nodeType" => Value::Num(self.host.node_type(id) as f64),
                        "nodeName" => Value::str(self.host.node_name(id)),
                        "tagName" => {
                            let n = self.host.node_name(id);
                            if n.starts_with('#') { Value::Undef } else { Value::str(n) }
                        }
                        "localName" => Value::str(self.host.tag(id).to_lowercase()),
                        "nodeValue" | "data" => {
                            if self.host.node_type(id) == 1 { Value::Null }
                            else { Value::str(self.host.node_value(id)) }
                        }
                        "value" if matches!(self.host.tag(id).as_str(), "input" | "textarea" | "select") => {
                            if let Some(v) = self.host.get_attr(id, "value") { Value::str(v) }
                            else if self.host.tag(id) == "textarea" { Value::str(self.host.get_text(id)) }
                            else { Value::str("") }
                        }
                        "checked" if self.host.tag(id) == "input" => {
                            Value::Bool(self.host.get_attr(id, "checked").is_some())
                        }
                        "files" if self.host.tag(id) == "input" => {
                            // FileList：0 或 1 个用户选择的文件（路径由会话层的文件选择器写入）
                            let mut h = HashMap::new();
                            if let Some(path) = self.host.get_attr(id, "data-prism-file") {
                                let p = std::path::Path::new(&path);
                                let name = p.file_name().map(|x| x.to_string_lossy().to_string()).unwrap_or_else(|| "file".into());
                                let meta = std::fs::metadata(p).ok();
                                let size = meta.as_ref().map(|m| m.len() as f64).unwrap_or(0.0);
                                let mut fh = HashMap::new();
                                fh.insert("name".into(), Value::str(name));
                                fh.insert("size".into(), Value::Num(size));
                                fh.insert("type".into(), Value::str("application/octet-stream"));
                                fh.insert("__path".into(), Value::str(path));
                                let fobj = Value::Obj(Rc::new(RefCell::new(Obj { props: fh, kind: ObjKind::Plain })));
                                h.insert("0".into(), fobj);
                                h.insert("length".into(), Value::Num(1.0));
                            } else {
                                h.insert("length".into(), Value::Num(0.0));
                            }
                            Value::Obj(Rc::new(RefCell::new(Obj { props: h, kind: ObjKind::Arr })))
                        }
                        "textContent" | "innerText" => Value::str(self.host.get_text(id)),
                        "innerHTML" => Value::str(self.host.inner_html(id)),
                        "outerHTML" => {
                            let mut out = String::new();
                            let mut tmp = String::new();
                            let _ = &mut tmp;
                            out.push_str(&self.host.inner_html(id));
                            Value::str(out)
                        }
                        "content" if self.host.tag(id) == "template" => {
                            let frag = self.host.create_fragment();
                            for c in self.host.child_nodes(id) {
                                let nc = self.host.clone_dom(c, true);
                                if nc != usize::MAX { self.host.append_child(frag, nc); }
                            }
                            self.element(frag)
                        }
                        "shadowRoot" => {
                            match self.shadows.get(&id).cloned() {
                                Some((cid, true)) => self.element(cid),
                                Some(_) => Value::Null,
                                None => {
                                    // P13：声明式 Shadow DOM（<template shadowrootmode="open">）在解析期就建好的影子根
                                    if self.host.get_attr(id, "data-prism-shadow-closed").is_none() {
                                        if let Some(cid) = self
                                            .host
                                            .get_attr(id, "data-prism-shadow-host")
                                            .and_then(|v| v.trim().parse::<usize>().ok())
                                        {
                                            return self.element(cid);
                                        }
                                    }
                                    Value::Null
                                }
                            }
                        }
                        // P5：shadow DOM slot / part API
                        "slot" => Value::str(self.host.get_attr(id, "slot").unwrap_or_default()),
                        "assignedSlot" => {
                            // 被分配的节点已经搬进 <slot>，父节点就是它所属的槽位；
                            // 还没投影过的节点则沿祖先找到影子宿主的槽位分配表
                            if let Some(p) = self.host.parent_node(id) {
                                if self.host.tag(p) == "slot" {
                                    return self.element(p);
                                }
                            }
                            let mut cur = self.host.parent_node(id);
                            let mut depth = 0;
                            while let Some(n) = cur {
                                if self.host.get_attr(n, "data-prism-shadow-host").is_some() {
                                    // 宿主自己的 shadow root 里查分配表
                                    let mut stack = self.host.child_nodes(n);
                                    while let Some(x) = stack.pop() {
                                        if self.host.tag(x) == "slot" {
                                            if let Some(ids) = self.host.get_attr(x, "data-prism-assigned-ids") {
                                                if ids.split(',').any(|t| t.trim() == id.to_string()) {
                                                    return self.element(x);
                                                }
                                            }
                                        }
                                        stack.extend(self.host.child_nodes(x));
                                    }
                                }
                                cur = self.host.parent_node(n);
                                depth += 1;
                                if depth > 64 { break; }
                            }
                            Value::Null
                        }
                        "assignedNodes" => self.native("element.assignedNodes", 0),
                        "assignedElements" => self.native("element.assignedElements", 0),
                        "part" => {
                            let owner = self.element(id);
                            let add = self.native("element.partAdd", 1);
                            let remove = self.native("element.partRemove", 1);
                            let toggle = self.native("element.partToggle", 1);
                            let contains = self.native("element.partContains", 1);
                            let tostring = self.native("element.partString", 0);
                            self.make_obj_with(
                                ObjKind::Plain,
                                vec![
                                    ("__owner", Value::Num(id as f64)),
                                    ("__el", owner),
                                    ("add", add),
                                    ("remove", remove),
                                    ("toggle", toggle),
                                    ("contains", contains),
                                    ("toString", tostring),
                                    ("value", Value::str(self.host.get_attr(id, "part").unwrap_or_default())),
                                ],
                            )
                        }
                        "attachShadow" => self.native("element.attachShadow", 1),
                        "cloneNode" => self.native("element.cloneNode", 1),
                        "matches" => self.native("element.matches", 1),
                        "closest" => self.native("element.closest", 1),
                        "replaceWith" => self.native("element.replaceWith", 1),
                        "prepend" => self.native("element.prepend", 1),
                        "before" => self.native("element.before", 1),
                        "after" => self.native("element.after", 1),
                        "getRootNode" => self.native("element.getRootNode", 0),
                        "hasChildNodes" => Value::Bool(!self.host.child_nodes(id).is_empty()),
                        "className" => Value::str(self.host.get_attr(id, "class").unwrap_or_default()),
                        "id" => Value::str(self.host.get_attr(id, "id").unwrap_or_default()),
                        "firstChild" => {
                            let c = self.host.child_nodes(id).first().copied();
                            c.map(|c| self.element(c)).unwrap_or(Value::Null)
                        }
                        "lastChild" => {
                            let c = self.host.child_nodes(id).last().copied();
                            c.map(|c| self.element(c)).unwrap_or(Value::Null)
                        }
                        "firstElementChild" => {
                            let c = self.host.child_nodes(id).into_iter().find(|c| self.host.node_type(*c) == 1);
                            c.map(|c| self.element(c)).unwrap_or(Value::Null)
                        }
                        "nextSibling" => {
                            let c = self.host.next_sibling(id);
                            c.map(|c| self.element(c)).unwrap_or(Value::Null)
                        }
                        "previousSibling" => {
                            let c = self.host.prev_sibling(id);
                            c.map(|c| self.element(c)).unwrap_or(Value::Null)
                        }
                        "parentNode" | "parentElement" => {
                            let p = self.host.parent_node(id);
                            match p {
                                Some(pid) if pid != 0 => self.element(pid),
                                _ => Value::Null,
                            }
                        }
                        "childNodes" | "children" => {
                            let all = self.host.child_nodes(id);
                            let only_elem = key == "children";
                            let mut h = HashMap::new();
                            let mut n = 0usize;
                            for c in all {
                                if only_elem && self.host.node_type(c) != 1 { continue; }
                                h.insert(n.to_string(), self.element(c));
                                n += 1;
                            }
                            h.insert("length".into(), Value::Num(n as f64));
                            Value::Obj(Rc::new(RefCell::new(Obj { props: h, kind: ObjKind::Arr })))
                        }
                        "ownerDocument" => self.globals.get("document").unwrap_or(Value::Undef),
                        "isConnected" => Value::Bool(true),
                        "dataset" => self.make_obj(ObjKind::Plain),
                        "addEventListener" => self.native("element.addEventListener", 2),
                        "removeEventListener" => self.native("element.removeEventListener", 2),
                        "getAttribute" => self.native("element.getAttribute", 1),
                        "getAttributeNS" => self.native("element.getAttribute", 2),
                        "setAttribute" => self.native("element.setAttribute", 2),
                        "setAttributeNS" => self.native("element.setAttributeNS", 3),
                        "removeAttribute" => self.native("element.removeAttribute", 1),
                        "hasAttribute" => self.native("element.hasAttribute", 1),
                        "appendChild" => self.native("element.appendChild", 1),
                        "insertBefore" => self.native("element.insertBefore", 2),
                        "removeChild" => self.native("element.removeChild", 1),
                        "replaceChild" => self.native("element.replaceChild", 2),
                        "append" => self.native("element.append", 1),
                        "remove" => self.native("element.remove", 0),
                        "contains" => self.native("element.contains", 1),
                        "getBoundingClientRect" => self.native("element.rect", 0),
                        "focus" | "blur" | "click" | "scrollIntoView" => self.native("element.noop", 0),
                        "querySelector" => self.native("element.querySelector", 1),
                        "querySelectorAll" => self.native("element.querySelectorAll", 1),
                        "getElementsByTagName" => self.native("document.getElementsByTagName", 1),
                        "getElementsByClassName" => self.native("document.getElementsByClassName", 1),
                        _ => {
                            // 1) 自有属性
                            let p = rc.borrow().props.get(key).cloned();
                            if let Some(p) = p { return p; }
                            // 2) 自定义元素类方法 / getter：沿 __proto__ 链找
                            let mut cur = rc.clone();
                            for _ in 0..32 {
                                let (val, getter, next) = {
                                    let b = cur.borrow();
                                    (
                                        b.props.get(key).cloned(),
                                        b.props.get(&format!("__get__{}", key)).cloned(),
                                        b.props.get("__proto__").cloned(),
                                    )
                                };
                                if let Some(v) = val { return v; }
                                if let Some(Value::Func(_)) = &getter {
                                    let saved = self.this_val.take();
                                    self.this_val = Some(o.clone());
                                    let r = self.call_value(getter.unwrap(), Vec::new());
                                    self.this_val = saved;
                                    return r.unwrap_or(Value::Undef);
                                }
                                match next {
                                    Some(Value::Obj(n)) => cur = n,
                                    _ => break,
                                }
                            }
                            // 3) DOM 属性镜像
                            if self.host.node_type(id) == 1 {
                                let attr_name = match key {
                                    "crossOrigin" => "crossorigin",
                                    "itemProp" => "itemprop",
                                    "tabIndex" => "tabindex",
                                    "htmlFor" => "for",
                                    "className" => "class",
                                    _ => key,
                                };
                                if let Some(v) = self.host.get_attr(id, attr_name) { return Value::str(v); }
                                let lower = key.to_ascii_lowercase();
                                if lower != key {
                                    if let Some(v) = self.host.get_attr(id, &lower) { return Value::str(v); }
                                }
                            }
                            Value::Undef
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
                            "log" => "Math.log",
                            "log2" => "Math.log2",
                            "log10" => "Math.log10",
                            "exp" => "Math.exp",
                            "clz32" => "Math.clz32",
                            "imul" => "Math.imul",
                            "sign" => "Math.sign",
                            "trunc" => "Math.trunc",
                            "sin" => "Math.sin",
                            "cos" => "Math.cos",
                            "tan" => "Math.tan",
                            "atan2" => "Math.atan2",
                            "hypot" => "Math.hypot",
                            "PI" => return Value::Num(std::f64::consts::PI),
                            "E" => return Value::Num(std::f64::consts::E),
                            "LN2" => return Value::Num(std::f64::consts::LN_2),
                            "LN10" => return Value::Num(std::f64::consts::LN_10),
                            "SQRT2" => return Value::Num(std::f64::consts::SQRT_2),
                            _ => return Value::Undef,
                        };
                        self.native(id, 1)
                    }
                    ObjKind::Document => match key {
                        "nodeType" => Value::Num(9.0),
                        "nodeName" => Value::str("#document"),
                        "ownerDocument" => Value::Null,
                        "currentScript" => {
                            if let Some(url) = self.current_script.clone() {
                                let ga = self.native("currentScript.getAttribute", 1);
                                return self.make_obj_with(ObjKind::Plain, vec![
                                    ("src", Value::str(url)),
                                    ("getAttribute", ga),
                                ]);
                            }
                            return Value::Null;
                        }
                        "cookie" => {
                            let url = PAGE_URL.with(|p| p.borrow().clone()).unwrap_or_default();
                            Value::str(crate::net::document_cookie_get(&url))
                        }
                        "querySelector" => self.native("document.querySelector", 1),
                        "querySelectorAll" => self.native("document.querySelectorAll", 1),
                        "getElementById" => self.native("document.getElementById", 1),
                        "getElementsByTagName" => self.native("document.getElementsByTagName", 1),
                        "getElementsByClassName" => self.native("document.getElementsByClassName", 1),
                        "addEventListener" => self.native("document.addEventListener", 2),
                        "readyState" => Value::str(self.ready_state.clone()),
                        "visibilityState" => Value::str("visible"),
                        "body" => { let id = self.host.body_node(); self.element(id) }
                        "head" => { let id = self.host.head_node(); self.element(id) }
                        "documentElement" => { let id = self.host.html_node(); self.element(id) }
                        "activeElement" => { let id = self.host.body_node(); self.element(id) }
                        "defaultView" | "parentWindow" => self.globals.get("window").unwrap_or(Value::Undef),
                        "contains" => self.native("element.contains", 1),
                        "createElement" => self.native("document.createElement", 1),
                        "createElementNS" => self.native("document.createElementNS", 2),
                        "createTextNode" => self.native("document.createTextNode", 1),
                        "createComment" => self.native("document.createComment", 1),
                        "createDocumentFragment" => self.native("document.createDocumentFragment", 0),
                        "importNode" => self.native("document.importNode", 2),
                        "createEvent" => self.native("Event.ctor", 1),
                        "childNodes" | "children" => {
                            let all = self.host.child_nodes(0);
                            let mut h = HashMap::new();
                            for (i, c) in all.iter().enumerate() { h.insert(i.to_string(), self.element(*c)); }
                            h.insert("length".into(), Value::Num(all.len() as f64));
                            Value::Obj(Rc::new(RefCell::new(Obj { props: h, kind: ObjKind::Arr })))
                        }
                        "firstChild" => {
                            let c = self.host.child_nodes(0).first().copied();
                            c.map(|c| self.element(c)).unwrap_or(Value::Null)
                        }
                        _ => {
                            let p = rc.borrow().props.get(key).cloned();
                            if std::env::var("PRISM_JS_TRACE").is_ok() && key.starts_with("__react") {
                                eprintln!("[doc:get] key={} hit={}", &key[..key.len().min(24)], p.is_some());
                            }
                            p.unwrap_or(Value::Undef)
                        }
                    },
                    ObjKind::Arr => {
                        if key == "length" {
                            let n = rc.borrow().props.get("length").cloned().unwrap_or(Value::Num(0.0));
                            return n;
                        }
                        if key == "push" {
                            return self.native("array.push", 1);
                        }
                        let meth = match key {
                            "join" => Some(("array.join", 1)),
                            "map" => Some(("array.map", 1)),
                            "filter" => Some(("array.filter", 1)),
                            "forEach" => Some(("array.forEach", 1)),
                            "reduce" => Some(("array.reduce", 2)),
                            "reduceRight" => Some(("array.reduceRight", 2)),
                            "some" => Some(("array.some", 1)),
                            "every" => Some(("array.every", 1)),
                            "find" => Some(("array.find", 1)),
                            "findIndex" => Some(("array.findIndex", 1)),
                            "findLast" => Some(("array.findLast", 1)),
                            "includes" => Some(("array.includes", 1)),
                            "indexOf" => Some(("array.indexOf", 1)),
                            "lastIndexOf" => Some(("array.lastIndexOf", 1)),
                            "slice" => Some(("array.slice", 2)),
                            "splice" => Some(("array.splice", 2)),
                            "concat" => Some(("array.concat", 1)),
                            "reverse" => Some(("array.reverse", 0)),
                            "sort" => Some(("array.sort", 1)),
                            "shift" => Some(("array.shift", 0)),
                            "unshift" => Some(("array.unshift", 1)),
                            "pop" => Some(("array.pop", 0)),
                            "flat" => Some(("array.flat", 1)),
                            "flatMap" => Some(("array.flatMap", 1)),
                            "fill" => Some(("array.fill", 1)),
                            "at" => Some(("array.at", 1)),
                            "keys" => Some(("array.keys", 0)),
                            "values" => Some(("array.values", 0)),
                            "entries" => Some(("array.entries", 0)),
                            "toString" => Some(("array.toString", 0)),
                            _ => None,
                        };
                        if let Some((n, arity)) = meth {
                            return self.native(n, arity);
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
                            let (val, getter, next) = {
                                let b = cur.borrow();
                                (
                                    b.props.get(key).cloned(),
                                    b.props.get(&format!("__get__{}", key)).cloned(),
                                    b.props.get("__proto__").cloned(),
                                )
                            };
                            if let Some(v) = val {
                                return v;
                            }
                            if let Some(Value::Func(_)) = &getter {
                                let saved = self.this_val.take();
                                self.this_val = Some(Value::Obj(cur.clone()));
                                let r = self.call_value(getter.unwrap(), Vec::new());
                                self.this_val = saved;
                                return r.unwrap_or(Value::Undef);
                            }
                            match next {
                                Some(Value::Obj(n)) => cur = n,
                                _ => {
                                    return match key {
                                        "hasOwnProperty" => self.native("object.hasOwnProperty", 1),
                                        "toString" => self.native("object.toString", 0),
                                        "valueOf" => self.native("object.valueOf", 0),
                                        "isPrototypeOf" => self.native("object.isPrototypeOf", 1),
                                        "propertyIsEnumerable" => self.native("object.propertyIsEnumerable", 1),
                                        _ => Value::Undef,
                                    };
                                }
                            }
                        }
                        Value::Undef
                    }
                }
            }
            Value::Func(fun) => match key {
                _ if fun.props.borrow().contains_key(key) => {
                    fun.props.borrow().get(key).cloned().unwrap_or(Value::Undef)
                }
                _ if fun.props.borrow().contains_key(&format!("__get__{key}")) => {
                    let getter = fun.props.borrow().get(&format!("__get__{key}")).cloned();
                    if let Some(Value::Func(_)) = getter {
                        let saved = self.this_val.take();
                        self.this_val = Some(o.clone());
                        let r = self.call_value(getter.unwrap(), Vec::new());
                        self.this_val = saved;
                        return r.unwrap_or(Value::Undef);
                    }
                    Value::Undef
                }
                "prototype" if fun.native == Some("Function.ctor") => {
                    return self.native("Function.proto", 0);
                }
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
                "bind" => self.native("func.bind", 1),
                _ => {
                    if let Some(c) = &fun.class {
                        if let Some(v) = c.statics.get(key) {
                            return v.clone();
                        }
                    }
                    Value::Undef
                }
            },
            Value::Num(n) => match key {
                "toString" => self.native("num.toString", 1),
                "toFixed" => self.native("num.toFixed", 1),
                "toPrecision" => self.native("num.toPrecision", 1),
                "valueOf" => self.native("num.valueOf", 0),
                "toLocaleString" => self.native("num.toString", 1),
                _ => Value::Undef,
            },
            Value::Str(s) => match key {
                "length" => Value::Num(s.chars().count() as f64),
                k if k.parse::<usize>().is_ok() => {
                    let i = k.parse::<usize>().unwrap_or(0);
                    return Value::str(s.chars().nth(i).map(|c| c.to_string()).unwrap_or_default());
                }
                "charAt" => self.native("string.charAt", 1),
                "charCodeAt" => self.native("string.charCodeAt", 1),
                "substring" => self.native("string.substring", 2),
                "substr" => self.native("string.substr", 2),
                "charCode" => self.native("string.charCodeAt", 1),
                "lastIndexOf" => self.native("string.lastIndexOf", 1),
                "concat" => self.native("string.concat", 1),
                "trimStart" | "trimLeft" => self.native("string.trimStart", 0),
                "trimEnd" | "trimRight" => self.native("string.trimEnd", 0),
                "padEnd" => self.native("string.padEnd", 2),
                "localeCompare" => self.native("string.localeCompare", 1),
                "normalize" => self.native("string.trim", 0),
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
        if let Value::Func(fun) = o {
            fun.props.borrow_mut().insert(key.to_string(), v);
            return;
        }
        if let Value::Obj(rc) = o {
            if Rc::ptr_eq(rc, &self.window_obj) {
                if matches!(key, "window" | "self" | "globalThis") { return; }
                if self.globals.get(key).is_some() { self.globals.set(key, v); } else { self.globals.declare(key, v); }
                return;
            }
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
                ObjKind::Element(id) => {
                    if matches!(self.host.tag(id).as_str(), "audio" | "video") {
                        if let Some(uid) = self.host.get_attr(id, "data-prism-media-uid") {
                            match key {
                                "currentTime" => crate::media::seek(&uid, v.to_num()),
                                "volume" => { let n = v.to_num().clamp(0.0, 1.0); self.host.set_attr(id, "data-prism-volume", &n.to_string()); crate::media::set_volume(&uid, n); }
                                "muted" => { let b = v.truthy(); crate::media::set_muted(&uid, b); self.host.set_attr(id, "muted", if b { "" } else { "__false" }); if !b { self.host.remove_attr(id, "muted"); } return; }
                                "loop" => { let b = v.truthy(); crate::media::set_looped(&uid, b); if b { self.host.set_attr(id, "loop", ""); } else { self.host.remove_attr(id, "loop"); } return; }
                                "src" => {
                                    let sv = v.to_js_string();
                                    self.host.set_attr(id, "src", &sv);
                                    let path = resolve_media_path(&sv);
                                    crate::media::set_src(&uid, &sv, path);
                                    return;
                                }
                                "autoplay" | "controls" | "preload" => {
                                    let sv = match &v { Value::Bool(b) => b.to_string(), _ => v.to_js_string() };
                                    self.host.set_attr(id, key, &sv);
                                    return;
                                }
                                _ => {}
                            }
                        }
                    }
                    match key {
                        "nodeValue" | "data" => {
                            self.host.set_node_value(id, &v.to_js_string());
                            self.queue_mutation("characterData", id, Vec::new(), Vec::new(), None);
                        }
                        "textContent" | "innerText" => {
                            let old_kids = self.host.child_nodes(id);
                            self.host.set_text(id, &v.to_js_string());
                            let new_kids = self.host.child_nodes(id);
                            self.queue_mutation("childList", id, new_kids, old_kids, None);
                        }
                        "innerHTML" => {
                            let old_kids = self.host.child_nodes(id);
                            self.host.set_html(id, &v.to_js_string());
                            let new_kids = self.host.child_nodes(id);
                            self.queue_mutation("childList", id, new_kids, old_kids, None);
                        }
                        "id" => {
                            self.host.set_attr(id, "id", &v.to_js_string());
                            self.queue_mutation("attributes", id, Vec::new(), Vec::new(), Some("id"));
                        }
                        "className" => {
                            self.host.set_attr(id, "class", &v.to_js_string());
                            self.queue_mutation("attributes", id, Vec::new(), Vec::new(), Some("class"));
                        }
                        "style" => {
                            self.host.set_attr(id, "style", &v.to_js_string());
                            self.queue_mutation("attributes", id, Vec::new(), Vec::new(), Some("style"));
                        }
                        _ => {
                            if std::env::var("PRISM_JS_TRACE").is_ok() && key.starts_with("__react") && self.ops % 1 == 0 {
                                eprintln!("[expando:set] node={id} key={}", &key[..key.len().min(22)]);
                            }
                            if self.host.node_type(id) == 1 {
                                // 常见属性镜像到 DOM，便于 getAttribute / 排版 / 序列化读到
                                match key {
                                    "href" | "src" | "title" | "value" | "name" | "type" | "rel" | "target" | "placeholder" | "disabled" | "checked" | "selected" | "hidden" | "tabIndex" => {
                                        let sv = match &v { Value::Bool(b) => b.to_string(), _ => v.to_js_string() };
                                        self.host.set_attr(id, key, &sv);
                                        self.queue_mutation("attributes", id, Vec::new(), Vec::new(), Some(key));
                                    }
                                    _ => {}
                                }
                            }
                            rc.borrow_mut().props.insert(key.to_string(), v);
                        }
                    }
                },
                ObjKind::Document => {
                    if key == "cookie" {
                        let url = PAGE_URL.with(|p| p.borrow().clone()).unwrap_or_default();
                        crate::net::document_cookie_set(&url, &v.to_js_string());
                    } else {
                        rc.borrow_mut().props.insert(key.to_string(), v);
                    }
                }
                ObjKind::Style(id) => {
                    let prop = camel_to_kebab(key);
                    let val = v.to_js_string();
                    self.host.style_set(id, &prop, &val);
                    self.queue_mutation("attributes", id, Vec::new(), Vec::new(), Some("style"));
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
                    if std::env::var("PRISM_JS_TRACE").is_ok() && matches!(kind, ObjKind::Document) && key.starts_with("__react") {
                        eprintln!("[doc:set] key={} ", &key[..key.len().min(24)]);
                    }
                    let setter = rc.borrow().props.get(&format!("__set__{}", key)).cloned();
                    if let Some(Value::Func(_)) = setter {
                        let saved = self.this_val.take();
                        self.this_val = Some(o.clone());
                        let _ = self.call_value(setter.unwrap(), vec![v]);
                        self.this_val = saved;
                    } else {
                        rc.borrow_mut().props.insert(key.to_string(), v);
                    }
                }
            }
        }
    }

    // ----------------------------------------------------------- 函数调用

    fn call_value(&mut self, f: Value, args: Vec<Value>) -> Result<Value, String> {
        let self_ref = f.clone();
        let Value::Func(fun) = f else {
            return Err(format!("{} 不是函数", f.to_js_string()));
        };
        if let Some(name) = fun.native {
            return self.call_native(name, args);
        }
        let env = Env::new_func(Some(fun.env.clone()));
        if !fun.name.is_empty() {
            env.declare(&fun.name, self_ref);
        }
        {
            let mut h = HashMap::new();
            for (j, v) in args.iter().enumerate() { h.insert(j.to_string(), v.clone()); }
            h.insert("length".into(), Value::Num(args.len() as f64));
            h.insert("__ctor_vm".into(), Value::Bool(true));
            let mut props = h;
            props.remove("__ctor_vm");
            env.declare("arguments", Value::Obj(Rc::new(RefCell::new(Obj { props, kind: ObjKind::Arr }))));
        }
        for (i, p) in fun.params.iter().enumerate() {
            if let Some(rest) = p.strip_prefix("...") {
                let mut h = HashMap::new();
                let tail: Vec<Value> = args.get(i..).unwrap_or(&[]).to_vec();
                for (j, v) in tail.iter().enumerate() {
                    h.insert(j.to_string(), v.clone());
                }
                h.insert("length".into(), Value::Num(tail.len() as f64));
                env.declare(rest, Value::Obj(Rc::new(RefCell::new(Obj { props: h, kind: ObjKind::Arr }))));
            } else {
                env.declare(p, args.get(i).cloned().unwrap_or(Value::Undef));
            }
        }
        let body = fun.body.clone().unwrap_or_default();
        if std::env::var("PRISM_JS_TRACE").is_ok() && fun.name == "ho" {
            let tagv = args.get(1).and_then(|v| if let Value::Obj(o)=v { o.borrow().props.get("tag").map(|t| t.to_display()) } else { None });
            eprintln!("[ho:enter] nstmts={} arg1.tag={:?} first={:?} last={:?}", body.len(), tagv, body.first().map(|s| format!("{:?}", s).chars().take(30).collect::<String>()), body.last().map(|s| format!("{:?}", s).chars().take(30).collect::<String>()));
        }
        self.hoist(&body, &env);
        self.hoist_vars(&body, &env);
        let outcome = match self.exec_block(&body, &env) {
            Ok(Flow::Return(v)) => Ok(v),
            Ok(_) => Ok(Value::Undef),
            Err(e) => Err(e),
        };
        if fun.is_async {
            match outcome {
                Ok(v) => Ok(self.make_promise(v)),
                Err(e) => {
                    if std::env::var("PRISM_JS_TRACE").is_ok() { eprintln!("[async err] {e}"); }
                    let p = self.make_promise(Value::Undef);
                    if let Value::Obj(o) = &p {
                        let mut b = o.borrow_mut();
                        b.props.insert("__rejected".into(), Value::Bool(true));
                        b.props.insert("__value".into(), Value::str(e));
                    }
                    Ok(p)
                }
            }
        } else {
            outcome
        }
    }

    /// `new F(...)`：建实例、把原型挂上、以实例为 this 执行构造函数
    fn eval_args(&mut self, args: &[Expr], env: &Env) -> Result<Vec<Value>, String> {
        let mut av = Vec::new();
        for a in args {
            if let Expr::Spread(inner) = a {
                let v = self.eval(inner, env)?;
                av.extend(iterate(&v));
            } else {
                av.push(self.eval(a, env)?);
            }
        }
        Ok(av)
    }

    fn construct(&mut self, f: Value, args: Vec<Value>) -> Result<Value, String> {
        let Value::Func(fun) = f else {
            return Err(format!("{} 不是一个构造器", f.to_js_string()));
        };
        if let Some(name) = fun.native {
            if name == "typed.ctor" {
                self.state.native_ctor = fun.name.clone();
            }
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
        if let Some(Value::Obj(p)) = fun.props.borrow().get("prototype").cloned() {
            inst.borrow_mut().props.insert("__proto__".into(), Value::Obj(p));
        }
        let env = Env::new_func(Some(fun.env.clone()));
        if fun.name.is_empty() == false {
            // 构造器内部也可以按名字自引用
            // 注意：这里先克隆 Func 的引用需要上层传入，因此仅用于普通函数名解析
        }
        for (i, p) in fun.params.iter().enumerate() {
            if let Some(rest) = p.strip_prefix("...") {
                let mut h = HashMap::new();
                let tail: Vec<Value> = args.get(i..).unwrap_or(&[]).to_vec();
                for (j, v) in tail.iter().enumerate() {
                    h.insert(j.to_string(), v.clone());
                }
                h.insert("length".into(), Value::Num(tail.len() as f64));
                env.declare(rest, Value::Obj(Rc::new(RefCell::new(Obj { props: h, kind: ObjKind::Arr }))));
            } else {
                env.declare(p, args.get(i).cloned().unwrap_or(Value::Undef));
            }
        }
        let body = fun.body.clone().unwrap_or_default();
        self.hoist(&body, &env);
        self.hoist_vars(&body, &env);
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

    fn own_prop_names(props: &HashMap<String, Value>) -> Vec<String> {
        let mut out: Vec<String> = Vec::new();
        for k in props.keys() {
            let real = if let Some(r) = k.strip_prefix("__get__") {
                Some(r.to_string())
            } else if let Some(r) = k.strip_prefix("__set__") {
                Some(r.to_string())
            } else if !k.starts_with("__") {
                Some(k.clone())
            } else {
                None
            };
            if let Some(r) = real {
                if r != "length" && r != "message" && r != "name" && r != "stack" && !out.contains(&r) {
                    out.push(r);
                }
            }
        }
        out
    }

    fn props_has_key(props: &HashMap<String, Value>, key: &str) -> bool {
        props.contains_key(key)
            || props.contains_key(&format!("__get__{key}"))
            || props.contains_key(&format!("__set__{key}"))
    }

    fn url_parse(raw: &str, base: Option<&str>) -> (String, String, String, String, String, String) {
        let mut scheme = String::new();
        let mut rest = raw.trim().to_string();
        if let Some(pos) = rest.find("://") {
            scheme = rest[..pos].to_ascii_lowercase();
            rest = rest[pos+3..].to_string();
        } else if let Some(b) = base {
            let (bp, bh, bport, bpath, _bq, _bh2) = Self::url_parse(b, None);
            scheme = bp;
            let combined = if rest.starts_with('/') {
                rest.clone()
            } else if rest.starts_with('?') || rest.starts_with('#') {
                format!("{bpath}{rest}")
            } else {
                let dir = match bpath.rfind('/') { Some(i) => &bpath[..i+1], None => "/" };
                format!("{dir}{rest}")
            };
            // 简化 resolve ./ 与 ../
            let mut stack: Vec<&str> = Vec::new();
            let (before_frag, frag) = match combined.split_once('#') { Some((a,b2)) => (a, Some(b2)), None => (combined.as_str(), None) };
            let (path_part, query_part) = match before_frag.split_once('?') { Some((a,b2)) => (a, Some(b2)), None => (before_frag, None) };
            let trailing_slash = path_part.ends_with('/');
            for seg in path_part.split('/') {
                match seg {
                    "" | "." => {}
                    ".." => { stack.pop(); }
                    x => stack.push(x),
                }
            }
            let mut pathname = format!("/{}", stack.join("/"));
            if trailing_slash && !pathname.ends_with('/') { pathname.push('/'); }
            if pathname.is_empty() { pathname = "/".into(); }
            let search = query_part.map(|q| format!("?{q}")).unwrap_or_default();
            let hash = frag.map(|h2| format!("#{h2}")).unwrap_or_default();
            return (scheme, bh, bport, pathname, search, hash);
        } else {
            scheme = "http".into();
        }
        let (before_frag, frag) = match rest.split_once('#') { Some((a,b2)) => (a, Some(b2)), None => (rest.as_str(), None) };
        let (before_query, query) = match before_frag.split_once('?') { Some((a,b2)) => (a, Some(b2)), None => (before_frag, None) };
        let (authority, path) = match before_query.find('/') {
            Some(i) => (&before_query[..i], &before_query[i..]),
            None => (before_query, "/"),
        };
        let (hostname, port) = if let Some((h2, p)) = authority.rsplit_once(':') {
            if p.chars().all(|c| c.is_ascii_digit()) && !h2.contains(':') { (h2.to_string(), p.to_string()) } else { (authority.to_string(), String::new()) }
        } else { (authority.to_string(), String::new()) };
        let pathname = if path.is_empty() { "/".to_string() } else { path.to_string() };
        let search = query.map(|q| format!("?{q}")).unwrap_or_default();
        let hash = frag.map(|h2| format!("#{h2}")).unwrap_or_default();
        (if scheme.is_empty() { "http".into() } else { scheme }, hostname, port, pathname, search, hash)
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

    /// P7：把 JS 实参归一化成 WebGL 层认识的 Arg（区分类型化数组与普通数组）
    fn to_webgl_arg(&mut self, v: &Value) -> crate::webgl::Arg {
        match v {
            Value::Num(n) => crate::webgl::Arg::Num(*n),
            Value::Str(s) => crate::webgl::Arg::Str((**s).clone()),
            Value::Bool(b) => crate::webgl::Arg::Num(if *b { 1.0 } else { 0.0 }),
            Value::Undef | Value::Null => crate::webgl::Arg::Num(0.0),
            Value::Obj(rc) => {
                let tag = rc.borrow().props.get("__typed").and_then(|t| match t { Value::Str(s) => Some((**s).clone()), _ => None });
                if let Some(t) = tag {
                    let len = rc.borrow().props.get("length").map(|x| x.to_num().max(0.0) as usize).unwrap_or(0);
                    let mut bytes: Vec<u8> = Vec::new();
                    for i in 0..len {
                        let x = rc.borrow().props.get(&i.to_string()).map(|n| n.to_num()).unwrap_or(0.0);
                        match t.as_str() {
                            "u8" | "u8c" => bytes.push(x as u8),
                            "i8" => bytes.push((x as i8) as u8),
                            "u16" => bytes.extend_from_slice(&(x as u16).to_le_bytes()),
                            "i16" => bytes.extend_from_slice(&(x as i16).to_le_bytes()),
                            "u32" => bytes.extend_from_slice(&(x as u32).to_le_bytes()),
                            "i32" => bytes.extend_from_slice(&(x as i32).to_le_bytes()),
                            "f32" => bytes.extend_from_slice(&(x as f32).to_le_bytes()),
                            _ => bytes.extend_from_slice(&x.to_le_bytes()),
                        }
                    }
                    return crate::webgl::Arg::Bytes(bytes);
                }
                let has_len = rc.borrow().props.contains_key("length");
                if matches!(rc.borrow().kind, ObjKind::Arr) || has_len {
                    let items = iterate(v);
                    let vals: Vec<f32> = items.iter().map(|x| x.to_num() as f32).collect();
                    return crate::webgl::Arg::Floats(vals);
                }
                if let Some(Value::Str(st)) = rc.borrow().props.get("__string") {
                    return crate::webgl::Arg::Str((**st).clone());
                }
                crate::webgl::Arg::Num(0.0)
            }
            other => crate::webgl::Arg::Str(other.to_js_string()),
        }
    }

    fn call_native(&mut self, name: &str, args: Vec<Value>) -> Result<Value, String> {
        if name.starts_with("media.") {
            let node = self.this_node();
            let uid = node.and_then(|id| self.host.get_attr(id, "data-prism-media-uid"));
            let Some(uid) = uid else { return Ok(Value::Undef) };
            match name {
                "media.play" => {
                    let _ = crate::media::play(&uid);
                    // 返回已 resolve 的 Promise，兼容 `await video.play()`
                    let h = HashMap::new();
                    let p = Value::Obj(Rc::new(RefCell::new(Obj { props: h, kind: ObjKind::Plain })));
                    if let Some(rc) = match &p { Value::Obj(r) => Some(r.clone()), _ => None } {
                        let then_fn = self.native("promise.resolvedThen", 2);
                        rc.borrow_mut().props.insert("then".into(), then_fn);
                        rc.borrow_mut().props.insert("catch".into(), self.native("promise.noopCatch", 1));
                    }
                    return Ok(p);
                }
                "media.pause" => crate::media::pause(&uid),
                "media.load" => {
                    let src = node.and_then(|id| self.host.get_attr(id, "src")).unwrap_or_default();
                    if !src.is_empty() { crate::media::set_src(&uid, &src, resolve_media_path(&src)); }
                }
                "media.canPlayType" => {
                    let t = Self::arg(&args, 0).to_js_string().to_ascii_lowercase();
                    if t.contains("wav") || t.contains("aac") || t.contains("mp3") || t.contains("ogg") || t.contains("mp4") || t.contains("mpeg") || t.contains("audio") {
                        return Ok(Value::str("maybe"));
                    }
                    return Ok(Value::str(""));
                }
                _ => {}
            }
            return Ok(Value::Undef);
        }
        if name == "promise.resolvedThen" {
            let cb = Self::arg(&args, 0);
            let saved = self.this_val.take();
            let r = self.call_value(cb, Vec::new());
            self.this_val = saved;
            let _ = r;
            return Ok(Value::Undef);
        }
        if name == "promise.noopCatch" {
            return Ok(Value::Undef);
        }
        if name == "canvas.getContext" {
            let node = match &self.this_val {
                Some(Value::Obj(o)) => match o.borrow().kind {
                    ObjKind::Element(id) => Some(id),
                    _ => None,
                },
                _ => None,
            };
            let kind = Self::arg(&args, 0).to_js_string().to_ascii_lowercase();
            return match node {
                Some(id) => {
                    if kind == "webgl" || kind == "experimental-webgl" || kind == "webgl2" && false {
                        Ok(self.webgl_ctx(id))
                    } else if kind.is_empty() || kind == "2d" {
                        Ok(self.canvas_ctx(id))
                    } else {
                        Ok(Value::Null)
                    }
                }
                None => Ok(Value::Null),
            };
        }
        if let Some(op) = name.strip_prefix("webgl.") {
            let Some(rc) = self.this_webgl() else {
                return Ok(Value::Undef);
            };
            let wargs: Vec<crate::webgl::Arg> = args.iter().map(|a| self.to_webgl_arg(a)).collect();
            let out = rc.borrow_mut().call(op, &wargs);
            match out {
                crate::webgl::Out::Undef => return Ok(Value::Undef),
                crate::webgl::Out::Null => return Ok(Value::Null),
                crate::webgl::Out::Num(n) => return Ok(Value::Num(n)),
                crate::webgl::Out::Bool(b) => return Ok(Value::Bool(b)),
                crate::webgl::Out::Str(s) => return Ok(Value::str(s)),
                crate::webgl::Out::Strs(list) => {
                    let items: Vec<Value> = list.iter().map(|s| Value::str(s.clone())).collect();
                    return Ok(Self::make_array(&items));
                }
                crate::webgl::Out::Floats(v) => {
                    let vals: Vec<f64> = v.iter().map(|x| *x as f64).collect();
                    let t = self.make_typed(vals, 1, "f32");
                    return Ok(t);
                }
                crate::webgl::Out::Bytes(bytes) => {
                    if op == "readPixels" {
                        // 把像素写回调用方传入的类型化数组（第 7 个参数）
                        if let Some(Value::Obj(dst)) = args.get(6) {
                            let mut d = dst.borrow_mut();
                            for (i, b) in bytes.iter().enumerate() {
                                d.props.insert(i.to_string(), Value::Num(*b as f64));
                            }
                            d.props.insert("length".into(), Value::Num(bytes.len() as f64));
                        }
                        return Ok(Value::Undef);
                    }
                    let vals: Vec<f64> = bytes.iter().map(|b| *b as f64).collect();
                    let t = self.make_typed(vals, 1, "u8");
                    return Ok(t);
                }
            }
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
            "Array.isArray" => {
                let hit = matches!(Self::arg(&args, 0), Value::Obj(rc) if matches!(rc.borrow().kind, ObjKind::Arr));
                return Ok(Value::Bool(hit));
            }
            "Array.from" => {
                let items = iterate(&Self::arg(&args, 0));
                let mapfn = args.get(1).cloned();
                let mut h = HashMap::new();
                for (i, item) in items.iter().enumerate() {
                    let v = if let Some(f @ Value::Func(_)) = mapfn.clone() {
                        self.call_value(f, vec![item.clone(), Value::Num(i as f64)])?
                    } else {
                        item.clone()
                    };
                    h.insert(i.to_string(), v);
                }
                h.insert("length".into(), Value::Num(items.len() as f64));
                return Ok(Value::Obj(Rc::new(RefCell::new(Obj { props: h, kind: ObjKind::Arr }))));
            }
            "Array.of" => {
                let mut h = HashMap::new();
                for (i, item) in args.iter().enumerate() {
                    h.insert(i.to_string(), item.clone());
                }
                h.insert("length".into(), Value::Num(args.len() as f64));
                return Ok(Value::Obj(Rc::new(RefCell::new(Obj { props: h, kind: ObjKind::Arr }))));
            }
            "Function.ctor" => {
                let body = args.iter().map(|a| a.to_js_string()).collect::<Vec<_>>().join(" ");
                if body.contains("return this") || body.contains("return globalThis") || body.contains("return window") {
                    return Ok(self.native("Function.returnGlobal", 0));
                }
                return Ok(self.native("Function.undef", 0));
            }
            "Function.returnGlobal" => {
                return Ok(self.globals.get("window").unwrap_or(Value::Undef));
            }
            "Function.undef" => return Ok(Value::Undef),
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
            "WeakMap.ctor" => {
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
            "WeakSet.ctor" => {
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
            "RegExp.ctor" => {
                let pat = match Self::arg(&args, 0) {
                    Value::Undef => String::new(),
                    v => v.to_js_string(),
                };
                let flags = match args.get(1) {
                    Some(Value::Undef) | None => String::new(),
                    Some(v) => v.to_js_string(),
                };
                return Ok(Value::Obj(Rc::new(RefCell::new(Obj {
                    props: HashMap::new(),
                    kind: ObjKind::Regex(pat, flags),
                }))));
            }
            "Symbol.for" => {
                let key = Self::arg(&args, 0).to_js_string();
                if let Some(v) = self.sym_registry.get(&key) {
                    return Ok(v.clone());
                }
                self.sym_seq += 1;
                let v = Value::Obj(Rc::new(RefCell::new(Obj {
                    props: HashMap::new(),
                    kind: ObjKind::Symbol(key.clone(), self.sym_seq),
                })));
                self.sym_registry.insert(key, v.clone());
                return Ok(v);
            }
            "Symbol.keyFor" => {
                if let Some(Value::Obj(rc)) = args.first() {
                    if let ObjKind::Symbol(d, _) = &rc.borrow().kind {
                        return Ok(Value::str(d.clone()));
                    }
                }
                return Ok(Value::Undef);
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
            "decodeURIComponent" | "decodeURI" => {
                let s = Self::arg(&args, 0).to_js_string();
                let bytes = s.as_bytes();
                let mut out: Vec<u8> = Vec::new();
                let mut i = 0;
                while i < bytes.len() {
                    if bytes[i] == b'%' && i + 2 < bytes.len() {
                        if let Ok(v) = u8::from_str_radix(&s[i + 1..i + 3], 16) {
                            out.push(v);
                            i += 3;
                            continue;
                        }
                    }
                    out.push(bytes[i]);
                    i += 1;
                }
                return Ok(Value::str(String::from_utf8_lossy(&out).to_string()));
            }
            "encodeURIComponent" | "encodeURI" => {
                let s = Self::arg(&args, 0).to_js_string();
                let keep = b"ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789-_.!~*'()";
                let extra: &[u8] = if name == "encodeURI" { b";/?:@&=+$,#" } else { b"" };
                let mut out = String::new();
                for &b in s.as_bytes() {
                    if keep.contains(&b) || extra.contains(&b) {
                        out.push(b as char);
                    } else {
                        out.push_str(&format!("%{:02X}", b));
                    }
                }
                return Ok(Value::str(out));
            }
            "btoa" => {
                let s = Self::arg(&args, 0).to_js_string();
                const T: &[u8] = b"ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789+/";
                let b = s.as_bytes();
                let mut out = String::new();
                let mut i = 0;
                while i < b.len() {
                    let n = ((b[i] as u32) << 16) | ((*b.get(i + 1).unwrap_or(&0) as u32) << 8) | (*b.get(i + 2).unwrap_or(&0) as u32);
                    out.push(T[((n >> 18) & 63) as usize] as char);
                    out.push(T[((n >> 12) & 63) as usize] as char);
                    out.push(if i + 1 < b.len() { T[((n >> 6) & 63) as usize] as char } else { '=' });
                    out.push(if i + 2 < b.len() { T[(n & 63) as usize] as char } else { '=' });
                    i += 3;
                }
                return Ok(Value::str(out));
            }
            "atob" => {
                let s = Self::arg(&args, 0).to_js_string();
                let mut out: Vec<u8> = Vec::new();
                let mut buf = 0u32;
                let mut bits = 0i32;
                for c in s.bytes() {
                    let v = match c {
                        b'A'..=b'Z' => c - b'A',
                        b'a'..=b'z' => c - b'a' + 26,
                        b'0'..=b'9' => c - b'0' + 52,
                        b'+' => 62,
                        b'/' => 63,
                        _ => continue,
                    };
                    buf = (buf << 6) | v as u32;
                    bits += 6;
                    if bits >= 8 {
                        bits -= 8;
                        out.push(((buf >> bits) & 0xff) as u8);
                    }
                }
                return Ok(Value::str(String::from_utf8_lossy(&out).to_string()));
            }
            "string.charAt" => {
                let s = self.this_val.as_ref().map(|v| v.to_js_string()).unwrap_or_default();
                let i = Self::arg(&args, 0).to_num() as usize;
                return Ok(Value::str(s.chars().nth(i).map(|c| c.to_string()).unwrap_or_default()));
            }
            "string.charCodeAt" => {
                let s = self.this_val.as_ref().map(|v| v.to_js_string()).unwrap_or_default();
                let i = Self::arg(&args, 0).to_num() as i64;
                let code = if i >= 0 { s.chars().nth(i as usize).map(|c| c as u32 as f64).unwrap_or(f64::NAN) } else { f64::NAN };
                return Ok(Value::Num(code));
            }
            "string.substring" => {
                let s = self.this_val.as_ref().map(|v| v.to_js_string()).unwrap_or_default();
                let ch: Vec<char> = s.chars().collect();
                let n = ch.len() as i64;
                let mut a = args.get(0).map(|v| v.to_num() as i64).unwrap_or(0).max(0).min(n);
                let mut b = args.get(1).map(|v| v.to_num() as i64).unwrap_or(n).max(0).min(n);
                if a > b { std::mem::swap(&mut a, &mut b); }
                return Ok(Value::str(ch[a as usize..b as usize].iter().collect::<String>()));
            }
            "string.substr" => {
                let s = self.this_val.as_ref().map(|v| v.to_js_string()).unwrap_or_default();
                let ch: Vec<char> = s.chars().collect();
                let n = ch.len() as i64;
                let mut a = args.get(0).map(|v| v.to_num() as i64).unwrap_or(0);
                if a < 0 { a = (n + a).max(0); }
                let len = args.get(1).map(|v| v.to_num() as i64).unwrap_or(n - a).max(0);
                let a = a.min(n) as usize;
                let b = (a + len as usize).min(ch.len());
                return Ok(Value::str(ch[a..b].iter().collect::<String>()));
            }
            "string.lastIndexOf" => {
                let s = self.this_val.as_ref().map(|v| v.to_js_string()).unwrap_or_default();
                let needle = Self::arg(&args, 0).to_js_string();
                let pos = s.rfind(&needle).map(|i| s[..i].chars().count() as f64).unwrap_or(-1.0);
                return Ok(Value::Num(pos));
            }
            "string.concat" => {
                let mut s = self.this_val.as_ref().map(|v| v.to_js_string()).unwrap_or_default();
                for a in &args { s.push_str(&a.to_js_string()); }
                return Ok(Value::str(s));
            }
            "string.trimStart" => {
                let s = self.this_val.as_ref().map(|v| v.to_js_string()).unwrap_or_default();
                return Ok(Value::str(s.trim_start().to_string()));
            }
            "string.trimEnd" => {
                let s = self.this_val.as_ref().map(|v| v.to_js_string()).unwrap_or_default();
                return Ok(Value::str(s.trim_end().to_string()));
            }
            "string.padEnd" => {
                let s = self.this_val.as_ref().map(|v| v.to_js_string()).unwrap_or_default();
                let n = Self::arg(&args, 0).to_num().max(0.0) as usize;
                let fill = args.get(1).map(|v| v.to_js_string()).unwrap_or_else(|| " ".to_string());
                let mut out = s;
                let fl: Vec<char> = fill.chars().collect();
                if fl.is_empty() { return Ok(Value::str(out)); }
                let mut k = 0;
                while out.chars().count() < n {
                    out.push(fl[k % fl.len()]);
                    k += 1;
                }
                return Ok(Value::str(out));
            }
            "string.localeCompare" => {
                let a = self.this_val.as_ref().map(|v| v.to_js_string()).unwrap_or_default();
                let b = Self::arg(&args, 0).to_js_string();
                return Ok(Value::Num(match a.cmp(&b) { std::cmp::Ordering::Less => -1.0, std::cmp::Ordering::Equal => 0.0, std::cmp::Ordering::Greater => 1.0 }));
            }
            "num.toString" => {
                let n = match &self.this_val { Some(Value::Num(x)) => *x, _ => 0.0 };
                let radix = args.get(0).map(|v| v.to_num() as u32).unwrap_or(10).max(2).min(36);
                if radix == 10 {
                    if n.fract() == 0.0 && n.abs() < 1e15 { return Ok(Value::str(format!("{}", n as i64))); }
                    return Ok(Value::str(format!("{}", n)));
                }
                const DIG: &[u8] = b"0123456789abcdefghijklmnopqrstuvwxyz";
                if !(n.is_finite()) { return Ok(Value::str(n.to_string())); }
                let neg = n < 0.0;
                let mut x = n.abs();
                let mut ip = x.floor();
                let mut frac = x - ip;
                let mut int_part = String::new();
                if ip == 0.0 { int_part.push('0'); }
                while ip >= 1.0 {
                    let d = (ip % radix as f64) as usize;
                    int_part.push(DIG[d.min(35)] as char);
                    ip = (ip / radix as f64).floor();
                }
                let int_part: String = int_part.chars().rev().collect();
                let mut out = int_part;
                if frac > 0.0 {
                    out.push('.');
                    let mut i = 0;
                    while frac > 1e-15 && i < 16 {
                        frac *= radix as f64;
                        let d = frac.floor() as usize;
                        out.push(DIG[d.min(35)] as char);
                        frac -= d as f64;
                        i += 1;
                    }
                }
                if neg { out.insert(0, '-'); }
                return Ok(Value::str(out));
            }
            "num.toFixed" => {
                let n = match &self.this_val { Some(Value::Num(x)) => *x, _ => 0.0 };
                let d = args.get(0).map(|v| v.to_num().max(0.0) as usize).unwrap_or(0);
                return Ok(Value::str(format!("{:.*}", d, n)));
            }
            "num.toPrecision" => {
                let n = match &self.this_val { Some(Value::Num(x)) => *x, _ => 0.0 };
                let d = args.get(0).map(|v| v.to_num().max(1.0) as usize).unwrap_or(1);
                return Ok(Value::str(format!("{:.*}", d.saturating_sub(1), n)));
            }
            "num.valueOf" => return Ok(self.this_val.clone().unwrap_or(Value::Num(0.0))),
            "Date.now" => {
                let ms = std::time::SystemTime::now()
                    .duration_since(std::time::UNIX_EPOCH)
                    .map(|d| d.as_millis() as f64)
                    .unwrap_or(0.0);
                return Ok(Value::Num(ms));
            }
            "Date.parse" => {
                let s = Self::arg(&args, 0).to_js_string();
                // 常见格式：RFC3339 / ISO，简单解析不了就返回 NaN
                let v = s.trim();
                let num = if let Some((y, rest)) = v.split_once('-') {
                    let y: i64 = y.parse().unwrap_or(0);
                    let parts: Vec<&str> = rest.split(|c| c == '-' || c == 'T' || c == ':' || c == 'Z' || c == ' ').filter(|x| !x.is_empty()).collect();
                    let mo: i64 = parts.get(0).and_then(|x| x.parse().ok()).unwrap_or(1);
                    let d: i64 = parts.get(1).and_then(|x| x.parse().ok()).unwrap_or(1);
                    let hh: i64 = parts.get(2).and_then(|x| x.parse().ok()).unwrap_or(0);
                    let mm: i64 = parts.get(3).and_then(|x| x.parse().ok()).unwrap_or(0);
                    let ss: i64 = parts.get(4).and_then(|x| x.parse().ok()).unwrap_or(0);
                    // 粗略按 UTC 天数换算
                    ((y * 365 + mo * 30 + d) * 86400 + hh * 3600 + mm * 60 + ss) as f64 * 1000.0
                } else {
                    f64::NAN
                };
                return Ok(Value::Num(num));
            }
            "Error.ctor" => {
                let msg = Self::arg(&args, 0).to_js_string();
                if std::env::var("PRISM_JS_TRACE").is_ok() && msg.contains("React error #156") {
                    eprintln!("[err156:new] stack={:?}", self.call_stack);
                }
                let obj = self.make_obj_with(
                    ObjKind::Plain,
                    vec![
                        ("message", Value::str(msg.clone())),
                        ("name", Value::str("Error")),
                        ("stack", Value::str(format!("Error: {msg}"))),
                    ],
                );
                Ok(obj)
            }
            "noop" => Ok(Value::Undef),
            // ---- Object ----
            "object.keys" | "object.values" | "object.entries" | "object.getOwnPropertyNames" => {
                let obj = Self::arg(&args, 0);
                let keys: Vec<String> = match &obj {
                    Value::Obj(rc) => {
                        let b = rc.borrow();
                        let mut ks = Self::own_prop_names(&b.props);
                        ks.sort_by_key(|k| k.parse::<usize>().unwrap_or(usize::MAX));
                        ks
                    }
                    Value::Func(f) => {
                        let mut ks = Self::own_prop_names(&f.props.borrow());
                        ks.sort_by_key(|k| k.parse::<usize>().unwrap_or(usize::MAX));
                        ks
                    }
                    _ => Vec::new(),
                };
                if name == "object.getOwnPropertyNames" {
                    let mut ks = keys;
                    if matches!(&obj, Value::Obj(rc) if matches!(rc.borrow().kind, ObjKind::Arr)) {
                        ks.push("length".into());
                    }
                    let vals: Vec<Value> = ks.iter().map(|k| Value::str(k.clone())).collect();
                    return Ok(Self::make_array(&vals));
                }
                if name == "object.keys" {
                    let vals: Vec<Value> = keys.iter().map(|k| Value::str(k.clone())).collect();
                    return Ok(Self::make_array(&vals));
                }
                let mut vals: Vec<Value> = Vec::new();
                for (i, k) in keys.iter().enumerate() {
                    let v = self.get_prop(&obj, k);
                    if name == "object.values" {
                        vals.push(v);
                    } else {
                        let pair = Self::make_array(&[Value::str(k.clone()), v]);
                        vals.push(pair);
                    }
                    let _ = i;
                }
                return Ok(Self::make_array(&vals));
            }
            "object.assign" => {
                let target = Self::arg(&args, 0);
                if let Value::Func(tf) = &target {
                    for src in args.iter().skip(1) {
                        let keys: Vec<String> = if let Value::Obj(rc) = src {
                            let b = rc.borrow();
                            let mut ks: Vec<String> = b.props.iter().filter_map(|(k, _)| {
                                if k.starts_with("__get__") { Some(k[7..].to_string()) }
                                else if k.starts_with("__set__") { Some(k[7..].to_string()) }
                                else if !k.starts_with("__") { Some(k.clone()) } else { None }
                            }).collect();
                            ks.sort(); ks.dedup(); ks.retain(|k| k != "length"); ks
                        } else { Vec::new() };
                        for k in keys {
                            if k == "__proto__" { continue; }
                            let v = self.get_prop(src, &k);
                            tf.props.borrow_mut().insert(k, v);
                        }
                    }
                    return Ok(target);
                }
                if let Value::Obj(t) = &target {
                    for src in args.iter().skip(1) {
                        let keys: Vec<String> = if let Value::Obj(rc) = src {
                            let b = rc.borrow();
                            let mut ks: Vec<String> = b.props.iter().filter_map(|(k, _)| {
                                if k.starts_with("__get__") { Some(k[7..].to_string()) }
                                else if k.starts_with("__set__") { Some(k[7..].to_string()) }
                                else if !k.starts_with("__") { Some(k.clone()) } else { None }
                            }).collect();
                            ks.sort();
                            ks.dedup();
                            ks.retain(|k| k != "length");
                            ks
                        } else { Vec::new() };
                        for k in keys {
                            if k == "__proto__" { continue; }
                            let v = self.get_prop(src, &k);
                            t.borrow_mut().props.insert(k, v);
                        }
                    }
                }
                Ok(target)
            }
            "object.create" => {
                let proto = Self::arg(&args, 0);
                let mut h = HashMap::new();
                h.insert("__proto__".to_string(), proto);
                Ok(Value::Obj(Rc::new(RefCell::new(Obj { props: h, kind: ObjKind::Plain }))))
            }
            "object.defineProperty" => {
                let obj = Self::arg(&args, 0);
                let key = Self::arg(&args, 1).to_js_string();
                let desc = Self::arg(&args, 2);
                if let Value::Obj(rc) = &desc {
                    let props: Vec<(String, Value)> = rc.borrow().props.iter().map(|(k, v)| (k.clone(), v.clone())).collect();
                    if let Value::Obj(o) = &obj {
                        let mut b = o.borrow_mut();
                        for (k, v) in props {
                            if k == "value" { b.props.insert(key.clone(), v); }
                            else if k == "get" || k == "set" { b.props.insert(format!("__{}__{}", k, key), v); }
                        }
                    } else if let Value::Func(f) = &obj {
                        let mut b = f.props.borrow_mut();
                        for (k, v) in props {
                            if k == "value" { b.insert(key.clone(), v); }
                            else if k == "get" || k == "set" { b.insert(format!("__{}__{}", k, key), v); }
                        }
                    }
                }
                Ok(obj)
            }
            "object.defineProperties" => {
                let obj = Self::arg(&args, 0);
                let descs = Self::arg(&args, 1);
                if let Value::Obj(rc) = &descs {
                    let entries: Vec<(String, Value)> = rc.borrow().props.iter().filter(|(k, _)| !k.starts_with("__")).map(|(k, v)| (k.clone(), v.clone())).collect();
                    for (k, d) in entries {
                        self.call_native("object.defineProperty", vec![obj.clone(), Value::str(k), d])?;
                    }
                }
                Ok(obj)
            }
            "object.getOwnPropertyDescriptor" => {
                let obj = Self::arg(&args, 0);
                let key = Self::arg(&args, 1).to_js_string();
                if let Value::Obj(rc) = &obj {
                    let (val, getter, setter) = {
                        let b = rc.borrow();
                        (b.props.get(&key).cloned(), b.props.get(&format!("__get__{key}")).cloned(), b.props.get(&format!("__set__{key}")).cloned())
                    };
                    if let Some(v) = val {
                        return Ok(self.make_obj_with(ObjKind::Plain, vec![
                            ("value", v), ("writable", Value::Bool(true)), ("enumerable", Value::Bool(true)), ("configurable", Value::Bool(true)),
                        ]));
                    }
                    if getter.is_some() || setter.is_some() {
                        let mut pairs = vec![("enumerable", Value::Bool(true)), ("configurable", Value::Bool(true))];
                        if let Some(g) = getter { pairs.push(("get", g)); }
                        if let Some(st) = setter { pairs.push(("set", st)); }
                        return Ok(self.make_obj_with(ObjKind::Plain, pairs));
                    }
                }
                Ok(Value::Undef)
            }
            "object.getOwnPropertySymbols" => Ok(Self::make_array(&[])),
            "object.getPrototypeOf" => {
                let obj = Self::arg(&args, 0);
                if let Value::Obj(rc) = &obj {
                    return Ok(rc.borrow().props.get("__proto__").cloned().unwrap_or(Value::Null));
                }
                Ok(Value::Null)
            }
            "object.setPrototypeOf" => {
                let obj = Self::arg(&args, 0);
                let proto = Self::arg(&args, 1);
                if let Value::Obj(rc) = &obj {
                    rc.borrow_mut().props.insert("__proto__".into(), proto);
                }
                Ok(obj)
            }
            "object.freeze" | "object.seal" => Ok(Self::arg(&args, 0)),
            "object.isFrozen" | "object.isSealed" => Ok(Value::Bool(true)),
            "object.is" => {
                let a = Self::arg(&args, 0);
                let b = Self::arg(&args, 1);
                Ok(Value::Bool(self.binop("===", a, b).truthy()))
            }
            "object.hasOwn" => {
                let obj = Self::arg(&args, 0);
                let key = Self::arg(&args, 1).to_js_string();
                let hit = match &obj {
                    Value::Obj(rc) => Self::props_has_key(&rc.borrow().props, &key),
                    Value::Func(f) => Self::props_has_key(&f.props.borrow(), &key),
                    _ => false,
                };
                Ok(Value::Bool(hit))
            }
            "object.fromEntries" => {
                let items = iterate(&Self::arg(&args, 0));
                let mut h = HashMap::new();
                for it in items {
                    let pair = iterate(&it);
                    if let Some(k) = pair.first() {
                        h.insert(k.to_js_string(), pair.get(1).cloned().unwrap_or(Value::Undef));
                    }
                }
                Ok(Value::Obj(Rc::new(RefCell::new(Obj { props: h, kind: ObjKind::Plain }))))
            }
            "object.hasOwnProperty" => {
                let this = self.this_val.clone().unwrap_or(Value::Undef);
                let key = Self::arg(&args, 0).to_js_string();
                let hit = match &this {
                    Value::Obj(rc) => Self::props_has_key(&rc.borrow().props, &key),
                    Value::Func(f) => Self::props_has_key(&f.props.borrow(), &key),
                    _ => false,
                };
                Ok(Value::Bool(hit))
            }
            "object.toString" => Ok(Value::str("[object Object]")),
            "object.valueOf" => Ok(self.this_val.clone().unwrap_or(Value::Undef)),
            "object.isPrototypeOf" => Ok(Value::Bool(false)),
            "object.propertyIsEnumerable" => Ok(Value::Bool(true)),
            "currentScript.getAttribute" => {
                let key = Self::arg(&args, 0).to_js_string();
                if key == "src" {
                    return Ok(self.current_script.clone().map(Value::str).unwrap_or(Value::Undef));
                }
                return Ok(Value::Undef);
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
            "setTimeout" | "setInterval" => {
                let interval = name == "setInterval";
                let delay_ms = args.get(1).map(|v| v.to_num()).unwrap_or(0.0).max(0.0).min(86_400_000.0);
                let delay = std::time::Duration::from_secs_f64(if interval { delay_ms.max(1.0) } else { delay_ms } / 1000.0);
                if let Some(f) = args.first().cloned() {
                    if matches!(f, Value::Func(_)) {
                        let id = self.state.next_timer_id;
                        self.state.next_timer_id += 1;
                        let extra_args: Vec<Value> = args.iter().skip(2).cloned().collect();
                        self.state.timers.push(TimerEntry {
                            id,
                            callback: f,
                            args: extra_args,
                            due: std::time::Instant::now() + delay,
                            interval: if interval { Some(delay) } else { None },
                        });
                        return Ok(Value::Num(id as f64));
                    }
                }
                Ok(Value::Num(0.0))
            }
            "clearTimeout" | "clearInterval" => {
                let id = args.first().map(|v| v.to_num() as u64).unwrap_or(0);
                self.state.timers.retain(|t| t.id != id);
                Ok(Value::Undef)
            }
            "queueMicrotask" => {
                if let Some(cb) = args.first().cloned() {
                    let dummy = self.make_promise(Value::Undef);
                    self.micro.push((dummy, Value::Undef, cb));
                }
                Ok(Value::Undef)
            }
            "performance.now" => Ok(Value::Num(self.start_time.elapsed().as_secs_f64() * 1000.0)),
            "JSON.parse" => {
                let s = Self::arg(&args, 0).to_js_string();
                let out = json_parse(&s);
                if std::env::var("PRISM_JS_TRACE").is_ok() {
                    eprintln!("[js:JSON.parse] in_len={} head={:?} out={}", s.chars().count(), s.chars().take(50).collect::<String>(), out.to_display().chars().take(80).collect::<String>());
                }
                Ok(out)
            }
            "JSON.stringify" => {
                let v = Self::arg(&args, 0);
                fn esc(s: &str) -> String {
                    let mut o = String::from("\"");
                    for c in s.chars() {
                        match c {
                            '"' => o.push_str("\\\""),
                            '\\' => o.push_str("\\\\"),
                            '\n' => o.push_str("\\n"),
                            '\r' => o.push_str("\\r"),
                            '\t' => o.push_str("\\t"),
                            c if (c as u32) < 0x20 => o.push_str(&format!("\\u{:04x}", c as u32)),
                            c => o.push(c),
                        }
                    }
                    o.push('"');
                    o
                }
                fn ser(v: &Value) -> Option<String> {
                    match v {
                        Value::Undef | Value::Func(_) => None,
                        Value::Null => Some("null".into()),
                        Value::Bool(b) => Some(b.to_string()),
                        Value::Num(n) => Some(if n.is_finite() { format!("{}", n) } else { "null".into() }),
                        Value::Str(s) => Some(esc(s)),
                        Value::Obj(rc) => {
                            let b = rc.borrow();
                            if matches!(b.kind, ObjKind::Arr) {
                                let len = b.props.get("length").map(|v| v.to_num().max(0.0) as usize).unwrap_or(0);
                                let mut parts = Vec::new();
                                for i in 0..len {
                                    let x = b.props.get(&i.to_string()).cloned().unwrap_or(Value::Undef);
                                    parts.push(ser(&x).unwrap_or_else(|| "null".into()));
                                }
                                Some(format!("[{}]", parts.join(",")))
                            } else {
                                let mut ks: Vec<&String> = b.props.keys().filter(|k| !k.starts_with("__")).collect();
                                ks.sort();
                                let mut parts = Vec::new();
                                for k in ks {
                                    if let Some(x) = b.props.get(k) {
                                        if let Some(sv) = ser(x) {
                                            parts.push(format!("{}:{}", esc(k), sv));
                                        }
                                    }
                                }
                                Some(format!("{{{}}}", parts.join(",")))
                            }
                        }
                    }
                }
                Ok(Value::str(ser(&v).unwrap_or_else(|| "undefined".into())))
            }
            "textEncoder.ctor" => {
                let enc = self.native("textEncoder.encode", 1);
                let obj = self.make_obj_with(ObjKind::Plain, vec![
                    ("encoding", Value::str("utf-8")),
                    ("encode", enc),
                ]);
                self.set_ctor_proto(&obj, "TextEncoder");
                Ok(obj)
            }
            "textDecoder.ctor" => {
                let dec = self.native("textDecoder.decode", 2);
                let obj = self.make_obj_with(ObjKind::Plain, vec![
                    ("encoding", Value::str("utf-8")),
                    ("decode", dec),
                ]);
                self.set_ctor_proto(&obj, "TextDecoder");
                Ok(obj)
            }
            "textEncoder.encode" => {
                let s = Self::arg(&args, 0).to_js_string();
                let v = self.make_typed(s.as_bytes().iter().map(|b| *b as f64).collect(), 1, "u8");
                self.set_ctor_proto(&v, "Uint8Array");
                Ok(v)
            }
            "textDecoder.decode" => {
                let input = Self::arg(&args, 0);
                let bytes: Vec<u8> = if let Value::Obj(rc) = &input {
                    let len = rc.borrow().props.get("length").map(|v| v.to_num().max(0.0) as usize).unwrap_or(0);
                    (0..len).map(|i| rc.borrow().props.get(&i.to_string()).map(|v| v.to_num() as u8).unwrap_or(0)).collect()
                } else if let Value::Str(s) = &input {
                    s.as_bytes().to_vec()
                } else {
                    Vec::new()
                };
                Ok(Value::str(String::from_utf8_lossy(&bytes).to_string()))
            }
            "typed.ctor" => {
                let a0 = Self::arg(&args, 0);
                let mut vals: Vec<f64> = match &a0 {
                    Value::Num(n) => vec![0.0; (*n).max(0.0) as usize],
                    Value::Obj(rc)
                        if rc.borrow().props.get("__arrayBuffer").is_some()
                            || rc.borrow().props.get("__typed").is_some() =>
                    {
                        let src_len = if rc.borrow().props.get("__arrayBuffer").is_some() {
                            rc.borrow().props.get("byteLength").map(|v| v.to_num().max(0.0) as usize).unwrap_or(0)
                        } else {
                            rc.borrow().props.get("length").map(|v| v.to_num().max(0.0) as usize).unwrap_or(0)
                        };
                        let off = if args.len() > 1 { args[1].to_num().max(0.0) as usize } else { 0 };
                        let len = if args.len() > 2 {
                            args[2].to_num().max(0.0) as usize
                        } else {
                            src_len.saturating_sub(off)
                        };
                        let end = (off + len).min(src_len);
                        (off..end)
                            .map(|i| rc.borrow().props.get(&i.to_string()).map(|v| v.to_num()).unwrap_or(0.0))
                            .collect()
                    }
                    Value::Obj(rc) if matches!(rc.borrow().kind, ObjKind::Arr) => {
                        let len = rc.borrow().props.get("length").map(|v| v.to_num().max(0.0) as usize).unwrap_or(0);
                        (0..len).map(|i| rc.borrow().props.get(&i.to_string()).map(|v| v.to_num()).unwrap_or(0.0)).collect()
                    }
                    _ => Vec::new(),
                };
                vals.truncate(1 << 20);
                let cname = if self.native_ctor.is_empty() { "Uint8Array".to_string() } else { self.native_ctor.clone() };
                let tag = match cname.as_str() {
                    "Int8Array" => "i8",
                    "Uint8ClampedArray" => "u8c",
                    "Uint16Array" => "u16",
                    "Int16Array" => "i16",
                    "Uint32Array" => "u32",
                    "Int32Array" => "i32",
                    "Float32Array" => "f32",
                    "Float64Array" => "f64",
                    _ => "u8",
                };
                let v = self.make_typed(vals, 1, tag);
                self.set_ctor_proto(&v, &cname);
                Ok(v)
            }
            "typed.indexOf" => {
                let needle = Self::arg(&args, 0).to_num();
                let this_obj = self.this_val.clone();
                if let Some(Value::Obj(me)) = &this_obj {
                    let len = me.borrow().props.get("length").map(|x| x.to_num().max(0.0) as usize).unwrap_or(0);
                    let start = args.get(1).map(|v| v.to_num().max(0.0) as usize).unwrap_or(0);
                    for i in start..len {
                        let v = me.borrow().props.get(&i.to_string()).map(|v| v.to_num()).unwrap_or(0.0);
                        if v == needle { return Ok(Value::Num(i as f64)); }
                    }
                }
                Ok(Value::Num(-1.0))
            }
            "typed.includes" => {
                let needle = Self::arg(&args, 0).to_num();
                let this_obj = self.this_val.clone();
                if let Some(Value::Obj(me)) = &this_obj {
                    let len = me.borrow().props.get("length").map(|x| x.to_num().max(0.0) as usize).unwrap_or(0);
                    for i in 0..len {
                        let v = me.borrow().props.get(&i.to_string()).map(|v| v.to_num()).unwrap_or(0.0);
                        if v == needle { return Ok(Value::Bool(true)); }
                    }
                }
                Ok(Value::Bool(false))
            }
            "typed.set" => {
                let src = Self::arg(&args, 0);
                let off = Self::arg(&args, 1).to_num().max(0.0) as usize;
                let items = iterate(&src);
                if let Some(Value::Obj(me)) = &self.this_val {
                    for (i, v) in items.iter().enumerate() {
                        me.borrow_mut().props.insert((off + i).to_string(), Value::Num(v.to_num()));
                        let need = off + i + 1;
                        let len = me.borrow().props.get("length").map(|x| x.to_num() as usize).unwrap_or(0);
                        if need > len { me.borrow_mut().props.insert("length".into(), Value::Num(need as f64)); }
                    }
                }
                Ok(Value::Undef)
            }
            "typed.subarray" | "typed.slice" => {
                let start = Self::arg(&args, 0).to_num();
                let endv = args.get(1).map(|v| v.to_num()).unwrap_or(f64::NAN);
                if let Some(Value::Obj(me)) = &self.this_val {
                    let len = me.borrow().props.get("length").map(|x| x.to_num().max(0.0) as usize).unwrap_or(0);
                    let st = if start.is_nan() || start < 0.0 { 0 } else { (start as usize).min(len) };
                    let en = if endv.is_nan() { len } else { (endv.max(0.0) as usize).min(len) };
                    let vals: Vec<f64> = (st..en).map(|i| me.borrow().props.get(&i.to_string()).map(|v| v.to_num()).unwrap_or(0.0)).collect();
                    let out = self.make_typed(vals, 1, "u8");
                    self.set_ctor_proto(&out, "Uint8Array");
                    return Ok(out);
                }
                Ok(Value::Undef)
            }
            "typed.join" => {
                let sep = args.first().map(|v| v.to_js_string()).unwrap_or_else(|| ",".into());
                let items = self.this_array_items();
                Ok(Value::str(items.iter().map(|v| v.to_js_string()).collect::<Vec<_>>().join(&sep)))
            }
            "typed.forEach" => {
                let cb = Self::arg(&args, 0);
                let this_obj = self.this_val.clone();
                if let Some(Value::Obj(me)) = &this_obj {
                    let len = me.borrow().props.get("length").map(|x| x.to_num().max(0.0) as usize).unwrap_or(0);
                    for i in 0..len {
                        let v = me.borrow().props.get(&i.to_string()).cloned().unwrap_or(Value::Num(0.0));
                        let _ = self.call_value(cb.clone(), vec![v, Value::Num(i as f64), this_obj.clone().unwrap()]);
                    }
                }
                Ok(Value::Undef)
            }
            "arrayBuffer.ctor" => {
                let n = Self::arg(&args, 0).to_num().max(0.0) as usize;
                let mut h = HashMap::new();
                for i in 0..n { h.insert(i.to_string(), Value::Num(0.0)); }
                h.insert("byteLength".into(), Value::Num(n as f64));
                h.insert("length".into(), Value::Num(n as f64));
                h.insert("__arrayBuffer".into(), Value::Bool(true));
                let v = Value::Obj(Rc::new(RefCell::new(Obj { props: h, kind: ObjKind::Plain })));
                self.set_ctor_proto(&v, "ArrayBuffer");
                Ok(v)
            }
            "arrayBuffer.isView" => {
                let is_view = matches!(&Self::arg(&args, 0), Value::Obj(rc) if rc.borrow().props.get("__typed").is_some());
                Ok(Value::Bool(is_view))
            }
            "arrayBuffer.slice" => Ok(self.this_val.clone().unwrap_or(Value::Undef)),
            "readableStream.ctor" => {
                let source = Self::arg(&args, 0);
                let stream = self.make_obj_with(ObjKind::Plain, vec![
                    ("__streamChunks", Value::Obj(Rc::new(RefCell::new(Obj { props: HashMap::new(), kind: ObjKind::Arr })))),
                    ("__streamClosed", Value::Bool(false)),
                    ("__streamStarted", Value::Bool(false)),
                ]);
                self.set_ctor_proto(&stream, "ReadableStream");
                let c_enq = self.native("streamController.enqueue", 1);
                let c_close = self.native("streamController.close", 0);
                let c_err = self.native("streamController.error", 1);
                let controller = self.make_obj_with(ObjKind::Plain, vec![
                    ("__stream", stream.clone()),
                    ("enqueue", c_enq),
                    ("close", c_close),
                    ("error", c_err),
                    ("desiredSize", Value::Num(1.0)),
                ]);
                if let Value::Obj(src) = &source {
                    let start = src.borrow().props.get("start").cloned();
                    if let Some(f) = start {
                        if matches!(f, Value::Func(_)) {
                            let saved = self.this_val.take();
                            self.this_val = Some(source.clone());
                            let _ = self.call_value(f, vec![controller]);
                            self.this_val = saved;
                        }
                    }
                }
                Ok(stream)
            }
            "streamController.enqueue" => {
                {
                    let stream = self.this_prop("__stream");
                    if let Value::Obj(s) = &stream {
                        let chunks = s.borrow().props.get("__streamChunks").cloned();
                        if let Some(Value::Obj(arr)) = chunks {
                            let len = arr.borrow().props.get("length").map(|v| v.to_num() as usize).unwrap_or(0);
                            arr.borrow_mut().props.insert(len.to_string(), Self::arg(&args, 0));
                            arr.borrow_mut().props.insert("length".into(), Value::Num((len + 1) as f64));
                        }
                    }
                }
                Ok(Value::Undef)
            }
            "streamController.close" => {
                if let Value::Obj(s) = self.this_prop("__stream") {
                    s.borrow_mut().props.insert("__streamClosed".into(), Value::Bool(true));
                }
                Ok(Value::Undef)
            }
            "streamController.error" => Ok(Value::Undef),
            "readableStream.getReader" => {
                let stream = self.this_val.clone().unwrap_or(Value::Undef);
                let r_read = self.native("reader.read", 0);
                let r_cancel = self.native("reader.cancel", 0);
                let r_rel = self.native("reader.releaseLock", 0);
                let reader = self.make_obj_with(ObjKind::Plain, vec![
                    ("__readerStream", stream),
                    ("read", r_read),
                    ("cancel", r_cancel),
                    ("releaseLock", r_rel),
                ]);
                Ok(reader)
            }
            "reader.read" => {
                let stream = self.this_prop("__readerStream");
                let mut done = true;
                let mut value = Value::Undef;
                if let Value::Obj(s) = &stream {
                    let chunks = s.borrow().props.get("__streamChunks").cloned();
                    if let Some(Value::Obj(arr)) = chunks {
                        let len = arr.borrow().props.get("length").map(|v| v.to_num() as usize).unwrap_or(0);
                        if len > 0 {
                            done = false;
                            value = arr.borrow().props.get("0").cloned().unwrap_or(Value::Undef);
                            let mut rem: Vec<Value> = (1..len).filter_map(|i| arr.borrow().props.get(&i.to_string()).cloned()).collect();
                            let mut h = HashMap::new();
                            for (i, v) in rem.iter().enumerate() { h.insert(i.to_string(), v.clone()); }
                            h.insert("length".into(), Value::Num(rem.len() as f64));
                            *arr.borrow_mut() = Obj { props: h, kind: ObjKind::Arr };
                        }
                    }
                }
                let res = self.make_obj_with(ObjKind::Plain, vec![
                    ("done", Value::Bool(done)),
                    ("value", value),
                ]);
                Ok(self.make_promise(res))
            }
            "reader.cancel" | "reader.releaseLock" => Ok(Value::Undef),
            "readableStream.cancel" => Ok(Value::Undef),
            "URL.ctor" => {
                let raw = Self::arg(&args, 0).to_js_string();
                let base = match args.get(1) {
                    Some(Value::Undef) | None => None,
                    Some(v) => Some(v.to_js_string()),
                };
                if std::env::var("PRISM_JS_TRACE").is_ok() { eprintln!("[URL] raw={:?} base={:?}", raw, base); }
                let (protocol, hostname, port, pathname, search, hash) = Self::url_parse(&raw, base.as_deref());
                let host = if port.is_empty() { hostname.clone() } else { format!("{hostname}:{port}") };
                let origin = if protocol.is_empty() || host.is_empty() { "null".to_string() } else { format!("{protocol}//{host}") };
                let href = format!("{origin}{pathname}{search}{hash}");
                let mut h = HashMap::new();
                h.insert("href".into(), Value::str(href.clone()));
                h.insert("protocol".into(), Value::str(protocol));
                h.insert("host".into(), Value::str(host));
                h.insert("hostname".into(), Value::str(hostname));
                h.insert("port".into(), Value::str(port));
                h.insert("pathname".into(), Value::str(pathname));
                h.insert("search".into(), Value::str(search));
                h.insert("hash".into(), Value::str(hash));
                h.insert("origin".into(), Value::str(origin));
                h.insert("username".into(), Value::str(String::new()));
                h.insert("password".into(), Value::str(String::new()));
                h.insert("searchParams".into(), self.call_native("URLSearchParams.ctor", vec![Value::str(match h.get("search") { Some(Value::Str(s2)) => s2.to_string(), _ => String::new() })] )?);
                h.insert("toString".into(), self.native("url.toString", 0));
                h.insert("toJSON".into(), self.native("url.toString", 0));
                return Ok(Value::Obj(Rc::new(RefCell::new(Obj { props: h, kind: ObjKind::Plain }))));
            }
            "url.toString" => {
                if let Some(Value::Obj(o)) = &self.this_val {
                    return Ok(o.borrow().props.get("href").cloned().unwrap_or(Value::str("")));
                }
                return Ok(Value::str(""));
            }
            "URLSearchParams.ctor" => {
                let raw = Self::arg(&args, 0).to_js_string();
                let s2 = raw.strip_prefix('?').unwrap_or(&raw).to_string();
                let mut h = HashMap::new();
                h.insert("__usp_raw".into(), Value::str(s2));
                h.insert("toString".into(), self.native("usp.toString", 0));
                h.insert("get".into(), self.native("usp.get", 1));
                h.insert("has".into(), self.native("usp.has", 1));
                h.insert("append".into(), self.native("usp.append", 2));
                h.insert("set".into(), self.native("usp.set", 2));
                h.insert("delete".into(), self.native("usp.delete", 1));
                h.insert("forEach".into(), self.native("usp.forEach", 1));
                return Ok(Value::Obj(Rc::new(RefCell::new(Obj { props: h, kind: ObjKind::Plain }))));
            }
            "usp.toString" => {
                if let Some(Value::Obj(o)) = &self.this_val {
                    return Ok(o.borrow().props.get("__usp_raw").cloned().unwrap_or(Value::str("")));
                }
                return Ok(Value::str(""));
            }
            "usp.get" => {
                let key = Self::arg(&args, 0).to_js_string();
                if let Some(Value::Obj(o)) = &self.this_val {
                    let raw = match o.borrow().props.get("__usp_raw").cloned() { Some(Value::Str(s2)) => s2.to_string(), _ => String::new() };
                    for pair in raw.split('&') {
                        if let Some((k, v)) = pair.split_once('=') {
                            if k == key { return Ok(Value::str(v.to_string())); }
                        } else if pair == key {
                            return Ok(Value::str(""));
                        }
                    }
                }
                return Ok(Value::Null);
            }
            "usp.has" => {
                let key = Self::arg(&args, 0).to_js_string();
                if let Some(Value::Obj(o)) = &self.this_val {
                    let raw = match o.borrow().props.get("__usp_raw").cloned() { Some(Value::Str(s2)) => s2.to_string(), _ => String::new() };
                    let hit = raw.split('&').any(|p| p.split_once('=').map(|(k,_)| k == key).unwrap_or(p == key));
                    return Ok(Value::Bool(hit));
                }
                return Ok(Value::Bool(false));
            }
            "usp.append" | "usp.set" | "usp.delete" => {
                let key = Self::arg(&args, 0).to_js_string();
                let val = Self::arg(&args, 1).to_js_string();
                if let Some(Value::Obj(o)) = &self.this_val {
                    let mut raw = match o.borrow().props.get("__usp_raw").cloned() { Some(Value::Str(s2)) => s2.to_string(), _ => String::new() };
                    let mut pairs: Vec<(String,String)> = raw.split('&').filter(|p| !p.is_empty()).map(|p| match p.split_once('=') { Some((k,v)) => (k.to_string(), v.to_string()), None => (p.to_string(), String::new()) }).collect();
                    if name == "usp.append" { pairs.push((key, val)); }
                    else if name == "usp.set" { let mut done=false; let mut out=Vec::new(); for (k,v) in pairs.into_iter() { if k == key { if !done { out.push((k.clone(), val.clone())); done=true; } } else { out.push((k,v)); } } if !done { out.push((key,val)); } pairs=out; }
                    else { pairs.retain(|(k,_)| *k != key); }
                    raw = pairs.into_iter().map(|(k,v)| format!("{k}={v}")).collect::<Vec<_>>().join("&");
                    o.borrow_mut().props.insert("__usp_raw".into(), Value::str(raw));
                }
                return Ok(Value::Undef);
            }
            "usp.forEach" => { return Ok(Value::Undef); }
            "location.toString" => {
                if let Some(Value::Obj(o)) = &self.this_val {
                    return Ok(o.borrow().props.get("href").cloned().unwrap_or(Value::str("")));
                }
                return Ok(Value::str(""));
            }
            "history.pushState" => {
                let state = args.get(0).cloned().unwrap_or(Value::Undef);
                let rel = match args.get(2) {
                    Some(Value::Null) | Some(Value::Undef) | None => None,
                    Some(v) => Some(v.to_js_string()),
                };
                self.history_apply(false, state, rel);
                Ok(Value::Undef)
            }
            "history.replaceState" => {
                let state = args.get(0).cloned().unwrap_or(Value::Undef);
                let rel = match args.get(2) {
                    Some(Value::Null) | Some(Value::Undef) | None => None,
                    Some(v) => Some(v.to_js_string()),
                };
                self.history_apply(true, state, rel);
                Ok(Value::Undef)
            }
            "history.back" => { self.history_go(-1); Ok(Value::Undef) }
            "history.forward" => { self.history_go(1); Ok(Value::Undef) }
            "history.go" => { let d = Self::arg(&args, 0).to_num() as i64; self.history_go(d); Ok(Value::Undef) }
            "navigation.entries" => {
                self.ensure_history();
                let snapshot: Vec<(String, Value)> = self.history_entries.clone();
                let items: Vec<Value> = snapshot.iter().enumerate().map(|(i, (u, _st))| {
                    self.make_obj_with(ObjKind::Plain, vec![
                        ("url", Value::str(u.clone())),
                        ("index", Value::Num(i as f64)),
                        ("id", Value::str(format!("entry-{i}"))),
                        ("key", Value::str(format!("key-{i}"))),
                        ("sameDocument", Value::Bool(true)),
                    ])
                }).collect();
                Ok(array_of(items))
            }
            "navigation.navigate" => {
                let rel = Self::arg(&args, 0).to_js_string();
                let (replace, state) = match args.get(1) {
                    Some(Value::Obj(o)) => {
                        let b = o.borrow();
                        let hist = b.props.get("history").map(|v| v.to_js_string()).unwrap_or_default();
                        (hist == "replace", b.props.get("state").cloned().unwrap_or(Value::Null))
                    }
                    _ => (false, Value::Null),
                };
                self.history_apply(replace, state, Some(rel));
                self.dispatch_with(0, "popstate", &[0], vec![("state", Value::Null)]);
                self.drain_microtasks();
                let entry = self.globals.get("navigation")
                    .and_then(|v| if let Value::Obj(o) = v { o.borrow().props.get("currentEntry").cloned() } else { None })
                    .unwrap_or(Value::Null);
                Ok(self.make_promise(entry))
            }
            "navigation.back" => { self.history_go(-1); Ok(self.make_promise(Value::Undef)) }
            "navigation.forward" => { self.history_go(1); Ok(self.make_promise(Value::Undef)) }
            "ws.ctor" => {
                let url = Self::arg(&args, 0).to_js_string();
                let handle = match crate::net::ws_connect(&url) {
                    Ok(h) => h,
                    Err(e) => {
                        let err = self.make_obj_with(ObjKind::Plain, vec![
                            ("type", Value::str("error")),
                            ("message", Value::str(e.clone())),
                            ("url", Value::str(url.clone())),
                        ]);
                        self.state.errors.push(format!("WebSocket: {e}"));
                        return Ok(err);
                    }
                };
                let id = self.state.next_ws_id;
                self.state.next_ws_id += 1;
                let send_fn = self.native("ws.send", 1);
                let close_fn = self.native("ws.close", 0);
                let add_fn = self.native("ws.addEventListener", 2);
                let rem_fn = self.native("ws.removeEventListener", 2);
                let obj = self.make_obj_with(ObjKind::Plain, vec![
                    ("url", Value::str(url)),
                    ("readyState", Value::Num(0.0)),
                    ("CONNECTING", Value::Num(0.0)),
                    ("OPEN", Value::Num(1.0)),
                    ("CLOSING", Value::Num(2.0)),
                    ("CLOSED", Value::Num(3.0)),
                    ("onopen", Value::Null),
                    ("onmessage", Value::Null),
                    ("onclose", Value::Null),
                    ("onerror", Value::Null),
                    ("send", send_fn),
                    ("close", close_fn),
                    ("addEventListener", add_fn),
                    ("removeEventListener", rem_fn),
                    ("__wsid", Value::Num(id as f64)),
                ]);
                self.state.ws.insert(id, WsJs { handle, obj: obj.clone() });
                Ok(obj)
            }
            "ws.send" => {
                let id = self.this_ws_id();
                if let Some(id) = id {
                    let data = Self::arg(&args, 0).to_js_string();
                    if let Some(w) = self.state.ws.get(&id) {
                        w.handle.send_text(data);
                    }
                }
                Ok(Value::Undef)
            }
            "ws.close" => {
                let id = self.this_ws_id();
                if let Some(id) = id {
                    if let Some(w) = self.state.ws.get(&id) {
                        if let Some(Value::Obj(o)) = Some(w.obj.clone()) {
                            o.borrow_mut().props.insert("readyState".into(), Value::Num(2.0));
                        }
                        w.handle.close();
                    }
                }
                Ok(Value::Undef)
            }
            "ws.addEventListener" => {
                let id = self.this_ws_id();
                if let Some(id) = id {
                    let ty = Self::arg(&args, 0).to_js_string();
                    if let Some(f) = args.get(1).cloned() {
                        self.state.ws_listeners.entry(id).or_default().entry(ty).or_default().push(f);
                    }
                }
                Ok(Value::Undef)
            }
            "ws.removeEventListener" => {
                let id = self.this_ws_id();
                if let Some(id) = id {
                    let ty = Self::arg(&args, 0).to_js_string();
                    if let Some(f) = args.get(1).cloned() {
                        if let Some(m) = self.state.ws_listeners.get_mut(&id) {
                            if let Some(list) = m.get_mut(&ty) {
                                list.retain(|x| !std::ptr::eq(x as *const _, &f as *const _));
                            }
                        }
                    }
                }
                Ok(Value::Undef)
            }
            "sse.ctor" => {
                let url = Self::arg(&args, 0).to_js_string();
                let handle = match crate::net::sse_connect(&url) {
                    Ok(h) => h,
                    Err(e) => {
                        self.state.errors.push(format!("EventSource: {e}"));
                        let err = self.make_obj_with(ObjKind::Plain, vec![
                            ("type", Value::str("error")),
                            ("message", Value::str(e)),
                            ("url", Value::str(url)),
                        ]);
                        return Ok(err);
                    }
                };
                let id = self.state.next_sse_id;
                self.state.next_sse_id += 1;
                let close_fn = self.native("sse.close", 0);
                let add_fn = self.native("sse.addEventListener", 2);
                let rem_fn = self.native("sse.removeEventListener", 2);
                let obj = self.make_obj_with(ObjKind::Plain, vec![
                    ("url", Value::str(url)),
                    ("withCredentials", Value::Bool(false)),
                    ("readyState", Value::Num(0.0)),
                    ("CONNECTING", Value::Num(0.0)),
                    ("OPEN", Value::Num(1.0)),
                    ("CLOSED", Value::Num(2.0)),
                    ("onopen", Value::Null),
                    ("onmessage", Value::Null),
                    ("onerror", Value::Null),
                    ("close", close_fn),
                    ("addEventListener", add_fn),
                    ("removeEventListener", rem_fn),
                    ("__sseid", Value::Num(id as f64)),
                ]);
                self.state.sse.insert(id, SseJs { handle, obj: obj.clone() });
                Ok(obj)
            }
            "sse.close" => {
                if let Some(id) = self.this_sse_id() {
                    if let Some(s) = self.state.sse.remove(&id) {
                        s.handle.close();
                        if let Value::Obj(o) = &s.obj {
                            o.borrow_mut().props.insert("readyState".into(), Value::Num(2.0));
                        }
                    }
                    self.state.sse_listeners.remove(&id);
                }
                Ok(Value::Undef)
            }
            "sse.addEventListener" => {
                if let Some(id) = self.this_sse_id() {
                    let ty = Self::arg(&args, 0).to_js_string();
                    if let Some(f) = args.get(1).cloned() {
                        self.state.sse_listeners.entry(id).or_default().entry(ty).or_default().push(f);
                    }
                }
                Ok(Value::Undef)
            }
            "sse.removeEventListener" => {
                if let Some(id) = self.this_sse_id() {
                    let ty = Self::arg(&args, 0).to_js_string();
                    if let Some(f) = args.get(1).cloned() {
                        if let Some(m) = self.state.sse_listeners.get_mut(&id) {
                            if let Some(list) = m.get_mut(&ty) {
                                list.retain(|x| !std::ptr::eq(x as *const _, &f as *const _));
                            }
                        }
                    }
                }
                Ok(Value::Undef)
            }
            "worker.global.postMessage" => {
                let data = worker_value_string(&Self::arg(&args, 0));
                WORKER_OUT.with(|o| {
                    if let Some(q) = o.borrow().as_ref() {
                        q.lock().unwrap_or_else(|e| e.into_inner()).push(WorkerEvent::Message(data.clone()));
                    }
                });
                if std::env::var("PRISM_WORKER_DEBUG").is_ok() { eprintln!("[worker] postMessage -> main {:?}", data); }
                Ok(Value::Undef)
            }
            "worker.close" => {
                WORKER_STOP.with(|s| {
                    if let Some(st) = s.borrow().as_ref() { st.store(true, std::sync::atomic::Ordering::SeqCst); }
                });
                Ok(Value::Undef)
            }
            "worker.ctor" => {
                let raw = Self::arg(&args, 0).to_js_string();
                let resolved = if raw.contains("://") {
                    raw.clone()
                } else if let Some(base) = &self.state.base_url {
                    if base.contains("://") { Self::resolve_url_against(base, &raw) }
                    else {
                        let p = std::path::Path::new(base);
                        let dir = p.parent().map(|d| d.to_path_buf()).unwrap_or_default();
                        dir.join(&raw).to_string_lossy().to_string()
                    }
                } else { raw.clone() };
                let src_res: Result<String, String> = if resolved.starts_with("http://") || resolved.starts_with("https://") {
                    match crate::url::Url::parse(&resolved).and_then(|u| crate::net::fetch_with(&u, 5, None)) {
                        Ok(r) => Ok(String::from_utf8_lossy(&r.body).to_string()),
                        Err(e) => Err(e),
                    }
                } else {
                    let path = resolved.strip_prefix("file://").unwrap_or(&resolved);
                    std::fs::read_to_string(path).map_err(|e| format!("读取 Worker 脚本失败 {path}: {e}"))
                };
                let src = match src_res {
                    Ok(s) => s,
                    Err(e) => {
                        self.state.errors.push(format!("Worker: {e}"));
                        let term_err = self.native("worker.main.terminate", 0);
                        let post_err = self.native("worker.main.postMessage", 1);
                        let add_err = self.native("worker.main.addEventListener", 2);
                        let rem_err = self.native("worker.main.removeEventListener", 2);
                        let obj = self.make_obj_with(ObjKind::Plain, vec![
                            ("url", Value::str(resolved)),
                            ("onmessage", Value::Null),
                            ("onerror", Value::Null),
                            ("terminate", term_err),
                            ("postMessage", post_err),
                            ("addEventListener", add_err),
                            ("removeEventListener", rem_err),
                            ("__workerid", Value::Num(-1.0)),
                        ]);
                        return Ok(obj);
                    }
                };
                let id = self.state.next_worker_id;
                self.state.next_worker_id += 1;
                let (tx, events, stop) = spawn_worker_thread(src, resolved.clone());
                let terminate_fn = self.native("worker.main.terminate", 0);
                let post_fn = self.native("worker.main.postMessage", 1);
                let add_fn = self.native("worker.main.addEventListener", 2);
                let rem_fn = self.native("worker.main.removeEventListener", 2);
                let obj = self.make_obj_with(ObjKind::Plain, vec![
                    ("url", Value::str(resolved)),
                    ("onmessage", Value::Null),
                    ("onerror", Value::Null),
                    ("terminate", terminate_fn),
                    ("postMessage", post_fn),
                    ("addEventListener", add_fn),
                    ("removeEventListener", rem_fn),
                    ("__workerid", Value::Num(id as f64)),
                ]);
                self.state.workers.insert(id, WorkerJs { tx, events, stop, obj: obj.clone() });
                Ok(obj)
            }
            "worker.main.postMessage" => {
                if let Some(id) = self.this_worker_id() {
                    let data = worker_value_string(&Self::arg(&args, 0));
                    if let Some(w) = self.state.workers.get(&id) {
                        let _ = w.tx.send(data);
                    }
                }
                Ok(Value::Undef)
            }
            "worker.main.terminate" => {
                if let Some(id) = self.this_worker_id() {
                    if let Some(w) = self.state.workers.remove(&id) {
                        w.stop.store(true, std::sync::atomic::Ordering::SeqCst);
                    }
                    self.state.worker_listeners.remove(&id);
                }
                Ok(Value::Undef)
            }
            "worker.main.addEventListener" => {
                if let Some(id) = self.this_worker_id() {
                    let ty = Self::arg(&args, 0).to_js_string();
                    if let Some(f) = args.get(1).cloned() {
                        self.state.worker_listeners.entry(id).or_default().entry(ty).or_default().push(f);
                    }
                }
                Ok(Value::Undef)
            }
            "worker.main.removeEventListener" => {
                if let Some(id) = self.this_worker_id() {
                    let ty = Self::arg(&args, 0).to_js_string();
                    if let Some(f) = args.get(1).cloned() {
                        if let Some(m) = self.state.worker_listeners.get_mut(&id) {
                            if let Some(list) = m.get_mut(&ty) {
                                list.retain(|x| !std::ptr::eq(x as *const _, &f as *const _));
                            }
                        }
                    }
                }
                Ok(Value::Undef)
            }
            "Event.ctor" | "CustomEvent.ctor" => {
                let ty = Self::arg(&args, 0).to_js_string();
                let (detail, bubbles, cancelable) = match args.get(1) {
                    Some(Value::Obj(o)) => {
                        let b = o.borrow();
                        (
                            b.props.get("detail").cloned().unwrap_or(Value::Undef),
                            matches!(b.props.get("bubbles"), Some(Value::Bool(true))),
                            matches!(b.props.get("cancelable"), Some(Value::Bool(true))),
                        )
                    }
                    _ => (Value::Undef, false, false),
                };
                let prevent = self.native("event.preventDefault", 0);
                let stop = self.native("event.stopPropagation", 0);
                let stop_imm = self.native("event.stopImmediatePropagation", 0);
                let ev = self.make_obj_with(ObjKind::Plain, vec![
                    ("type", Value::str(ty)),
                    ("detail", detail),
                    ("bubbles", Value::Bool(bubbles)),
                    ("cancelable", Value::Bool(cancelable)),
                    ("defaultPrevented", Value::Bool(false)),
                    ("target", Value::Null),
                    ("currentTarget", Value::Null),
                    ("__stop", Value::Bool(false)),
                    ("__stop_immediate", Value::Bool(false)),
                    ("preventDefault", prevent),
                    ("stopPropagation", stop),
                    ("stopImmediatePropagation", stop_imm),
                ]);
                Ok(ev)
            }
            "dom.noopctor" => {
                if let Some(v) = self.this_val.clone() { return Ok(v); }
                Ok(self.make_obj(ObjKind::Plain))
            }
            "HTMLElement.ctor" => {
                if let Some(v) = self.this_val.clone() { return Ok(v); }
                Ok(self.make_obj(ObjKind::Plain))
            }
            "MutationObserver.ctor" => {
                let cb = Self::arg(&args, 0);
                let id = self.obs_seq;
                self.obs_seq += 1;
                let observe_fn = self.native("MutationObserver.observe", 2);
                let disconnect_fn = self.native("MutationObserver.disconnect", 0);
                let take_fn = self.native("MutationObserver.takeRecords", 0);
                let obj = self.make_obj_with(ObjKind::Plain, vec![
                    ("__obs_id", Value::Num(id as f64)),
                    ("observe", observe_fn),
                    ("disconnect", disconnect_fn),
                    ("takeRecords", take_fn),
                ]);
                self.observers.push(MutationObsState {
                    id, target: usize::MAX, callback: cb, obj: obj.clone(),
                    child_list: false, subtree: false, attributes: false, character_data: false,
                    pending: Vec::new(),
                });
                Ok(obj)
            }
            "MutationObserver.observe" => {
                let oid = match &self.this_val {
                    Some(Value::Obj(o)) => o.borrow().props.get("__obs_id").map(|v| v.to_num() as u64),
                    _ => None,
                };
                let target = match Self::arg(&args, 0) {
                    Value::Obj(rc) => match rc.borrow().kind { ObjKind::Element(id) => Some(id), _ => None },
                    _ => None,
                };
                if let (Some(oid), Some(target)) = (oid, target) {
                    let (cl, st, at, cd) = match args.get(1) {
                        Some(Value::Obj(o)) => {
                            let b = o.borrow();
                            (
                                matches!(b.props.get("childList"), Some(Value::Bool(true))),
                                matches!(b.props.get("subtree"), Some(Value::Bool(true))),
                                matches!(b.props.get("attributes"), Some(Value::Bool(true))),
                                matches!(b.props.get("characterData"), Some(Value::Bool(true))),
                            )
                        }
                        _ => (true, false, false, false),
                    };
                    if let Some(ob) = self.observers.iter_mut().find(|x| x.id == oid) {
                        ob.target = target;
                        ob.child_list = cl;
                        ob.subtree = st;
                        ob.attributes = at;
                        ob.character_data = cd;
                    }
                }
                Ok(Value::Undef)
            }
            "MutationObserver.takeRecords" => {
                let oid = match &self.this_val {
                    Some(Value::Obj(o)) => o.borrow().props.get("__obs_id").map(|v| v.to_num() as u64),
                    _ => None,
                };
                let mut recs = Vec::new();
                if let Some(oid) = oid {
                    if let Some(ob) = self.observers.iter_mut().find(|x| x.id == oid) {
                        recs = std::mem::take(&mut ob.pending);
                    }
                }
                let mut h = HashMap::new();
                for (i, r) in recs.iter().enumerate() { h.insert(i.to_string(), r.clone()); }
                h.insert("length".into(), Value::Num(recs.len() as f64));
                Ok(Value::Obj(Rc::new(RefCell::new(Obj { props: h, kind: ObjKind::Arr }))))
            }
            "MutationObserver.disconnect" => {
                let oid = match &self.this_val {
                    Some(Value::Obj(o)) => o.borrow().props.get("__obs_id").map(|v| v.to_num() as u64),
                    _ => None,
                };
                if let Some(oid) = oid {
                    if let Some(ob) = self.observers.iter_mut().find(|x| x.id == oid) {
                        ob.pending.clear();
                        ob.target = usize::MAX;
                        ob.child_list = false;
                        ob.attributes = false;
                        ob.character_data = false;
                    }
                }
                Ok(Value::Undef)
            }
            "customElements.define" => {
                let name = Self::arg(&args, 0).to_js_string().to_ascii_lowercase();
                let ctor = Self::arg(&args, 1);
                if !name.is_empty() && matches!(ctor, Value::Func(_)) {
                    self.custom_elements.insert(name.clone(), ctor.clone());
                    let nodes = self.host.all_nodes();
                    for n in nodes {
                        if self.host.tag(n).eq_ignore_ascii_case(&name) && !self.custom_instances.contains_key(&n) {
                            self.construct_custom(ctor.clone(), n);
                            if self.host.parent_node(n).is_some() {
                                self.invoke_lifecycle(n, "connectedCallback");
                            }
                        }
                    }
                }
                Ok(Value::Undef)
            }
            "customElements.get" => {
                let name = Self::arg(&args, 0).to_js_string().to_ascii_lowercase();
                Ok(self.custom_elements.get(&name).cloned().unwrap_or(Value::Undef))
            }
            "customElements.whenDefined" => {
                let name = Self::arg(&args, 0).to_js_string().to_ascii_lowercase();
                let v = self.custom_elements.get(&name).cloned().unwrap_or(Value::Undef);
                Ok(self.make_promise(v))
            }
            "element.assignedNodes" => {
                let Some(slot) = self.this_node() else { return Ok(Self::make_array(&[])); };
                let mut ids: Vec<usize> = Vec::new();
                if self.host.tag(slot) == "slot" {
                    if let Some(v) = self.host.get_attr(slot, "data-prism-assigned-ids") {
                        for t in v.split(',') {
                            if let Ok(n) = t.trim().parse::<usize>() { ids.push(n); }
                        }
                    }
                }
                let func = Self::arg(&args, 0).truthy();
                let nodes: Vec<Value> = ids.into_iter().map(|n| self.element(n)).collect();
                // { flatten: true } 会把节点的子节点也展开放进来（本引擎不做嵌套 slot 展平，仅返回直接分配节点）
                let _ = func;
                let arr = Self::make_array(&nodes);
                Ok(arr)
            }
            "element.assignedElements" => {
                let Some(slot) = self.this_node() else { return Ok(Self::make_array(&[])); };
                let mut ids: Vec<usize> = Vec::new();
                if self.host.tag(slot) == "slot" {
                    if let Some(v) = self.host.get_attr(slot, "data-prism-assigned-ids") {
                        for t in v.split(',') {
                            if let Ok(n) = t.trim().parse::<usize>() { ids.push(n); }
                        }
                    }
                }
                let elem_ids: Vec<usize> = ids.into_iter().filter(|&n| self.host.node_type(n) == 1).collect();
                let elems: Vec<Value> = elem_ids.into_iter().map(|n| self.element(n)).collect();
                Ok(Self::make_array(&elems))
            }
            "element.partAdd" => {
                let tok = Self::arg(&args, 0).to_js_string();
                Ok(self.part_token_op("add", &tok))
            }
            "element.partRemove" => {
                let tok = Self::arg(&args, 0).to_js_string();
                Ok(self.part_token_op("remove", &tok))
            }
            "element.partToggle" => {
                let tok = Self::arg(&args, 0).to_js_string();
                Ok(self.part_token_op("toggle", &tok))
            }
            "element.partContains" => {
                let tok = Self::arg(&args, 0).to_js_string();
                Ok(self.part_token_op("contains", &tok))
            }
            "element.partString" => {
                let owner = match &self.this_val {
                    Some(Value::Obj(o)) => o.borrow().props.get("__owner").map(|v| v.to_num() as usize),
                    _ => None,
                };
                Ok(Value::str(owner.and_then(|id| self.host.get_attr(id, "part")).unwrap_or_default()))
            }
            "element.attachShadow" => {
                let Some(host_id) = self.this_node() else { return Ok(Value::Null); };
                let open = match args.get(0) {
                    Some(Value::Obj(o)) => !matches!(o.borrow().props.get("mode"), Some(Value::Str(m)) if &***m == "closed"),
                    _ => true,
                };
                if let Some((cid, is_open)) = self.shadows.get(&host_id).cloned() {
                    if is_open || !open {
                        return Ok(if is_open { self.element(cid) } else { Value::Null });
                    }
                }
                // P13：宿主已有声明式影子根时直接沿用，不重复创建
                if let Some(cid) = self
                    .host
                    .get_attr(host_id, "data-prism-shadow-host")
                    .and_then(|v| v.trim().parse::<usize>().ok())
                {
                    let closed = self.host.get_attr(host_id, "data-prism-shadow-closed").is_some();
                    self.shadows.insert(host_id, (cid, !closed));
                    return Ok(if closed { Value::Null } else { self.element(cid) });
                }
                let cid = self.host.create_element("div");
                self.host.set_attr(cid, "data-prism-shadow", &cid.to_string());
                self.host.set_attr(host_id, "data-prism-shadow-host", &cid.to_string());
                if self.host.parent_node(cid).is_some() { self.host.remove_node(cid); }
                self.host.append_child(host_id, cid);
                self.shadows.insert(host_id, (cid, open));
                Ok(self.element(cid))
            }
            "element.cloneNode" => {
                let deep = Self::arg(&args, 0).truthy();
                let Some(id) = self.this_node() else { return Ok(Value::Null); };
                let nid = self.host.clone_dom(id, deep);
                if nid == usize::MAX { Ok(Value::Null) } else { Ok(self.element(nid)) }
            }
            "document.importNode" => {
                let src = Self::arg(&args, 0);
                let deep = args.get(1).map(|v| v.truthy()).unwrap_or(false);
                let sid = match &src { Value::Obj(rc) => match rc.borrow().kind { ObjKind::Element(id) => Some(id), _ => None }, _ => None };
                let Some(sid) = sid else { return Ok(src); };
                let nid = self.host.clone_dom(sid, deep);
                if nid == usize::MAX { Ok(Value::Null) } else { Ok(self.element(nid)) }
            }
            "element.matches" => {
                let sel = Self::arg(&args, 0).to_js_string();
                let Some(id) = self.this_node() else { return Ok(Value::Bool(false)); };
                let hit = match self.host.parent_node(id) {
                    Some(p) => self.host.select_in(p, &sel).contains(&id),
                    None => self.host.select(&sel).contains(&id),
                };
                Ok(Value::Bool(hit))
            }
            "element.closest" => {
                let sel = Self::arg(&args, 0).to_js_string();
                let Some(id) = self.this_node() else { return Ok(Value::Null); };
                let mut cur = Some(id);
                let mut depth = 0;
                while let Some(n) = cur {
                    let hit = match self.host.parent_node(n) {
                        Some(p) => self.host.select_in(p, &sel).contains(&n),
                        None => self.host.select(&sel).contains(&n),
                    };
                    if hit { return Ok(self.element(n)); }
                    cur = self.host.parent_node(n);
                    depth += 1;
                    if depth > 512 { break; }
                }
                Ok(Value::Null)
            }
            "element.querySelector" => {
                let sel = Self::arg(&args, 0).to_js_string();
                let root = self.this_node().unwrap_or_else(|| self.host.document_node());
                let hit = self.host.select_in(root, &sel);
                Ok(hit.first().map(|id| self.element(*id)).unwrap_or(Value::Null))
            }
            "element.querySelectorAll" => {
                let sel = Self::arg(&args, 0).to_js_string();
                let root = self.this_node().unwrap_or_else(|| self.host.document_node());
                let hits = self.host.select_in(root, &sel);
                let mut h = HashMap::new();
                for (i, id) in hits.iter().enumerate() { h.insert(i.to_string(), self.element(*id)); }
                h.insert("length".into(), Value::Num(hits.len() as f64));
                Ok(Value::Obj(Rc::new(RefCell::new(Obj { props: h, kind: ObjKind::Arr }))))
            }
            "element.getRootNode" => {
                let Some(id) = self.this_node() else { return Ok(Value::Null); };
                let mut cur = id;
                let mut depth = 0;
                while let Some(p) = self.host.parent_node(cur) {
                    cur = p;
                    depth += 1;
                    if depth > 512 { break; }
                }
                Ok(if cur == self.host.document_node() { self.globals.get("document").unwrap_or(Value::Null) } else { self.element(cur) })
            }
            "element.replaceWith" => {
                let Some(id) = self.this_node() else { return Ok(Value::Undef); };
                let Some(parent) = self.host.parent_node(id) else { return Ok(Value::Undef); };
                for a in &args {
                    let nid = match a { Value::Obj(rc) => match rc.borrow().kind { ObjKind::Element(x) => Some(x), _ => None }, _ => None }
                        .unwrap_or_else(|| { let t = a.to_js_string(); self.host.create_text(&t) });
                    self.host.insert_before(parent, nid, Some(id));
                    self.queue_mutation("childList", parent, vec![nid], Vec::new(), None);
                    self.connected_subtree(nid);
                }
                self.disconnected_subtree(id);
                self.host.remove_child(parent, id);
                self.queue_mutation("childList", parent, Vec::new(), vec![id], None);
                Ok(Value::Undef)
            }
            "element.prepend" => {
                let Some(parent) = self.this_node() else { return Ok(Value::Undef); };
                let first = self.host.child_nodes(parent).first().copied();
                for a in &args {
                    let nid = match a { Value::Obj(rc) => match rc.borrow().kind { ObjKind::Element(x) => Some(x), _ => None }, _ => None }
                        .unwrap_or_else(|| { let t = a.to_js_string(); self.host.create_text(&t) });
                    self.host.insert_before(parent, nid, first);
                    self.queue_mutation("childList", parent, vec![nid], Vec::new(), None);
                    self.connected_subtree(nid);
                }
                Ok(Value::Undef)
            }
            "element.before" | "element.after" => {
                let Some(id) = self.this_node() else { return Ok(Value::Undef); };
                let Some(parent) = self.host.parent_node(id) else { return Ok(Value::Undef); };
                let after = name == "element.after";
                let reference = if after { self.host.next_sibling(id) } else { Some(id) };
                for a in &args {
                    let nid = match a { Value::Obj(rc) => match rc.borrow().kind { ObjKind::Element(x) => Some(x), _ => None }, _ => None }
                        .unwrap_or_else(|| { let t = a.to_js_string(); self.host.create_text(&t) });
                    self.host.insert_before(parent, nid, reference);
                    self.queue_mutation("childList", parent, vec![nid], Vec::new(), None);
                    self.connected_subtree(nid);
                }
                Ok(Value::Undef)
            }
            "window.addEventListener" => {
                let ev = Self::arg(&args, 0).to_js_string();
                let capture = match args.get(2) {
                    Some(Value::Bool(b)) => *b,
                    Some(Value::Obj(o)) => matches!(o.borrow().props.get("capture"), Some(Value::Bool(true))),
                    _ => false,
                };
                if let Value::Func(f) = Self::arg(&args, 1) {
                    self.listeners.push(Listener { node: usize::MAX, event: ev, func: f, capture });
                }
                return Ok(Value::Undef);
            }
            "window.removeEventListener" => {
                let ev = Self::arg(&args, 0).to_js_string();
                if let Value::Func(f) = Self::arg(&args, 1) {
                    self.listeners.retain(|l| !(l.node == usize::MAX && l.event == ev && Rc::ptr_eq(&l.func, &f)));
                }
                return Ok(Value::Undef);
            }
            "window.dispatchEvent" => {
                let evv = Self::arg(&args, 0);
                let (ty, detail) = if let Value::Obj(o) = &evv {
                    let b = o.borrow();
                    let ty = b.props.get("type").map(|v| v.to_js_string()).unwrap_or_default();
                    let detail = b.props.get("detail").cloned().unwrap_or(Value::Undef);
                    (ty, detail)
                } else {
                    (evv.to_js_string(), Value::Undef)
                };
                if ty.is_empty() { return Ok(Value::Bool(true)); }
                let prevented = self.dispatch_with(0, &ty, &[0], vec![("detail", detail)]);
                self.drain_microtasks();
                self.flush_mutations();
                Ok(Value::Bool(!prevented))
            }
            "console.log" => {
                let s = args
                    .iter()
                    .map(|v| v.to_js_string())
                    .collect::<Vec<_>>()
                    .join(" ");
                self.logs.push(s.clone());
                self.host.log(&s);
                if std::env::var("PRISM_STACK").is_ok() {
                    let tail: Vec<String> = self.call_stack.iter().rev().take(25).cloned().collect();
                    self.host.log(&format!("[callstack] {}", tail.join(" <- ")));
                }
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
                let mut t = s.trim_start();
                let mut sign = 1.0f64;
                if let Some(rest) = t.strip_prefix('-') { sign = -1.0; t = rest; }
                else if let Some(rest) = t.strip_prefix('+') { t = rest; }
                let radix_arg = Self::arg(&args, 1).to_num();
                let mut radix = if radix_arg.is_nan() || radix_arg == 0.0 { 10 } else { radix_arg.trunc() as i64 };
                if radix == 16 || (radix == 0 && (t.starts_with("0x") || t.starts_with("0X"))) {
                    if t.starts_with("0x") || t.starts_with("0X") { t = &t[2..]; radix = 16; }
                }
                if !(2..=36).contains(&radix) { return Ok(Value::Num(f64::NAN)); }
                let mut val = 0.0f64;
                let mut any = false;
                for ch in t.chars() {
                    if let Some(d) = ch.to_digit(radix as u32) {
                        val = val * radix as f64 + d as f64;
                        any = true;
                    } else { break; }
                }
                Ok(Value::Num(if any { sign * val } else { f64::NAN }))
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
            "Math.log" => Ok(Value::Num(Self::arg(&args, 0).to_num().ln())),
            "Math.log2" => Ok(Value::Num(Self::arg(&args, 0).to_num().log2())),
            "Math.log10" => Ok(Value::Num(Self::arg(&args, 0).to_num().log10())),
            "Math.exp" => Ok(Value::Num(Self::arg(&args, 0).to_num().exp())),
            "Math.sign" => { let n = Self::arg(&args, 0).to_num(); Ok(Value::Num(if n.is_nan() { f64::NAN } else if n > 0.0 { 1.0 } else if n < 0.0 { -1.0 } else { 0.0 })) }
            "Math.trunc" => Ok(Value::Num(Self::arg(&args, 0).to_num().trunc())),
            "Math.sin" => Ok(Value::Num(Self::arg(&args, 0).to_num().sin())),
            "Math.cos" => Ok(Value::Num(Self::arg(&args, 0).to_num().cos())),
            "Math.tan" => Ok(Value::Num(Self::arg(&args, 0).to_num().tan())),
            "Math.atan2" => Ok(Value::Num(Self::arg(&args, 0).to_num().atan2(Self::arg(&args, 1).to_num()))),
            "Math.hypot" => Ok(Value::Num(args.iter().map(|v| { let n = v.to_num(); n * n }).sum::<f64>().sqrt())),
            "Math.clz32" => {
                let n = Self::arg(&args, 0).to_num() as i64 as u32;
                Ok(Value::Num(if n == 0 { 32.0 } else { n.leading_zeros() as f64 }))
            }
            "Math.imul" => {
                let a = Self::arg(&args, 0).to_num() as i32;
                let b = Self::arg(&args, 1).to_num() as i32;
                Ok(Value::Num(a.wrapping_mul(b) as f64))
            }
            "Math.max" => Ok(Value::Num(
                args.iter().map(|v| v.to_num()).fold(f64::NEG_INFINITY, f64::max),
            )),
            "Math.min" => Ok(Value::Num(
                args.iter().map(|v| v.to_num()).fold(f64::INFINITY, f64::min),
            )),
            "document.createElement" => {
                let tag = Self::arg(&args, 0).to_js_string();
                let id = self.host.create_element(&tag);
                let lower = tag.to_ascii_lowercase();
                if let Some(ctor) = self.custom_elements.get(&lower).cloned() {
                    Ok(self.construct_custom(ctor, id))
                } else {
                    Ok(self.element(id))
                }
            }
            "document.createElementNS" => {
                let tag = Self::arg(&args, 1).to_js_string();
                let id = self.host.create_element(&tag);
                let lower = tag.to_ascii_lowercase();
                if let Some(ctor) = self.custom_elements.get(&lower).cloned() {
                    Ok(self.construct_custom(ctor, id))
                } else {
                    Ok(self.element(id))
                }
            }
            "document.createTextNode" => {
                let t = Self::arg(&args, 0).to_js_string();
                let id = self.host.create_text(&t);
                Ok(self.element(id))
            }
            "document.createComment" => {
                let t = Self::arg(&args, 0).to_js_string();
                let id = self.host.create_comment(&t);
                Ok(self.element(id))
            }
            "document.createDocumentFragment" => {
                let id = self.host.create_fragment();
                Ok(self.element(id))
            }
            "element.appendChild" => {
                let child = Self::arg(&args, 0);
                let Some(parent) = self.this_node() else { return Ok(child); };
                let cid = match &child {
                    Value::Obj(rc) => match rc.borrow().kind {
                        ObjKind::Element(id) => Some(id),
                        _ => None,
                    },
                    _ => None,
                };
                let cid = match cid {
                    Some(id) => id,
                    None => {
                        if matches!(child, Value::Null | Value::Undef) {
                            return Err("appendChild: 参数不是节点".into());
                        }
                        let t = child.to_js_string();
                        self.host.create_text(&t)
                    }
                };
                let moved = if self.host.tag(cid) == "#fragment" { self.host.child_nodes(cid) } else { vec![cid] };
                self.host.append_child(parent, cid);
                self.queue_mutation("childList", parent, moved.clone(), Vec::new(), None);
                for m in &moved { self.connected_subtree(*m); }
                Ok(child)
            }
            "element.insertBefore" => {
                let child = Self::arg(&args, 0);
                let r = Self::arg(&args, 1);
                let Some(parent) = self.this_node() else { return Ok(child); };
                let cid = if let Value::Obj(rc) = &child {
                    match rc.borrow().kind {
                        ObjKind::Element(id) => Some(id),
                        _ => None,
                    }
                } else { None };
                let Some(cid) = cid else { return Ok(child); };
                let rid = match &r {
                    Value::Obj(rc) => match rc.borrow().kind {
                        ObjKind::Element(id) => Some(id),
                        _ => None,
                    },
                    _ => None,
                };
                self.host.insert_before(parent, cid, rid);
                self.queue_mutation("childList", parent, vec![cid], Vec::new(), None);
                self.connected_subtree(cid);
                Ok(child)
            }
            "element.removeChild" => {
                let child = Self::arg(&args, 0);
                let Some(parent) = self.this_node() else { return Ok(child); };
                if let Value::Obj(rc) = &child {
                    if let ObjKind::Element(cid) = rc.borrow().kind {
                        self.disconnected_subtree(cid);
                        self.host.remove_child(parent, cid);
                        self.queue_mutation("childList", parent, Vec::new(), vec![cid], None);
                    }
                }
                Ok(child)
            }
            "element.replaceChild" => {
                let newc = Self::arg(&args, 0);
                let oldc = Self::arg(&args, 1);
                let Some(parent) = self.this_node() else { return Ok(oldc); };
                let nid = match &newc {
                    Value::Obj(rc) => match rc.borrow().kind { ObjKind::Element(id) => Some(id), _ => None },
                    _ => None,
                };
                let oid = match &oldc {
                    Value::Obj(rc) => match rc.borrow().kind { ObjKind::Element(id) => Some(id), _ => None },
                    _ => None,
                };
                if let (Some(nid), Some(oid)) = (nid, oid) {
                    self.host.insert_before(parent, nid, Some(oid));
                    self.host.remove_child(parent, oid);
                    self.queue_mutation("childList", parent, vec![nid], vec![oid], None);
                    self.disconnected_subtree(oid);
                    self.connected_subtree(nid);
                }
                Ok(oldc)
            }
            "element.append" => {
                let Some(parent) = self.this_node() else { return Ok(Value::Undef); };
                for a in &args {
                    let cid = match a {
                        Value::Obj(rc) => match rc.borrow().kind {
                            ObjKind::Element(id) => Some(id),
                            _ => None,
                        },
                        _ => None,
                    };
                    let new_id = if let Some(cid) = cid {
                        let moved = if self.host.tag(cid) == "#fragment" { self.host.child_nodes(cid) } else { vec![cid] };
                        self.host.append_child(parent, cid);
                        for m in &moved { self.connected_subtree(*m); }
                        self.queue_mutation("childList", parent, moved, Vec::new(), None);
                        None
                    } else if !matches!(a, Value::Null | Value::Undef) {
                        let t = a.to_js_string();
                        let id = self.host.create_text(&t);
                        self.host.append_child(parent, id);
                        Some(id)
                    } else { None };
                    if let Some(id) = new_id {
                        self.queue_mutation("childList", parent, vec![id], Vec::new(), None);
                    }
                }
                Ok(Value::Undef)
            }
            "element.removeAttribute" => {
                let k = Self::arg(&args, 0).to_js_string();
                if let Some(n) = self.this_node() {
                    self.host.remove_attr(n, &k);
                    self.queue_mutation("attributes", n, Vec::new(), Vec::new(), Some(&k));
                }
                Ok(Value::Undef)
            }
            "element.hasAttribute" => {
                let k = Self::arg(&args, 0).to_js_string();
                let has = self.this_node().map(|n| self.host.get_attr(n, &k).is_some()).unwrap_or(false);
                Ok(Value::Bool(has))
            }
            "element.setAttributeNS" => {
                let k = Self::arg(&args, 1).to_js_string();
                let v = Self::arg(&args, 2).to_js_string();
                if let Some(n) = self.this_node() {
                    self.host.set_attr(n, &k, &v);
                    self.queue_mutation("attributes", n, Vec::new(), Vec::new(), Some(&k));
                }
                Ok(Value::Undef)
            }
            "element.getAttributeNS" => {
                let k = Self::arg(&args, 1).to_js_string();
                let v = self.this_node().and_then(|n| self.host.get_attr(n, &k));
                Ok(v.map(Value::str).unwrap_or(Value::Null))
            }
            "element.removeEventListener" => {
                if let Some(node) = self.this_node() {
                    let ev = Self::arg(&args, 0).to_js_string();
                    if let Value::Func(f) = Self::arg(&args, 1) {
                        self.listeners.retain(|l| !(l.node == node && l.event == ev && Rc::ptr_eq(&l.func, &f)));
                    }
                }
                Ok(Value::Undef)
            }
            "element.contains" => {
                let target = match Self::arg(&args, 0) {
                    Value::Obj(rc) => match rc.borrow().kind { ObjKind::Element(id) => Some(id), _ => None },
                    _ => None,
                };
                let mut ok = false;
                if let (Some(mut cur), Some(t)) = (target, self.this_node()) {
                    loop {
                        if cur == t { ok = true; break; }
                        match self.host.parent_node(cur) { Some(p) => cur = p, None => break }
                    }
                }
                Ok(Value::Bool(ok))
            }
            "element.rect" => {
                let mut h = HashMap::new();
                for k in ["top", "left", "right", "bottom", "width", "height", "x", "y"] {
                    h.insert(k.to_string(), Value::Num(0.0));
                }
                Ok(Value::Obj(Rc::new(RefCell::new(Obj { props: h, kind: ObjKind::Plain }))))
            }
            "element.noop" => Ok(Value::Undef),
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
            "document.getElementsByTagName" => {
                let t = Self::arg(&args, 0).to_js_string();
                let hits = if t == "*" {
                    (1..).take(0).collect::<Vec<usize>>()
                } else {
                    self.host.select(&t)
                };
                let mut h = HashMap::new();
                for (i, id) in hits.iter().enumerate() { h.insert(i.to_string(), self.element(*id)); }
                h.insert("length".into(), Value::Num(hits.len() as f64));
                Ok(Value::Obj(Rc::new(RefCell::new(Obj { props: h, kind: ObjKind::Arr }))))
            }
            "document.getElementsByClassName" => {
                let c = Self::arg(&args, 0).to_js_string().split_whitespace().next().unwrap_or("").to_string();
                let hits = if c.is_empty() { Vec::new() } else { self.host.select(&format!(".{c}")) };
                let mut h = HashMap::new();
                for (i, id) in hits.iter().enumerate() { h.insert(i.to_string(), self.element(*id)); }
                h.insert("length".into(), Value::Num(hits.len() as f64));
                Ok(Value::Obj(Rc::new(RefCell::new(Obj { props: h, kind: ObjKind::Arr }))))
            }
            "document.addEventListener" => {
                let ev = Self::arg(&args, 0).to_js_string();
                let capture = match args.get(2) {
                    Some(Value::Bool(b)) => *b,
                    Some(Value::Obj(o)) => matches!(o.borrow().props.get("capture"), Some(Value::Bool(true))),
                    _ => false,
                };
                if let Value::Func(f) = Self::arg(&args, 1) {
                    let docnode = self.host.document_node();
                    self.listeners.push(Listener { node: docnode, event: ev, func: f, capture });
                }
                Ok(Value::Undef)
            }
            "document.removeEventListener" => Ok(Value::Undef),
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
                    self.queue_mutation("attributes", n, Vec::new(), Vec::new(), Some(&k));
                }
                Ok(Value::Undef)
            }
            "element.remove" => {
                if let Some(n) = self.this_node() {
                    let parent = self.host.parent_node(n);
                    self.disconnected_subtree(n);
                    self.host.remove_node(n);
                    if let Some(p) = parent {
                        self.queue_mutation("childList", p, Vec::new(), vec![n], None);
                    }
                }
                Ok(Value::Undef)
            }
            "style.setProperty" => {
                let p = Self::arg(&args, 0).to_js_string();
                let v = Self::arg(&args, 1).to_js_string();
                if let Some(n) = self.this_node() {
                    self.host.style_set(n, &p, &v);
                    self.queue_mutation("attributes", n, Vec::new(), Vec::new(), Some("style"));
                }
                Ok(Value::Undef)
            }
            "style.removeProperty" => {
                let p = Self::arg(&args, 0).to_js_string();
                if let Some(n) = self.this_node() {
                    self.host.style_set(n, &p, "");
                    self.queue_mutation("attributes", n, Vec::new(), Vec::new(), Some("style"));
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
                    self.queue_mutation("attributes", n, Vec::new(), Vec::new(), Some("class"));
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
                    self.queue_mutation("attributes", n, Vec::new(), Vec::new(), Some("class"));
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
                    self.queue_mutation("attributes", n, Vec::new(), Vec::new(), Some("class"));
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
            "array.map" => {
                let items = self.this_array_items();
                let f = Self::arg(&args, 0);
                let mut out = Vec::new();
                for (i, v) in items.into_iter().enumerate() {
                    if matches!(f, Value::Func(_)) {
                        out.push(self.call_value(f.clone(), vec![v, Value::Num(i as f64), self.this_val.clone().unwrap_or(Value::Undef)])?);
                    }
                }
                return Ok(Self::make_array(&out));
            }
            "array.filter" => {
                let items = self.this_array_items();
                let f = Self::arg(&args, 0);
                let mut out = Vec::new();
                for (i, v) in items.into_iter().enumerate() {
                    if matches!(f, Value::Func(_)) {
                        let keep = self.call_value(f.clone(), vec![v.clone(), Value::Num(i as f64), self.this_val.clone().unwrap_or(Value::Undef)])?;
                        if keep.truthy() { out.push(v); }
                    }
                }
                return Ok(Self::make_array(&out));
            }
            "array.forEach" => {
                let items = self.this_array_items();
                let f = Self::arg(&args, 0);
                for (i, v) in items.into_iter().enumerate() {
                    if matches!(f, Value::Func(_)) {
                        self.call_value(f.clone(), vec![v, Value::Num(i as f64), self.this_val.clone().unwrap_or(Value::Undef)])?;
                    }
                }
                return Ok(Value::Undef);
            }
            "array.reduce" | "array.reduceRight" => {
                let mut items = self.this_array_items();
                if name == "array.reduceRight" { items.reverse(); }
                let f = Self::arg(&args, 0);
                let mut it = items.into_iter();
                let mut acc = if args.len() >= 2 { args[1].clone() } else { it.next().unwrap_or(Value::Undef) };
                let mut idx = if args.len() >= 2 { 0usize } else { 1usize };
                for v in it {
                    if matches!(f, Value::Func(_)) {
                        acc = self.call_value(f.clone(), vec![acc, v, Value::Num(idx as f64), self.this_val.clone().unwrap_or(Value::Undef)])?;
                    }
                    idx += 1;
                }
                return Ok(acc);
            }
            "array.some" | "array.every" | "array.find" | "array.findIndex" | "array.findLast" => {
                let items = self.this_array_items();
                let f = Self::arg(&args, 0);
                let mut hit: Option<usize> = None;
                let iter_rev = name == "array.findLast";
                let order: Vec<usize> = if iter_rev { (0..items.len()).rev().collect() } else { (0..items.len()).collect() };
                for i in order {
                    let v = items[i].clone();
                    if matches!(f, Value::Func(_)) {
                        let r = self.call_value(f.clone(), vec![v.clone(), Value::Num(i as f64), self.this_val.clone().unwrap_or(Value::Undef)])?;
                        if r.truthy() { hit = Some(i); break; }
                    }
                }
                return Ok(match name {
                    "array.some" => Value::Bool(hit.is_some()),
                    "array.every" => Value::Bool(hit.is_none()),
                    "array.find" | "array.findLast" => hit.map(|i| items[i].clone()).unwrap_or(Value::Undef),
                    "array.findIndex" => Value::Num(hit.map(|i| i as f64).unwrap_or(-1.0)),
                    _ => Value::Undef,
                });
            }
            "array.includes" => {
                let items = self.this_array_items();
                let needle = Self::arg(&args, 0);
                let from = args.get(1).map(|v| v.to_num() as usize).unwrap_or(0);
                let hit = items.iter().skip(from).any(|v| self.binop("===", v.clone(), needle.clone()).truthy());
                return Ok(Value::Bool(hit));
            }
            "array.indexOf" => {
                let items = self.this_array_items();
                let needle = Self::arg(&args, 0);
                let from = args.get(1).map(|v| v.to_num().max(0.0) as usize).unwrap_or(0);
                let pos = items.iter().enumerate().skip(from).find(|(_, v)| self.binop("===", (*v).clone(), needle.clone()).truthy()).map(|(i, _)| i as f64).unwrap_or(-1.0);
                return Ok(Value::Num(pos));
            }
            "array.lastIndexOf" => {
                let items = self.this_array_items();
                let needle = Self::arg(&args, 0);
                let pos = items.iter().enumerate().rev().find(|(_, v)| self.binop("===", (*v).clone(), needle.clone()).truthy()).map(|(i, _)| i as f64).unwrap_or(-1.0);
                return Ok(Value::Num(pos));
            }
            "array.slice" => {
                let items = self.this_array_items();
                let len = items.len() as i64;
                let norm = |x: i64| if x < 0 { (len + x).max(0) } else { x.min(len) };
                let a = args.get(0).map(|v| norm(v.to_num() as i64)).unwrap_or(0);
                let b = args.get(1).map(|v| norm(v.to_num() as i64)).unwrap_or(len);
                let out: Vec<Value> = if a < b { items[a as usize..b as usize].to_vec() } else { Vec::new() };
                return Ok(Self::make_array(&out));
            }
            "array.splice" => {
                let mut items = self.this_array_items();
                let len = items.len() as i64;
                let start = args.get(0).map(|v| { let x = v.to_num() as i64; if x < 0 { (len + x).max(0) } else { x.min(len) } }).unwrap_or(0) as usize;
                let del = args.get(1).map(|v| (v.to_num().max(0.0) as usize).min(items.len().saturating_sub(start))).unwrap_or(items.len().saturating_sub(start));
                let removed: Vec<Value> = items.splice(start..(start + del).min(items.len()), args.iter().skip(2).cloned()).collect();
                self.set_this_array(items);
                return Ok(Self::make_array(&removed));
            }
            "array.concat" => {
                let mut out = self.this_array_items();
                for a in args.iter() {
                    if let Value::Obj(rc) = a {
                        if matches!(rc.borrow().kind, ObjKind::Arr) {
                            let len = rc.borrow().props.get("length").map(|v| v.to_num() as usize).unwrap_or(0);
                            for i in 0..len {
                                let v = rc.borrow().props.get(&i.to_string()).cloned().unwrap_or(Value::Undef);
                                out.push(v);
                            }
                            continue;
                        }
                    }
                    out.push(a.clone());
                }
                return Ok(Self::make_array(&out));
            }
            "array.reverse" => {
                let mut items = self.this_array_items();
                items.reverse();
                self.set_this_array(items.clone());
                return Ok(Self::make_array(&items));
            }
            "array.sort" => {
                let mut items = self.this_array_items();
                if let Some(f @ Value::Func(_)) = args.get(0).cloned() {
                    // 插入排序，够小数组用
                    for i in 1..items.len() {
                        let mut j = i;
                        while j > 0 {
                            let r = self.call_value(f.clone(), vec![items[j - 1].clone(), items[j].clone()])?;
                            if r.to_num() > 0.0 {
                                items.swap(j - 1, j);
                                j -= 1;
                            } else { break; }
                        }
                    }
                } else {
                    items.sort_by(|a, b| a.to_js_string().cmp(&b.to_js_string()));
                }
                self.set_this_array(items.clone());
                return Ok(Self::make_array(&items));
            }
            "array.shift" => {
                let items = self.this_array_items();
                let first = items.first().cloned().unwrap_or(Value::Undef);
                let rest: Vec<Value> = items.into_iter().skip(1).collect();
                self.set_this_array(rest);
                return Ok(first);
            }
            "array.unshift" => {
                let items = self.this_array_items();
                let mut out: Vec<Value> = args.clone();
                out.extend(items);
                let n = out.len();
                self.set_this_array(out);
                return Ok(Value::Num(n as f64));
            }
            "array.pop" => {
                let items = self.this_array_items();
                let last = items.last().cloned().unwrap_or(Value::Undef);
                let keep = items.len().saturating_sub(1);
                let rest: Vec<Value> = items.into_iter().take(keep).collect();
                self.set_this_array(rest);
                return Ok(last);
            }
            "array.flat" => {
                let depth = args.get(0).map(|v| v.to_num() as i32).unwrap_or(1);
                fn flatten(items: Vec<Value>, depth: i32, out: &mut Vec<Value>) {
                    for v in items {
                        if depth > 0 {
                            if let Value::Obj(rc) = &v {
                                if matches!(rc.borrow().kind, ObjKind::Arr) {
                                    let len = rc.borrow().props.get("length").map(|x| x.to_num() as usize).unwrap_or(0);
                                    let sub: Vec<Value> = (0..len).map(|i| rc.borrow().props.get(&i.to_string()).cloned().unwrap_or(Value::Undef)).collect();
                                    flatten(sub, depth - 1, out);
                                    continue;
                                }
                            }
                        }
                        out.push(v);
                    }
                }
                let mut out = Vec::new();
                flatten(self.this_array_items(), depth, &mut out);
                return Ok(Self::make_array(&out));
            }
            "array.flatMap" => {
                let items = self.this_array_items();
                let f = Self::arg(&args, 0);
                let mut out = Vec::new();
                for (i, v) in items.into_iter().enumerate() {
                    if matches!(f, Value::Func(_)) {
                        let r = self.call_value(f.clone(), vec![v, Value::Num(i as f64)])?;
                        if let Value::Obj(rc) = &r {
                            if matches!(rc.borrow().kind, ObjKind::Arr) {
                                let len = rc.borrow().props.get("length").map(|x| x.to_num() as usize).unwrap_or(0);
                                for j in 0..len {
                                    out.push(rc.borrow().props.get(&j.to_string()).cloned().unwrap_or(Value::Undef));
                                }
                                continue;
                            }
                        }
                        out.push(r);
                    }
                }
                return Ok(Self::make_array(&out));
            }
            "array.fill" => {
                let mut items = self.this_array_items();
                let v = Self::arg(&args, 0);
                for it in items.iter_mut() { *it = v.clone(); }
                self.set_this_array(items);
                return Ok(Self::arg(&args, 0));
            }
            "array.at" => {
                let items = self.this_array_items();
                let idx = Self::arg(&args, 0).to_num() as i64;
                let i = if idx < 0 { items.len() as i64 + idx } else { idx };
                return Ok(if i >= 0 && (i as usize) < items.len() { items[i as usize].clone() } else { Value::Undef });
            }
            "array.keys" | "array.values" | "array.entries" => {
                let items = self.this_array_items();
                let vals: Vec<Value> = match &name[6..] {
                    "keys" => (0..items.len()).map(|i| Value::Num(i as f64)).collect(),
                    "values" => items,
                    _ => items.iter().enumerate().map(|(i, v)| Self::make_array(&[Value::Num(i as f64), v.clone()])).collect(),
                };
                return Ok(Self::make_array(&vals));
            }
            "array.toString" => {
                let items = self.this_array_items();
                return Ok(Value::str(items.iter().map(|v| v.to_js_string()).collect::<Vec<_>>().join(",")));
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
                let sub = Self::arg(&args, 0).to_js_string();
                let cs: Vec<char> = s.chars().collect();
                let pos_arg = Self::arg(&args, 1).to_num();
                let mut pos = if pos_arg.is_nan() { 0 } else { pos_arg.trunc().max(0.0) as usize };
                if pos > cs.len() { pos = cs.len(); }
                let rest: String = cs[pos..].iter().collect();
                Ok(Value::Bool(rest.starts_with(&sub)))
            }
            "string.endsWith" => {
                let s = self.this_val.clone().map(|v| v.to_js_string()).unwrap_or_default();
                let sub = Self::arg(&args, 0).to_js_string();
                let cs: Vec<char> = s.chars().collect();
                let end_arg = Self::arg(&args, 1).to_num();
                let end = if end_arg.is_nan() { cs.len() } else { (end_arg.trunc().max(0.0) as usize).min(cs.len()) };
                let pre: String = cs[..end].iter().collect();
                Ok(Value::Bool(pre.ends_with(&sub)))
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
            "Promise.ctor" => {
                let p = self.make_deferred_promise();
                let executor = Self::arg(&args, 0);
                let resolve = self.make_settler(p.clone(), false);
                let reject = self.make_settler(p.clone(), true);
                if matches!(executor, Value::Func(_)) {
                    if let Err(e) = self.call_value(executor, vec![resolve, reject]) {
                        if let Value::Obj(o) = &p {
                            let mut b = o.borrow_mut();
                            b.props.insert("__settled".into(), Value::Bool(true));
                            b.props.insert("__value".into(), Value::str(e));
                            b.props.insert("__rejected".into(), Value::Bool(true));
                        }
                    }
                }
                Ok(p)
            }
            "__settlePromise" => {
                let p = Self::arg(&args, 0);
                let v = Self::arg(&args, 1);
                let rej = Self::arg(&args, 2).truthy();
                if let Value::Obj(o) = &p {
                    let mut b = o.borrow_mut();
                    if !matches!(b.props.get("__settled"), Some(Value::Bool(true))) {
                        b.props.insert("__settled".into(), Value::Bool(true));
                        b.props.insert("__value".into(), v);
                        if rej {
                            b.props.insert("__rejected".into(), Value::Bool(true));
                        }
                    }
                }
                Ok(Value::Undef)
            }
            "promise.finally" => {
                let cur = self.this_val.clone().unwrap_or(Value::Undef);
                let cb = Self::arg(&args, 0);
                let next = self.make_deferred_promise();
                if !matches!(cb, Value::Undef) {
                    self.micro.push((next.clone(), cur, cb));
                } else if let Value::Obj(o) = &next {
                    o.borrow_mut().props.insert("__value".into(), unwrap_promise(&cur));
                }
                Ok(next)
            }
            "promise.race" => {
                let items = iterate(&Self::arg(&args, 0));
                if let Some(first) = items.first() {
                    return Ok(self.make_promise(unwrap_promise(first)));
                }
                Ok(self.make_deferred_promise())
            }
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
                let next = self.make_deferred_promise();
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
            "func.bind" => {
                let target = self.this_val.clone().unwrap_or(Value::Undef);
                let this_arg = Self::arg(&args, 0);
                let bound_args: Vec<Value> = args.iter().skip(1).cloned().collect();
                let env = Env::new(Some(self.globals.clone()));
                let bc = self.native("__boundCall", 3);
                env.declare("__boundCall", bc);
                env.declare("__fn", target);
                env.declare("__this", this_arg);
                env.declare("__bargs", Self::make_array(&bound_args));
                let body = vec![Stmt::Return(Some(Expr::Call(
                    Box::new(Expr::Ident("__boundCall".into())),
                    vec![
                        Expr::Ident("__fn".into()),
                        Expr::Ident("__this".into()),
                        Expr::Ident("__bargs".into()),
                        Expr::Spread(Box::new(Expr::Ident("a".into()))),
                    ],
                )))];
                return Ok(Value::Func(Rc::new(Func {
                    name: "bound".into(),
                    params: vec!["...a".into()],
                    body: Some(body),
                    env,
                    native: None,
                    class: None,
                    is_async: false,
                    props: std::cell::RefCell::new(HashMap::new()),
                })));
            }
            "__boundCall" => {
                let target = Self::arg(&args, 0);
                let this_arg = Self::arg(&args, 1);
                let bound = Self::arg(&args, 2);
                let mut all: Vec<Value> = iterate(&bound);
                all.extend(args.iter().skip(3).cloned());
                let saved = self.this_val.take();
                self.this_val = if matches!(this_arg, Value::Undef) { None } else { Some(this_arg) };
                let r = self.call_value(target, all);
                self.this_val = saved;
                return r;
            }
            "Function.proto" => {
                let saved = self.this_val.take();
                let r = self.call_value(Self::arg(&args, 0), Vec::new());
                self.this_val = saved;
                return r;
            }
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
            // ---- P5：ES module 运行时 ----
            "__prism_import" => {
                let spec = Self::arg(&args, 0).to_js_string();
                let referrer = self.module_referrer();
                self.load_module(&spec, referrer.as_deref())
            }
            "__prism_dynamic_import" => {
                let spec = Self::arg(&args, 0).to_js_string();
                let referrer = self.module_referrer();
                match self.load_module(&spec, referrer.as_deref()) {
                    Ok(ns) => Ok(self.make_promise(ns)),
                    Err(e) => {
                        self.errors.push(format!("动态 import 失败: {e}"));
                        // 返回已拒绝的 Promise，避免页面脚本同步崩溃
                        let p = self.make_deferred_promise();
                        let settler = self.make_settler(p.clone(), true);
                        let _ = self.call_value(settler, vec![Value::str(e)]);
                        Ok(p)
                    }
                }
            }
            "__prism_import_meta" => {
                let url = self.module_stack.last().cloned().unwrap_or_default();
                let o = self.make_obj_with(
                    ObjKind::Plain,
                    vec![("url", Value::str(url))],
                );
                Ok(o)
            }
            "__prism_export_star" => {
                let target = Self::arg(&args, 0);
                let source = Self::arg(&args, 1);
                let props: Vec<(String, Value)> = match &source {
                    Value::Obj(s) => s.borrow().props.iter()
                        .filter(|(k, _)| k.as_str() != "default" && k.as_str() != "__esModule")
                        .map(|(k, v)| (k.clone(), v.clone()))
                        .collect(),
                    _ => Vec::new(),
                };
                if let Value::Obj(t) = &target {
                    let mut tb = t.borrow_mut();
                    for (k, v) in props {
                        tb.props.insert(k, v);
                    }
                }
                Ok(Value::Undef)
            }
            // ---- fetch（同步请求包成 Promise；带 CORS 预检/ACAO 校验与 Cookie） ----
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
                let origin = crate::net::origin_of(&full);
                let page_origin = self
                    .base_url
                    .as_ref()
                    .and_then(|b| crate::url::Url::parse(b).ok())
                    .map(|u| crate::net::origin_of(&u))
                    .unwrap_or_else(|| "null".to_string());
                let _ = origin;
                // 解析 fetch(url, { method, headers, body })
                let init = Self::arg(&args, 1);
                let mut method = "GET".to_string();
                let mut body_str: Option<String> = None;
                let mut req_headers: Vec<(String, String)> = Vec::new();
                if let Value::Obj(rc) = &init {
                    let b = rc.borrow();
                    if let Some(m) = b.props.get("method") {
                        let ms = m.to_js_string();
                        if !ms.is_empty() { method = ms.to_ascii_uppercase(); }
                    }
                    if let Some(bd) = b.props.get("body") {
                        if !matches!(bd, Value::Undef | Value::Null) {
                            body_str = Some(bd.to_js_string());
                        }
                    }
                    if let Some(hs) = b.props.get("headers") {
                        if let Value::Obj(hrc) = hs {
                            if matches!(hrc.borrow().kind, ObjKind::Arr) {
                                let hb = hrc.borrow();
                                let len = hb.props.get("length").map(|v| v.to_num() as usize).unwrap_or(0);
                                for i in 0..len {
                                    if let Some(Value::Obj(pair)) = hb.props.get(&i.to_string()) {
                                        let p = pair.borrow();
                                        let k = p.props.get("0").map(|v| v.to_js_string()).unwrap_or_default();
                                        let v = p.props.get("1").map(|v| v.to_js_string()).unwrap_or_default();
                                        if !k.is_empty() { req_headers.push((k, v)); }
                                    }
                                }
                            } else {
                                for (k, v) in hrc.borrow().props.iter() {
                                    if !k.starts_with("__") { req_headers.push((k.clone(), v.to_js_string())); }
                                }
                            }
                        }
                    }
                }
                // P7：先问 Service Worker（作用域命中且 respondWith 给了响应就用它）
                let sw_hit = crate::sw::intercept(&full.display(), &method, &req_headers, body_str.as_deref());
                if let Some(sr) = sw_hit {
                    let mut hm = HashMap::new();
                    for (k, v) in &sr.headers {
                        hm.insert(k.clone(), Value::str(v.clone()));
                        hm.insert(format!("__raw:{}", k), Value::str(v.clone()));
                    }
                    let get_fn = self.native("response.headers.get", 1);
                    hm.insert("get".into(), get_fn);
                    return Ok(self.finish_fetch_promise(
                        String::from_utf8_lossy(&sr.body).to_string(),
                        sr.status,
                        sr.status >= 200 && sr.status < 400,
                        Some(hm),
                    ));
                }
                let resp = crate::net::fetch_cors(
                    &full,
                    &page_origin,
                    &method,
                    body_str.as_deref().map(|b| b.as_bytes()),
                    &req_headers,
                );
                let (body, status, ok, headers_obj) = match resp {
                    Ok(r) => {
                        let ok = r.status >= 200 && r.status < 400;
                        let mut hm = HashMap::new();
                        for (k, v) in &r.headers {
                            hm.insert(k.clone(), Value::str(v.clone()));
                            hm.insert(format!("__raw:{}", k), Value::str(v.clone()));
                        }
                        let get_fn = self.native("response.headers.get", 1);
                        hm.insert("get".into(), get_fn);
                        (String::from_utf8_lossy(&r.body).to_string(), r.status, ok, Some(hm))
                    }
                    Err(e) => {
                        // 浏览器控制台会记录 CORS/网络错误；Promise 以失败状态返回
                        eprintln!("[js] fetch 失败: {e}");
                        self.state.errors.push(format!("fetch: {e}"));
                        (e, 0u16, false, None)
                    }
                };
                let p = self.finish_fetch_promise(body, status, ok, headers_obj);
                Ok(p)
            }
            "response.headers.get" => {
                let name = Self::arg(&args, 0).to_js_string().to_ascii_lowercase();
                let cur = self.this_val.clone().unwrap_or(Value::Undef);
                Ok(match cur {
                    Value::Obj(rc) => {
                        let b = rc.borrow();
                        b.props.get(&name).or_else(|| b.props.get(&format!("__raw:{name}"))).cloned().unwrap_or(Value::Null)
                    }
                    _ => Value::Null,
                })
            }
            "response.text" => {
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
                Ok(self.make_promise(body))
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
                let parsed = json_parse(&body.to_js_string());
                Ok(self.make_promise(parsed))
            }
            // ---------------- P7：Response / Headers / Request / Cache Storage / Service Worker
            "response.clone" => {
                let cur = self.this_val.clone().unwrap_or(Value::Undef);
                Ok(match cur {
                    Value::Obj(rc) => {
                        let b = rc.borrow();
                        Value::Obj(Rc::new(RefCell::new(Obj { props: b.props.clone(), kind: b.kind.clone() })))
                    }
                    other => other,
                })
            }
            "response.arrayBuffer" => {
                let cur = self.this_val.clone().unwrap_or(Value::Undef);
                let body = match &cur {
                    Value::Obj(rc) => rc.borrow().props.get("__body").map(|v| v.to_js_string()).unwrap_or_default(),
                    _ => String::new(),
                };
                let vals: Vec<f64> = body.into_bytes().into_iter().map(|b| b as f64).collect();
                let ab = self.make_typed(vals, 1, "u8");
                Ok(self.make_promise(ab))
            }
            "headers.get" => {
                let name = Self::arg(&args, 0).to_js_string().to_ascii_lowercase();
                let cur = self.this_val.clone().unwrap_or(Value::Undef);
                Ok(match cur {
                    Value::Obj(rc) => rc.borrow().props.get(&name).cloned().unwrap_or(Value::Null),
                    _ => Value::Null,
                })
            }
            "headers.has" => {
                let name = Self::arg(&args, 0).to_js_string().to_ascii_lowercase();
                let cur = self.this_val.clone().unwrap_or(Value::Undef);
                Ok(match cur {
                    Value::Obj(rc) => Value::Bool(rc.borrow().props.contains_key(&name)),
                    _ => Value::Bool(false),
                })
            }
            "headers.append" | "headers.set" => {
                let name = Self::arg(&args, 0).to_js_string().to_ascii_lowercase();
                let val = Self::arg(&args, 1).to_js_string();
                if let Some(Value::Obj(rc)) = &self.this_val {
                    let mut b = rc.borrow_mut();
                    if name == "headers.append" || !b.props.contains_key(&name) {
                        b.props.insert(name, Value::str(val));
                    } else {
                        b.props.insert(name, Value::str(val));
                    }
                }
                Ok(Value::Undef)
            }
            "headers.delete" => {
                let name = Self::arg(&args, 0).to_js_string().to_ascii_lowercase();
                if let Some(Value::Obj(rc)) = &self.this_val {
                    rc.borrow_mut().props.remove(&name);
                }
                Ok(Value::Undef)
            }
            "caches.open" => {
                let name = Self::arg(&args, 0).to_js_string();
                crate::sw::cache_open(&name);
                let cache = self.make_cache_obj(&name);
                Ok(self.make_promise(cache))
            }
            "caches.has" => {
                let name = Self::arg(&args, 0).to_js_string();
                let has = crate::sw::cache_has(&name);
                Ok(self.make_promise(Value::Bool(has)))
            }
            "caches.delete" => {
                let name = Self::arg(&args, 0).to_js_string();
                let done = crate::sw::cache_delete_store(&name);
                Ok(self.make_promise(Value::Bool(done)))
            }
            "caches.keys" => {
                let names: Vec<Value> = crate::sw::cache_names().into_iter().map(Value::str).collect();
                let arr = Self::make_array(&names);
                Ok(self.make_promise(arr))
            }
            "caches.match" => {
                let url = self.req_url_of(&Self::arg(&args, 0));
                let hit = crate::sw::cache_match(None, &url);
                let v = match hit { Some(r) => self.response_value(r.status, &r.headers, &r.body), None => Value::Undef };
                Ok(self.make_promise(v))
            }
            "cache.put" => {
                let name = self.cache_this_name().unwrap_or_default();
                let url = self.req_url_of(&Self::arg(&args, 0));
                if let Some(r) = self.sw_response_from_value(&Self::arg(&args, 1)) {
                    crate::sw::cache_put(&name, &url, r);
                }
                Ok(self.make_promise(Value::Undef))
            }
            "cache.match" => {
                let name = self.cache_this_name().unwrap_or_default();
                let url = self.req_url_of(&Self::arg(&args, 0));
                let hit = crate::sw::cache_match(Some(&name), &url);
                let v = match hit { Some(r) => self.response_value(r.status, &r.headers, &r.body), None => Value::Undef };
                Ok(self.make_promise(v))
            }
            "cache.matchAll" => {
                let name = self.cache_this_name().unwrap_or_default();
                let url = self.req_url_of(&Self::arg(&args, 0));
                let hits = crate::sw::cache_match_all(Some(&name), &url);
                let items: Vec<Value> = hits.iter().map(|r| self.response_value(r.status, &r.headers, &r.body)).collect();
                let arr = Self::make_array(&items);
                Ok(self.make_promise(arr))
            }
            "cache.delete" => {
                let name = self.cache_this_name().unwrap_or_default();
                let url = self.req_url_of(&Self::arg(&args, 0));
                let done = crate::sw::cache_delete_entry(&name, &url);
                Ok(self.make_promise(Value::Bool(done)))
            }
            "cache.keys" => {
                let name = self.cache_this_name().unwrap_or_default();
                let keys: Vec<Value> = crate::sw::cache_keys(&name).into_iter().map(Value::str).collect();
                let arr = Self::make_array(&keys);
                Ok(self.make_promise(arr))
            }
            "cache.add" => {
                let name = self.cache_this_name().unwrap_or_default();
                let url = self.sw_resolve(&Self::arg(&args, 0).to_js_string());
                match self.sw_net_get(&url) {
                    Ok(r) => { crate::sw::cache_put(&name, &url, r); Ok(self.make_promise(Value::Undef)) }
                    Err(e) => { self.state.errors.push(format!("cache.add: {e}")); Ok(self.rejected_promise(&e)) }
                }
            }
            "cache.addAll" => {
                let name = self.cache_this_name().unwrap_or_default();
                let items = iterate(&Self::arg(&args, 0));
                let mut err: Option<String> = None;
                let mut fetched: Vec<(String, crate::sw::Response)> = Vec::new();
                for it in items {
                    let url = self.sw_resolve(&it.to_js_string());
                    match self.sw_net_get(&url) { Ok(r) => fetched.push((url, r)), Err(e) => { err = Some(e); break; } }
                }
                match err {
                    Some(e) => { self.state.errors.push(format!("cache.addAll: {e}")); Ok(self.rejected_promise(&e)) }
                    None => {
                        for (u, r) in fetched { crate::sw::cache_put(&name, &u, r); }
                        Ok(self.make_promise(Value::Undef))
                    }
                }
            }
            "sw.Response.ctor" => {
                let body_arg = Self::arg(&args, 0);
                let body = match &body_arg { Value::Undef | Value::Null => String::new(), other => other.to_js_string() };
                let mut status: u16 = 200;
                let mut headers: Vec<(String, String)> = Vec::new();
                if let Value::Obj(init) = Self::arg(&args, 1) {
                    let b = init.borrow();
                    if let Some(s) = b.props.get("status") { let n = s.to_num(); if n > 0.0 { status = n as u16; } }
                    if let Some(h) = b.props.get("headers") {
                        headers = self.headers_pairs_of(h);
                    }
                }
                let v = self.response_value(status, &headers, body.as_bytes());
                Ok(v)
            }
            "sw.Headers.ctor" => {
                let pairs = self.headers_pairs_of(&Self::arg(&args, 0));
                Ok(self.headers_obj(&pairs))
            }
            "sw.Request.ctor" => {
                let raw = Self::arg(&args, 0);
                let url = match &raw {
                    Value::Obj(rc) if rc.borrow().props.contains_key("__body") => rc.borrow().props.get("url").map(|v| v.to_js_string()).unwrap_or_default(),
                    other => self.sw_resolve(&other.to_js_string()),
                };
                let mut method = "GET".to_string();
                let mut headers: Vec<(String, String)> = Vec::new();
                let mut body = String::new();
                if let Value::Obj(init) = Self::arg(&args, 1) {
                    let b = init.borrow();
                    if let Some(m) = b.props.get("method") { let ms = m.to_js_string(); if !ms.is_empty() { method = ms.to_ascii_uppercase(); } }
                    if let Some(h) = b.props.get("headers") { headers = self.headers_pairs_of(h); }
                    if let Some(bd) = b.props.get("body") { if !matches!(bd, Value::Undef | Value::Null) { body = bd.to_js_string(); } }
                }
                let hv = self.headers_obj(&headers);
                let text_fn = self.native("sw.requestText", 0);
                let v = self.make_obj_with(ObjKind::Plain, vec![
                    ("url", Value::str(url)),
                    ("method", Value::str(method)),
                    ("headers", hv),
                    ("__body", Value::str(body)),
                    ("text", text_fn),
                ]);
                Ok(v)
            }
            "sw.requestText" => {
                let body = match &self.this_val {
                    Some(Value::Obj(rc)) => rc.borrow().props.get("__body").map(|v| v.to_js_string()).unwrap_or_default(),
                    _ => String::new(),
                };
                Ok(self.make_promise(Value::str(body)))
            }
            "sw.respondWith" => {
                let resp = Self::arg(&args, 0);
                if let Some(Value::Obj(rc)) = &self.this_val {
                    rc.borrow_mut().props.insert("__response".into(), resp);
                }
                Ok(Value::Undef)
            }
            "sw.waitUntil" | "sw.passThroughOnException" => Ok(Value::Undef),
            "sw.skipWaiting" | "sw.clientsClaim" => Ok(self.make_promise(Value::Undef)),
            "sw.register" => {
                let raw = Self::arg(&args, 0);
                let url_arg = match &raw {
                    Value::Obj(rc) => rc.borrow().props.get("scriptURL").map(|v| v.to_js_string()).unwrap_or_default(),
                    other => other.to_js_string(),
                };
                let full = self.sw_resolve(&url_arg);
                let mut scope = crate::sw::scope_for_script(&full);
                if let Value::Obj(opts) = Self::arg(&args, 1) {
                    if let Some(s) = opts.borrow().props.get("scope") {
                        let ss = s.to_js_string();
                        if !ss.is_empty() { scope = self.sw_resolve(&ss); }
                    }
                }
                let src_res: Result<String, String> = if full.starts_with("http://") || full.starts_with("https://") {
                    match crate::url::Url::parse(&full) {
                        Ok(u) => crate::net::fetch_with(&u, 5, None)
                            .map(|r| String::from_utf8_lossy(&r.body).to_string())
                            .map_err(|e| format!("取脚本失败：{e}")),
                        Err(e) => Err(format!("脚本地址无效：{e}")),
                    }
                } else {
                    let path = full.strip_prefix("file://").unwrap_or(&full);
                    std::fs::read(path).map(|b| String::from_utf8_lossy(&b).to_string()).map_err(|e| format!("读脚本失败：{e}"))
                };
                match src_res.and_then(|src| crate::sw::register(&full, &scope, &src, &full)) {
                    Ok(()) => {
                        let unreg = self.native("sw.unregister", 0);
                        let update = self.native("sw.update", 0);
                        let active = self.make_obj_with(ObjKind::Plain, vec![
                            ("state", Value::str("activated")),
                            ("scriptURL", Value::str(full.clone())),
                        ]);
                        let reg = self.make_obj_with(ObjKind::Plain, vec![
                            ("scope", Value::str(scope.clone())),
                            ("scriptURL", Value::str(full.clone())),
                            ("active", active),
                            ("installing", Value::Null),
                            ("waiting", Value::Null),
                            ("unregister", unreg),
                            ("update", update),
                        ]);
                        Ok(self.make_promise(reg))
                    }
                    Err(e) => {
                        self.state.errors.push(format!("serviceWorker.register: {e}"));
                        Ok(self.rejected_promise(&e))
                    }
                }
            }
            "sw.unregister" => {
                let scope = match &self.this_val {
                    Some(Value::Obj(rc)) => rc.borrow().props.get("scope").map(|v| v.to_js_string()).unwrap_or_default(),
                    _ => String::new(),
                };
                let done = if scope.is_empty() { false } else { crate::sw::unregister(&scope) };
                Ok(self.make_promise(Value::Bool(done)))
            }
            "sw.update" => Ok(self.make_promise(self.this_val.clone().unwrap_or(Value::Undef))),
            "sw.getRegistrations" => {
                let regs = crate::sw::registrations();
                let items: Vec<Value> = regs
                    .iter()
                    .map(|(scope, script)| {
                        self.make_obj_with(ObjKind::Plain, vec![
                            ("scope", Value::str(scope.clone())),
                            ("scriptURL", Value::str(script.clone())),
                        ])
                    })
                    .collect();
                let arr = Self::make_array(&items);
                Ok(self.make_promise(arr))
            }
            // ---------------- P8：WebExtension 宿主钩子
            "ext.storageDump" => {
                let id = Self::arg(&args, 0).to_js_string();
                Ok(Value::str(crate::extwe::storage_dump(&id)))
            }
            "ext.storageWrite" => {
                let id = Self::arg(&args, 0).to_js_string();
                let json = Self::arg(&args, 1).to_js_string();
                if crate::extwe::has_permission(&id, "storage") {
                    crate::extwe::storage_write(&id, &json);
                }
                Ok(Value::Undef)
            }
            "ext.sendMessage" => {
                let id = Self::arg(&args, 0).to_js_string();
                let json = Self::arg(&args, 1).to_js_string();
                Ok(match crate::extwe::send_message(&id, &json) {
                    Some(s) => Value::str(s),
                    None => Value::Undef,
                })
            }
            "ext.tabsQuery" => {
                let id = Self::arg(&args, 0).to_js_string();
                let q = Self::arg(&args, 1).to_js_string();
                if !crate::extwe::has_permission(&id, "tabs") {
                    return Ok(Value::str("[]"));
                }
                Ok(Value::str(crate::extwe::tabs_query(&id, &q)))
            }
            "ext.tabsGet" => {
                let id = Self::arg(&args, 0).to_js_string();
                let tab_id = Self::arg(&args, 1).to_num() as u64;
                if !crate::extwe::has_permission(&id, "tabs") {
                    return Ok(Value::Undef);
                }
                Ok(match crate::extwe::tabs_get(&id, tab_id) {
                    Some(s) => Value::str(s),
                    None => Value::Undef,
                })
            }
            "ext.action" => {
                let id = Self::arg(&args, 0).to_js_string();
                let method = Self::arg(&args, 1).to_js_string();
                let a = Self::arg(&args, 2).to_js_string();
                let tid = Self::arg(&args, 3).to_num().max(0.0) as u64;
                Ok(Value::str(crate::extwe::action_call(&id, &method, &a, tid)))
            }
            "ext.permissionsContains" => {
                let id = Self::arg(&args, 0).to_js_string();
                let json = Self::arg(&args, 1).to_js_string();
                let perms = crate::extwe::json_str_array(&json, "permissions");
                let origins = crate::extwe::json_str_array(&json, "origins");
                Ok(Value::Bool(crate::extwe::permissions_contains(&id, &perms, &origins)))
            }
            other => Err(format!("未实现的内建函数 {other}")),
        }
    }

    // ------------------------------------------------------------ P7：Service Worker 辅助

    fn make_ctor(&mut self, name: &str, native: &'static str) -> Value {
        Value::Func(Rc::new(Func {
            name: name.to_string(),
            params: vec!["a0".into(), "a1".into()],
            body: None,
            env: self.globals.clone(),
            native: Some(native),
            class: None,
            is_async: false,
            props: std::cell::RefCell::new(HashMap::new()),
        }))
    }

    fn rejected_promise(&mut self, msg: &str) -> Value {
        let then = self.native("promise.then", 1);
        let catch = self.native("promise.catch", 1);
        let fin = self.native("promise.finally", 1);
        self.make_obj_with(ObjKind::Plain, vec![
            ("__promise", Value::Bool(true)),
            ("__value", Value::str(msg)),
            ("__rejected", Value::Bool(true)),
            ("then", then),
            ("catch", catch),
            ("finally", fin),
        ])
    }

    fn sw_resolve(&self, u: &str) -> String {
        if u.starts_with("http://") || u.starts_with("https://") || u.starts_with("file://") {
            return u.to_string();
        }
        let base = self.base_url.as_ref().and_then(|b| crate::url::Url::parse(b).ok());
        match base.as_ref().and_then(|b| b.resolve(u)) {
            Some(x) => x.display(),
            None => u.to_string(),
        }
    }

    fn req_url_of(&self, v: &Value) -> String {
        match v {
            Value::Obj(rc) => {
                let b = rc.borrow();
                if b.props.get("method").is_some() || b.props.get("__body").is_some() {
                    if let Some(u) = b.props.get("url") { return u.to_js_string(); }
                }
                v.to_js_string()
            }
            other => other.to_js_string(),
        }
    }

    fn cache_this_name(&self) -> Option<String> {
        match &self.this_val {
            Some(Value::Obj(rc)) => rc.borrow().props.get("__cache_name").map(|v| v.to_js_string()),
            _ => None,
        }
    }

    fn headers_pairs_of(&self, h: &Value) -> Vec<(String, String)> {
        let mut out = Vec::new();
        if let Value::Obj(rc) = h {
            let b = rc.borrow();
            if matches!(b.kind, ObjKind::Arr) {
                let len = b.props.get("length").map(|v| v.to_num() as usize).unwrap_or(0);
                for i in 0..len {
                    if let Some(Value::Obj(pair)) = b.props.get(&i.to_string()) {
                        let p = pair.borrow();
                        let k = p.props.get("0").map(|v| v.to_js_string()).unwrap_or_default();
                        let v = p.props.get("1").map(|v| v.to_js_string()).unwrap_or_default();
                        if !k.is_empty() { out.push((k.to_ascii_lowercase(), v)); }
                    }
                }
            } else {
                for (k, v) in b.props.iter() {
                    if k.starts_with("__") || matches!(k.as_str(), "get" | "has" | "append" | "set" | "delete") { continue; }
                    if let Value::Str(_) = v { out.push((k.to_ascii_lowercase(), v.to_js_string())); }
                }
            }
        }
        out
    }

    fn headers_obj(&mut self, headers: &[(String, String)]) -> Value {
        let get = self.native("headers.get", 1);
        let has = self.native("headers.has", 1);
        let append = self.native("headers.append", 2);
        let set = self.native("headers.set", 2);
        let delete = self.native("headers.delete", 1);
        let mut props: HashMap<String, Value> = HashMap::new();
        for (k, v) in headers { props.insert(k.to_ascii_lowercase(), Value::str(v.clone())); }
        props.insert("get".into(), get);
        props.insert("has".into(), has);
        props.insert("append".into(), append);
        props.insert("set".into(), set);
        props.insert("delete".into(), delete);
        Value::Obj(Rc::new(RefCell::new(Obj { props, kind: ObjKind::Plain })))
    }

    /// 构造浏览器 `Response` 形状的对象（不带 Promise 外壳）
    fn response_value(&mut self, status: u16, headers: &[(String, String)], body: &[u8]) -> Value {
        let hv = self.headers_obj(headers);
        let text_fn = self.native("response.text", 0);
        let json_fn = self.native("response.json", 0);
        let clone_fn = self.native("response.clone", 0);
        let ab_fn = self.native("response.arrayBuffer", 0);
        let body_str = String::from_utf8_lossy(body).to_string();
        self.make_obj_with(ObjKind::Plain, vec![
            ("__body", Value::str(body_str)),
            ("status", Value::Num(status as f64)),
            ("ok", Value::Bool(status >= 200 && status < 400)),
            ("headers", hv),
            ("text", text_fn),
            ("json", json_fn),
            ("clone", clone_fn),
            ("arrayBuffer", ab_fn),
        ])
    }

    /// fetch 的返回值：已决 Promise，解析为带 Response 形状的对象
    fn finish_fetch_promise(&mut self, body: String, status: u16, ok: bool, headers_obj: Option<HashMap<String, Value>>) -> Value {
        let text_fn = self.native("response.text", 0);
        let json_fn = self.native("response.json", 0);
        let clone_fn = self.native("response.clone", 0);
        let ab_fn = self.native("response.arrayBuffer", 0);
        let then = self.native("promise.then", 1);
        let catch = self.native("promise.catch", 1);
        let fin = self.native("promise.finally", 1);
        let headers_val = match headers_obj {
            Some(hm) => Value::Obj(Rc::new(RefCell::new(Obj { props: hm, kind: ObjKind::Plain }))),
            None => Value::Undef,
        };
        let inner = self.make_obj_with(ObjKind::Plain, vec![
            ("__body", Value::str(body)),
            ("status", Value::Num(status as f64)),
            ("ok", Value::Bool(ok)),
            ("headers", headers_val),
            ("text", text_fn),
            ("json", json_fn),
            ("clone", clone_fn),
            ("arrayBuffer", ab_fn),
        ]);
        let p = self.make_obj_with(ObjKind::Plain, vec![
            ("__promise", Value::Bool(true)),
            ("__value", Value::Undef),
            ("__settled", Value::Bool(true)),
            ("then", then),
            ("catch", catch),
            ("finally", fin),
        ]);
        if let Value::Obj(rc) = &p {
            let mut b = rc.borrow_mut();
            b.props.insert("__value".into(), inner);
            if status == 0 {
                b.props.insert("__rejected".into(), Value::Bool(true));
            }
        }
        p
    }

    fn make_cache_obj(&mut self, name: &str) -> Value {
        let put = self.native("cache.put", 2);
        let m = self.native("cache.match", 1);
        let ma = self.native("cache.matchAll", 1);
        let del = self.native("cache.delete", 1);
        let keys = self.native("cache.keys", 0);
        let add = self.native("cache.add", 1);
        let add_all = self.native("cache.addAll", 1);
        self.make_obj_with(ObjKind::Plain, vec![
            ("__cache_name", Value::str(name)),
            ("put", put),
            ("match", m),
            ("matchAll", ma),
            ("delete", del),
            ("keys", keys),
            ("add", add),
            ("addAll", add_all),
        ])
    }

    fn sw_net_get(&mut self, url: &str) -> Result<crate::sw::Response, String> {
        let u = crate::url::Url::parse(url).map_err(|e| format!("地址无效：{e}"))?;
        let r = crate::net::fetch_with(&u, 5, None)?;
        Ok(crate::sw::Response { status: r.status, headers: r.headers.clone(), body: r.body.clone() })
    }

    fn sw_response_from_value(&mut self, v: &Value) -> Option<crate::sw::Response> {
        let v = unwrap_promise(v);
        let Value::Obj(rc) = &v else { return None };
        let b = rc.borrow();
        let body_val = b.props.get("__body")?;
        b.props.get("ok")?;
        let body = match body_val { Value::Str(s) => s.as_bytes().to_vec(), other => other.to_js_string().into_bytes() };
        let status = b.props.get("status").map(|s| s.to_num() as u16).unwrap_or(200);
        let mut headers = Vec::new();
        if let Some(Value::Obj(h)) = b.props.get("headers") {
            for (k, val) in h.borrow().props.iter() {
                if k.starts_with("__") || matches!(k.as_str(), "get" | "has" | "append" | "set" | "delete") { continue; }
                if let Value::Str(_) = val { headers.push((k.clone(), val.to_js_string())); }
            }
        }
        Some(crate::sw::Response { status, headers, body })
    }

    /// Service Worker 线程收到一次 fetch 请求：派发 `fetch` 事件并取 `respondWith` 的结果
    pub fn sw_handle_fetch(&mut self, req: crate::sw::Request) -> Option<crate::sw::Response> {
        let hv = self.headers_obj(&req.headers);
        let text_fn = self.native("sw.requestText", 0);
        let req_obj = self.make_obj_with(ObjKind::Plain, vec![
            ("url", Value::str(req.url.clone())),
            ("method", Value::str(req.method.clone())),
            ("headers", hv),
            ("__body", Value::str(req.body.clone().unwrap_or_default())),
            ("text", text_fn),
        ]);
        let respond = self.native("sw.respondWith", 1);
        let wait = self.native("sw.waitUntil", 1);
        let passthrough = self.native("sw.passThroughOnException", 0);
        let event = self.make_obj_with(ObjKind::Plain, vec![
            ("type", Value::str("fetch")),
            ("request", req_obj),
            ("respondWith", respond),
            ("waitUntil", wait),
            ("passThroughOnException", passthrough),
            ("__response", Value::Undef),
        ]);
        let listeners: Vec<Value> = self
            .state
            .listeners
            .iter()
            .filter(|l| l.node == usize::MAX && l.event == "fetch")
            .map(|l| Value::Func(l.func.clone()))
            .collect();
        let win = self.state.globals.get("self").or_else(|| self.state.globals.get("window"));
        let onfetch = match &win {
            Some(Value::Obj(w)) => w.borrow().props.get("onfetch").cloned(),
            _ => None,
        };
        let saved = self.this_val.take();
        self.this_val = win.clone();
        for f in listeners {
            if let Err(e) = self.call_value(f, vec![event.clone()]) {
                self.state.errors.push(e);
            }
        }
        if let Some(f @ Value::Func(_)) = onfetch {
            if let Err(e) = self.call_value(f, vec![event.clone()]) {
                self.state.errors.push(e);
            }
        }
        self.this_val = saved;
        // respondWith 常拿到一条 then 链：逐轮排水 + 拆嵌套 Promise，直到它落定
        let mut out: Option<crate::sw::Response> = None;
        for _ in 0..32 {
            self.drain_microtasks();
            self.flush_immediate_timers(8);
            self.drain_microtasks();
            let cur = match &event {
                Value::Obj(rc) => rc.borrow().props.get("__response").cloned().unwrap_or(Value::Undef),
                _ => Value::Undef,
            };
            if value_pending(&cur) {
                continue;
            }
            let deep = unwrap_promise(&cur);
            out = self.sw_response_from_value(&deep);
            break;
        }
        let errs: Vec<String> = self.state.errors.drain(..).collect();
        for e in errs {
            eprintln!("[sw] handler error: {e}");
        }
        out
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
        if let Some(v) = SHARED_ELEMENTS.with(|m| m.borrow().get(&id).cloned()) { return v; }
        let v = self.make_obj(ObjKind::Element(id));
        SHARED_ELEMENTS.with(|m| { m.borrow_mut().insert(id, v.clone()); });
        v
    }

    /// 触发一次事件：捕获阶段（根→目标）→ 目标 → 冒泡阶段（目标→根）。
    /// 事件对象带 `stopPropagation` / `preventDefault`，
    /// `addEventListener` 第三参数为 true 或在 `{capture:true}` 时进捕获阶段。
    pub fn dispatch(&mut self, node: usize, event: &str, node_path: &[usize]) -> bool {
        let r = self.dispatch_with(node, event, node_path, Vec::new());
        self.drain_microtasks();
        self.flush_mutations();
        r
    }

    fn event_prevented(ev: &Value) -> bool {
        if let Value::Obj(o) = ev {
            matches!(o.borrow().props.get("__prevented"), Some(Value::Bool(true)))
        } else {
            false
        }
    }

    /// 带额外字段的事件（如鼠标坐标 `clientX/clientY`）
    pub fn dispatch_with(
        &mut self,
        node: usize,
        event: &str,
        node_path: &[usize],
        extra: Vec<(&str, Value)>,
    ) -> bool {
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

        // node_path 是"叶子→根"，捕获要从根往叶子走；末尾补 document 节点（0）
        let mut chain: Vec<usize> = node_path.to_vec();
        if chain.is_empty() || chain[0] != node {
            chain.insert(0, node);
        }
        if chain.last().copied() != Some(self.host.document_node()) {
            chain.push(self.host.document_node());
        }
        chain.dedup();
        let mut capture_order: Vec<usize> = chain.clone();
        capture_order.reverse();

        // 1) 捕获阶段（window 在最顶层，目标自身不在这里，避免重复触发）
        if !self.fire(usize::MAX, event, &ev, true, node) { return Self::event_prevented(&ev); }
        for target in &capture_order {
            if *target == node {
                continue;
            }
            if !self.fire(*target, event, &ev, true, node) {
                return Self::event_prevented(&ev);
            }
        }
        // 2) 目标阶段：捕获监听器先跑，再跑冒泡监听器
        if !self.fire(node, event, &ev, true, node) {
            return Self::event_prevented(&ev);
        }
        if !self.fire(node, event, &ev, false, node) {
            return Self::event_prevented(&ev);
        }
        // 3) 冒泡阶段：从目标的父节点往根，最后到 window
        for target in chain.iter().skip(1) {
            if !self.fire(*target, event, &ev, false, node) {
                return Self::event_prevented(&ev);
            }
        }
        let _ = self.fire(usize::MAX, event, &ev, false, node);
        Self::event_prevented(&ev)
    }

    // ------------------------------------------------------------ P1 运行时支撑

    fn this_worker_id(&self) -> Option<u64> {
        if let Some(Value::Obj(o)) = &self.this_val {
            if let Some(Value::Num(n)) = o.borrow().props.get("__workerid") {
                if *n >= 0.0 { return Some(*n as u64); }
            }
        }
        None
    }

    fn this_sse_id(&self) -> Option<u64> {
        if let Some(Value::Obj(o)) = &self.this_val {
            if let Some(Value::Num(n)) = o.borrow().props.get("__sseid") {
                if *n >= 0.0 { return Some(*n as u64); }
            }
        }
        None
    }

    fn this_ws_id(&self) -> Option<u64> {
        if let Some(Value::Obj(o)) = &self.this_val {
            if let Some(Value::Num(n)) = o.borrow().props.get("__wsid") {
                if *n >= 0.0 { return Some(*n as u64); }
            }
        }
        None
    }

    /// P3：轮询所有 WebSocket 的连接/消息/关闭事件并派发到 on* 与 addEventListener。
    pub fn flush_ws_events(&mut self) -> usize {
        let ids: Vec<u64> = self.state.ws.keys().copied().collect();
        let mut handled = 0usize;
        for id in ids {
            let Some((handle, obj)) = self.state.ws.get(&id).map(|w| (w.handle.clone(), w.obj.clone())) else { continue };
            let evs = handle.poll();
            for ev in evs {
                handled += 1;
                let (ty, mut extra): (&str, Vec<(&str, Value)>) = match ev {
                    crate::net::WsEvent::Open => ("open", Vec::new()),
                    crate::net::WsEvent::Text(s) => ("message", vec![("data", Value::str(s))]),
                    crate::net::WsEvent::Binary(b) => ("message", vec![("data", Value::str(String::from_utf8_lossy(&b).to_string()))]),
                    crate::net::WsEvent::Error(e) => ("error", vec![("message", Value::str(e))]),
                    crate::net::WsEvent::Closed { code, clean } => ("close", vec![("code", Value::Num(code as f64)), ("wasClean", Value::Bool(clean))]),
                };
                let state_num = match ty {
                    "open" | "message" => 1.0,
                    "close" | "error" => 3.0,
                    _ => 1.0,
                };
                if let Value::Obj(o) = &obj {
                    o.borrow_mut().props.insert("readyState".into(), Value::Num(state_num));
                }
                extra.push(("type", Value::str(ty)));
                extra.push(("target", obj.clone()));
                extra.push(("currentTarget", obj.clone()));
                extra.push(("srcElement", obj.clone()));
                let event = self.make_obj_with(ObjKind::Plain, extra);
                let mut callbacks: Vec<Value> = Vec::new();
                if let Value::Obj(o) = &obj {
                    let prop = format!("on{ty}");
                    if let Some(f @ Value::Func(_)) = o.borrow().props.get(&prop).cloned() {
                        callbacks.push(f);
                    }
                }
                if let Some(m) = self.state.ws_listeners.get(&id) {
                    if let Some(list) = m.get(ty) {
                        callbacks.extend(list.iter().cloned());
                    }
                }
                for f in callbacks {
                    if let Err(e) = self.call_value(f, vec![event.clone()]) {
                        self.state.errors.push(e);
                    }
                }
                self.drain_microtasks();
                if ty == "close" {
                    self.state.ws.remove(&id);
                    self.state.ws_listeners.remove(&id);
                }
            }
        }
        // P4：EventSource / SSE 事件派发
        let sids: Vec<u64> = self.state.sse.keys().copied().collect();
        for id in sids {
            let Some((handle, obj)) = self.state.sse.get(&id).map(|s| (s.handle.clone(), s.obj.clone())) else { continue };
            let evs = handle.poll();
            for ev in evs {
                handled += 1;
                let (ty, mut extra): (&str, Vec<(&str, Value)>) = match ev {
                    crate::net::SseEvent::Open => ("open", Vec::new()),
                    crate::net::SseEvent::Message { data, event, last_id } => ("message", vec![
                        ("data", Value::str(data)),
                        ("event", Value::str(event)),
                        ("lastEventId", Value::str(last_id)),
                    ]),
                    crate::net::SseEvent::Error(e) => ("error", vec![("message", Value::str(e))]),
                };
                if let Value::Obj(o) = &obj {
                    let st = if ty == "open" { 1.0 } else if ty == "error" { 0.0 } else { 1.0 };
                    o.borrow_mut().props.insert("readyState".into(), Value::Num(st));
                }
                extra.push(("type", Value::str(ty)));
                extra.push(("target", obj.clone()));
                extra.push(("currentTarget", obj.clone()));
                extra.push(("srcElement", obj.clone()));
                let event = self.make_obj_with(ObjKind::Plain, extra);
                let mut callbacks: Vec<Value> = Vec::new();
                if let Value::Obj(o) = &obj {
                    let prop = format!("on{ty}");
                    if let Some(f @ Value::Func(_)) = o.borrow().props.get(&prop).cloned() {
                        callbacks.push(f);
                    }
                }
                if let Some(m) = self.state.sse_listeners.get(&id) {
                    if let Some(list) = m.get(ty) {
                        callbacks.extend(list.iter().cloned());
                    }
                }
                for f in callbacks {
                    if let Err(e) = self.call_value(f, vec![event.clone()]) {
                        self.state.errors.push(e);
                    }
                }
                self.drain_microtasks();
                if ty == "error" {
                    self.state.sse.remove(&id);
                    self.state.sse_listeners.remove(&id);
                }
            }
        }
        // P4：Web Worker 回传消息
        let wids: Vec<u64> = self.state.workers.keys().copied().collect();
        for id in wids {
            let Some((events, obj)) = self.state.workers.get(&id).map(|w| (w.events.clone(), w.obj.clone())) else { continue };
            let batch: Vec<WorkerEvent> = {
                let mut g = events.lock().unwrap_or_else(|e| e.into_inner());
                std::mem::take(&mut *g)
            };
            if std::env::var("PRISM_WORKER_DEBUG").is_ok() && !batch.is_empty() { eprintln!("[main] worker events: {:?}", batch); }
            for ev in batch {
                handled += 1;
                let (ty, mut extra): (&str, Vec<(&str, Value)>) = match ev {
                    WorkerEvent::Message(d) => ("message", vec![("data", Value::str(d))]),
                    WorkerEvent::Error(e) => ("error", vec![("message", Value::str(e))]),
                };
                extra.push(("type", Value::str(ty)));
                extra.push(("target", obj.clone()));
                extra.push(("currentTarget", obj.clone()));
                let event = self.make_obj_with(ObjKind::Plain, extra);
                let mut callbacks: Vec<Value> = Vec::new();
                if let Value::Obj(o) = &obj {
                    let prop = format!("on{ty}");
                    if let Some(f @ Value::Func(_)) = o.borrow().props.get(&prop).cloned() {
                        callbacks.push(f);
                    }
                }
                if let Some(m) = self.state.worker_listeners.get(&id) {
                    if let Some(list) = m.get(ty) {
                        callbacks.extend(list.iter().cloned());
                    }
                }
                for f in callbacks {
                    if let Err(e) = self.call_value(f, vec![event.clone()]) {
                        self.state.errors.push(e);
                    }
                }
                self.drain_microtasks();
            }
        }
        handled
    }

    fn ensure_history(&mut self) {
        if self.history_inited { return; }
        self.history_inited = true;
        let url = PAGE_URL.with(|p| p.borrow().clone())
            .or_else(|| self.base_url.clone())
            .unwrap_or_default();
        self.history_entries = vec![(url, Value::Null)];
        self.history_idx = 0;
        self.sync_history_obj();
    }

    fn sync_history_obj(&mut self) {
        if let Some(Value::Obj(h)) = self.globals.get("history") {
            let state = self.history_entries.get(self.history_idx).map(|e| e.1.clone()).unwrap_or(Value::Null);
            let len = self.history_entries.len().max(1) as f64;
            let mut b = h.borrow_mut();
            b.props.insert("state".into(), state);
            b.props.insert("length".into(), Value::Num(len));
            let idx = self.history_idx.min(self.history_entries.len().saturating_sub(1));
            let cur = self.history_entries.get(idx).cloned();
            drop(b);
            if let (Some(Value::Obj(n)), Some((u, st))) = (self.globals.get("navigation"), cur.clone()) {
                let entry = self.make_obj_with(ObjKind::Plain, vec![
                    ("url", Value::str(u)),
                    ("index", Value::Num(idx as f64)),
                    ("id", Value::str(format!("entry-{idx}"))),
                    ("key", Value::str(format!("key-{idx}"))),
                    ("sameDocument", Value::Bool(true)),
                    ("__state", st),
                ]);
                let mut nb = n.borrow_mut();
                nb.props.insert("currentEntry".into(), entry);
                nb.props.insert("canGoBack".into(), Value::Bool(idx > 0));
                nb.props.insert("canGoForward".into(), Value::Bool(idx + 1 < self.history_entries.len()));
            }
        }
    }

    fn update_location_props(&mut self, url: &str) {
        let (proto, host, port, path, search, hash) = Self::url_parse(url, None);
        let origin = if proto.is_empty() || host.is_empty() { "null".to_string() } else {
            let hp = if port.is_empty() { host.clone() } else { format!("{host}:{port}") };
            format!("{proto}//{hp}")
        };
        let hostport = if port.is_empty() { host.clone() } else { format!("{host}:{port}") };
        let href = if origin == "null" { url.to_string() } else { format!("{origin}{path}{search}{hash}") };
        if let Some(Value::Obj(loc)) = self.globals.get("location") {
            let mut b = loc.borrow_mut();
            b.props.insert("href".into(), Value::str(href));
            b.props.insert("protocol".into(), Value::str(proto));
            b.props.insert("host".into(), Value::str(hostport));
            b.props.insert("hostname".into(), Value::str(host));
            b.props.insert("port".into(), Value::str(port));
            b.props.insert("pathname".into(), Value::str(path));
            b.props.insert("search".into(), Value::str(search));
            b.props.insert("hash".into(), Value::str(hash));
            b.props.insert("origin".into(), Value::str(origin));
        }
    }

    fn set_current_url(&mut self, url: &str) {
        PAGE_URL.with(|p| *p.borrow_mut() = Some(url.to_string()));
        self.base_url = Some(url.to_string());
        self.spa_url = Some(url.to_string());
        self.update_location_props(url);
    }

    fn resolve_url_against(base: &str, rel: &str) -> String {
        let rel = rel.trim();
        if rel.is_empty() { return base.to_string(); }
        let has_scheme = rel.find("://").map(|i| i > 0 && !rel[..i].contains('/')).unwrap_or(false)
            || rel.starts_with("data:") || rel.starts_with("mailto:") || rel.starts_with("javascript:");
        if has_scheme { return rel.to_string(); }
        let scheme_end = base.find("://").map(|i| i + 3);
        if rel.starts_with("//") {
            if let Some(se) = base.find("://") { return format!("{}:{}", &base[..se], rel); }
            return rel.to_string();
        }
        let (base_no_hash, _base_hash) = match base.find('#') { Some(i) => (&base[..i], &base[i..]), None => (base, "") };
        if let Some(h) = rel.strip_prefix('#') {
            return format!("{base_no_hash}#{h}");
        }
        let (base_no_q, _base_q) = match base_no_hash.find('?') { Some(i) => (&base_no_hash[..i], &base_no_hash[i..]), None => (base_no_hash, "") };
        if let Some(q) = rel.strip_prefix('?') {
            return format!("{base_no_q}?{q}");
        }
        let (prefix, base_path) = if let Some(se) = scheme_end {
            let rest = &base[se..];
            match rest.find('/') {
                Some(i) => (&base[..se + i], &rest[i..]),
                None => (base, "/"),
            }
        } else {
            ("", base_no_q)
        };
        let mut segs: Vec<&str> = if rel.starts_with('/') { Vec::new() } else {
            base_path.rsplit_once('/').map(|(d, _)| d.split('/').filter(|x| !x.is_empty()).collect()).unwrap_or_default()
        };
        for part in rel.split('/') {
            match part {
                "" | "." => {}
                ".." => { segs.pop(); }
                x => segs.push(x),
            }
        }
        let path = format!("/{}", segs.join("/"));
        if prefix.is_empty() { path } else { format!("{prefix}{path}") }
    }

    fn history_apply(&mut self, replace: bool, state: Value, rel: Option<String>) {
        self.ensure_history();
        let cur = self.history_entries.get(self.history_idx).map(|e| e.0.clone())
            .or_else(|| PAGE_URL.with(|p| p.borrow().clone())).unwrap_or_default();
        let next_url = match rel {
            Some(r) if !r.is_empty() => {
                let resolved = Self::resolve_url_against(&cur, &r);
                // 只允许同源（pushState 安全约束）；本地文件/特殊地址放过
                let cd = Self::url_parse(&cur, None);
                let nd = Self::url_parse(&resolved, None);
                if !cd.0.is_empty() && !nd.0.is_empty() && (cd.0 != nd.0 || cd.1 != nd.1 || cd.2 != nd.2) {
                    cur.clone()
                } else { resolved }
            }
            _ => cur.clone(),
        };
        let st = if matches!(state, Value::Undef) { Value::Null } else { state };
        let hi = self.history_idx;
        if replace {
            if let Some(e) = self.history_entries.get_mut(hi) {
                e.0 = next_url.clone();
                e.1 = st;
            }
        } else {
            if hi + 1 < self.history_entries.len() {
                self.history_entries.truncate(hi + 1);
            }
            self.history_entries.push((next_url.clone(), st));
            self.history_idx = self.history_entries.len() - 1;
        }
        if next_url != cur {
            self.set_current_url(&next_url);
        }
        self.sync_history_obj();
    }

    fn history_go(&mut self, delta: i64) {
        self.ensure_history();
        let n = self.history_entries.len() as i64;
        if n == 0 { return; }
        let ni = (self.history_idx as i64 + delta).clamp(0, n - 1) as usize;
        if ni == self.history_idx || ni >= self.history_entries.len() { return; }
        let old_url = PAGE_URL.with(|p| p.borrow().clone()).unwrap_or_default();
        let old_hash = Self::url_parse(&old_url, None).5;
        self.history_idx = ni;
        let (url, state) = self.history_entries[ni].clone();
        self.set_current_url(&url);
        self.sync_history_obj();
        self.dispatch_with(0, "popstate", &[0], vec![("state", state)]);
        let new_hash = Self::url_parse(&url, None).5;
        if new_hash != old_hash {
            self.dispatch_with(0, "hashchange", &[0], vec![("oldURL", Value::str(old_url)), ("newURL", Value::str(url))]);
        }
        self.drain_microtasks();
        self.flush_mutations();
    }

    /// P1 生命周期：loading → interactive（DOMContentLoaded）→ complete（load）
    pub fn fire_load_events(&mut self) {
        self.ensure_history();
        self.ready_state = "interactive".into();
        self.dispatch_with(0, "readystatechange", &[0], Vec::new());
        self.dispatch_with(0, "DOMContentLoaded", &[0], Vec::new());
        self.ready_state = "complete".into();
        self.dispatch_with(0, "readystatechange", &[0], Vec::new());
        self.dispatch_with(0, "load", &[0], Vec::new());
        self.drain_microtasks();
        self.flush_mutations();
    }

    fn node_list_value(&mut self, ids: &[usize]) -> Value {
        let mut h = HashMap::new();
        for (i, id) in ids.iter().enumerate() {
            h.insert(i.to_string(), self.element(*id));
        }
        h.insert("length".into(), Value::Num(ids.len() as f64));
        Value::Obj(Rc::new(RefCell::new(Obj { props: h, kind: ObjKind::Arr })))
    }

    fn queue_mutation(&mut self, kind: &str, target: usize, added: Vec<usize>, removed: Vec<usize>, attr: Option<&str>) {
        if self.observers.is_empty() { return; }
        let matched: Vec<usize> = self.observers.iter().enumerate().filter(|(_, o)| {
            let ok_kind = match kind {
                "childList" => o.child_list,
                "attributes" => o.attributes,
                "characterData" => o.character_data,
                _ => false,
            };
            if !ok_kind { return false; }
            if target == o.target { return true; }
            if !o.subtree { return false; }
            let mut cur = self.host.parent_node(target);
            let mut depth = 0;
            while let Some(p) = cur {
                if p == o.target { return true; }
                cur = self.host.parent_node(p);
                depth += 1;
                if depth > 256 { break; }
            }
            false
        }).map(|(i, _)| i).collect();
        for oi in matched {
            let tval = self.element(target);
            let added_v = self.node_list_value(&added);
            let removed_v = self.node_list_value(&removed);
            let mut h = HashMap::new();
            h.insert("type".into(), Value::str(kind));
            h.insert("target".into(), tval);
            h.insert("addedNodes".into(), added_v);
            h.insert("removedNodes".into(), removed_v);
            h.insert("attributeName".into(), match attr { Some(a) => Value::str(a), None => Value::Null });
            h.insert("oldValue".into(), Value::Null);
            h.insert("previousSibling".into(), Value::Null);
            h.insert("nextSibling".into(), Value::Null);
            let rec = Value::Obj(Rc::new(RefCell::new(Obj { props: h, kind: ObjKind::Plain })));
            self.observers[oi].pending.push(rec);
        }
    }

    pub fn flush_mutations(&mut self) {
        for _ in 0..8 {
            let Some(oi) = self.observers.iter().position(|o| !o.pending.is_empty()) else { break };
            let records = std::mem::take(&mut self.observers[oi].pending);
            let cb = self.observers[oi].callback.clone();
            let obj = self.observers[oi].obj.clone();
            if !matches!(cb, Value::Func(_)) { continue; }
            let mut h = HashMap::new();
            for (i, r) in records.iter().enumerate() { h.insert(i.to_string(), r.clone()); }
            h.insert("length".into(), Value::Num(records.len() as f64));
            let arr = Value::Obj(Rc::new(RefCell::new(Obj { props: h, kind: ObjKind::Arr })));
            let saved = self.this_val.take();
            self.this_val = Some(obj.clone());
            let r = self.call_value(cb, vec![arr, obj]);
            self.this_val = saved;
            if let Err(e) = r { self.errors.push(e.clone()); self.host.fail(&e); }
        }
    }

    fn construct_custom(&mut self, ctor: Value, id: usize) -> Value {
        let wrapper = self.element(id);
        let Value::Func(fun) = ctor.clone() else { return wrapper };
        if let Value::Obj(rc) = &wrapper {
            if let Some(cv) = &fun.class {
                let mut b = rc.borrow_mut();
                b.kind = ObjKind::Element(id);
                b.props.insert("__proto__".into(), Value::Obj(cv.proto.clone()));
            }
            self.custom_instances.insert(id, wrapper.clone());
            SHARED_ELEMENTS.with(|m| { m.borrow_mut().insert(id, wrapper.clone()); });
        }
        if let Some(body) = fun.body.clone() {
            if !body.is_empty() {
                let env = Env::new_func(Some(fun.env.clone()));
                for (i, p) in fun.params.iter().enumerate() {
                    if let Some(rest) = p.strip_prefix("...") {
                        env.declare(rest, self.node_list_value(&[]));
                    } else {
                        let _ = i;
                    }
                }
                self.hoist(&body, &env);
                self.hoist_vars(&body, &env);
                let saved = self.this_val.take();
                self.this_val = Some(wrapper.clone());
                let r = self.exec_block(&body, &env);
                self.this_val = saved;
                if let Err(e) = r {
                    self.errors.push(e.clone());
                    self.host.fail(&e);
                }
            }
        }
        wrapper
    }

    fn invoke_lifecycle(&mut self, id: usize, name: &str) {
        let Some(wrapper) = self.custom_instances.get(&id).cloned() else { return };
        let f = self.get_prop(&wrapper, name);
        if matches!(f, Value::Func(_)) {
            let saved = self.this_val.take();
            self.this_val = Some(wrapper);
            let r = self.call_value(f, Vec::new());
            self.this_val = saved;
            if let Err(e) = r { self.errors.push(e.clone()); self.host.fail(&e); }
        }
    }

    fn connected_subtree(&mut self, id: usize) {
        let mut stack = vec![id];
        let mut seen = 0;
        while let Some(n) = stack.pop() {
            seen += 1;
            if seen > 4096 { break; }
            self.invoke_lifecycle(n, "connectedCallback");
            for c in self.host.child_nodes(n) { stack.push(c); }
        }
    }

    fn disconnected_subtree(&mut self, id: usize) {
        let mut stack = vec![id];
        let mut seen = 0;
        while let Some(n) = stack.pop() {
            seen += 1;
            if seen > 4096 { break; }
            self.invoke_lifecycle(n, "disconnectedCallback");
            for c in self.host.child_nodes(n) { stack.push(c); }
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
        if std::env::var("PRISM_JS_TRACE").is_ok() && event == "click" {
            eprintln!("[evt] node={target} event={event} capture={capture} hits={}", hits.len());
        }
        let mut handlers: Vec<Value> = hits.into_iter().map(Value::Func).collect();
        // P1：支持 el.onclick / window.onpopstate / document.on... 这类属性处理器
        if !capture {
            let key = format!("on{event}");
            let hv = if target == usize::MAX {
                self.globals.get(&key).unwrap_or(Value::Undef)
            } else if target == self.host.document_node() {
                match self.globals.get("document") {
                    Some(Value::Obj(d)) => d.borrow().props.get(&key).cloned().unwrap_or(Value::Undef),
                    _ => Value::Undef,
                }
            } else {
                match self.element(target) {
                    Value::Obj(rc) => rc.borrow().props.get(&key).cloned().unwrap_or(Value::Undef),
                    _ => Value::Undef,
                }
            };
            if let Value::Func(f) = hv { handlers.push(Value::Func(f)); }
        }
        for f in handlers {
            // currentTarget 必须是正在处理的那个节点
            let target_val = if target == usize::MAX {
                self.globals.get("window").unwrap_or(Value::Undef)
            } else {
                self.element(target)
            };
            if let (Value::Obj(o), Value::Obj(e)) = (target_val.clone(), ev) {
                e.borrow_mut()
                    .props
                    .insert("currentTarget".into(), Value::Obj(o));
            }
            let saved = self.this_val.take();
            self.this_val = Some(target_val);
            if let Err(e) = self.call_value(f, vec![ev.clone()]) {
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


// ---------------------------------------------------------------- Web Worker（P4）
// 每个 Worker 在独立 OS 线程里拥有独立 JS 运行时；主线程与 Worker 之间通过 channel 传消息。

#[derive(Clone, Debug)]
pub enum WorkerEvent {
    Message(String),
    Error(String),
}

struct WorkerJs {
    tx: std::sync::mpsc::Sender<String>,
    events: std::sync::Arc<std::sync::Mutex<Vec<WorkerEvent>>>,
    stop: std::sync::Arc<std::sync::atomic::AtomicBool>,
    obj: Value,
}

struct WorkerHost;
impl JsHost for WorkerHost {
    fn select(&mut self, _s: &str) -> Vec<usize> { Vec::new() }
    fn get_attr(&self, _n: usize, _k: &str) -> Option<String> { None }
    fn set_attr(&mut self, _n: usize, _k: &str, _v: &str) {}
    fn get_text(&self, _n: usize) -> String { String::new() }
    fn set_text(&mut self, _n: usize, _t: &str) {}
    fn set_html(&mut self, _n: usize, _h: &str) {}
    fn style_set(&mut self, _n: usize, _p: &str, _v: &str) {}
    fn style_get(&self, _n: usize, _p: &str) -> String { String::new() }
    fn tag(&self, _n: usize) -> String { String::new() }
    fn log(&mut self, _msg: &str) {}
    fn fail(&mut self, _msg: &str) {}
}

thread_local! {
    static WORKER_OUT: RefCell<Option<std::sync::Arc<std::sync::Mutex<Vec<WorkerEvent>>>>> = RefCell::new(None);
    static WORKER_STOP: RefCell<Option<std::sync::Arc<std::sync::atomic::AtomicBool>>> = RefCell::new(None);
}

fn worker_value_string(v: &Value) -> String {
    match v {
        Value::Str(s) => (**s).clone(),
        Value::Num(n) => { if n.fract() == 0.0 { format!("{n:.0}") } else { n.to_string() } }
        Value::Bool(b) => b.to_string(),
        Value::Null => "null".to_string(),
        Value::Undef => "undefined".to_string(),
        other => other.to_js_string(),
    }
}

fn spawn_worker_thread(src: String, url: String) -> (std::sync::mpsc::Sender<String>, std::sync::Arc<std::sync::Mutex<Vec<WorkerEvent>>>, std::sync::Arc<std::sync::atomic::AtomicBool>) {
    let (tx, rx) = std::sync::mpsc::channel::<String>();
    let events: std::sync::Arc<std::sync::Mutex<Vec<WorkerEvent>>> = std::sync::Arc::new(std::sync::Mutex::new(Vec::new()));
    let events_bg = events.clone();
    let stop = std::sync::Arc::new(std::sync::atomic::AtomicBool::new(false));
    let stop_bg = stop.clone();
    let tx_ret = tx.clone();
    std::thread::spawn(move || {
        WORKER_OUT.with(|o| *o.borrow_mut() = Some(events_bg.clone()));
        WORKER_STOP.with(|s| *s.borrow_mut() = Some(stop_bg.clone()));
        let mut host = WorkerHost;
        let mut it = Interp::new(&mut host);
        it.state.base_url = Some(url);
        let post_fn = it.native("worker.global.postMessage", 1);
        it.state.globals.declare("postMessage", post_fn);
        let close_fn = it.native("worker.close", 0);
        it.state.globals.declare("close", close_fn);
        it.run_script(&src);
        for e in it.state.errors.clone() {
            if std::env::var("PRISM_WORKER_DEBUG").is_ok() { eprintln!("[worker] error: {e}"); }
            events_bg.lock().unwrap_or_else(|e| e.into_inner()).push(WorkerEvent::Error(e));
        }
        it.state.errors.clear();
        loop {
            if stop_bg.load(std::sync::atomic::Ordering::SeqCst) { break; }
            it.flush_due_timers(std::time::Instant::now(), 32);
            it.drain_microtasks();
            match rx.recv_timeout(std::time::Duration::from_millis(10)) {
                Ok(data) => {
                    let ev = it.make_obj_with(ObjKind::Plain, vec![
                        ("type", Value::str("message")),
                        ("data", Value::str(data)),
                    ]);
                    let mut handler = it.state.globals.get("onmessage");
                    if !matches!(handler, Some(Value::Func(_))) {
                        if let Some(Value::Obj(w)) = it.state.globals.get("window") {
                            if let Some(h) = w.borrow().props.get("onmessage").cloned() { handler = Some(h); }
                        }
                    }
                    if std::env::var("PRISM_WORKER_DEBUG").is_ok() { eprintln!("[worker] got msg handler={:?}", handler.as_ref().map(|h| matches!(h, Value::Func(_)))); }
                    if let Some(f @ Value::Func(_)) = handler {
                        if let Err(e) = it.call_value(f, vec![ev]) {
                            if std::env::var("PRISM_WORKER_DEBUG").is_ok() { eprintln!("[worker] call error: {e}"); }
                            events_bg.lock().unwrap_or_else(|e| e.into_inner()).push(WorkerEvent::Error(e));
                        }
                    }
                    it.drain_microtasks();
                }
                Err(std::sync::mpsc::RecvTimeoutError::Timeout) => {}
                Err(std::sync::mpsc::RecvTimeoutError::Disconnected) => break,
            }
        }
    });
    (tx_ret, events, stop)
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
    fn p7_cache_promise_chain_settles() {
        std::env::set_var("PRISM_SW_CACHE", std::env::temp_dir().join(format!("prism_js_sw_{}.bin", std::process::id())));
        let out = run("caches.open('t').then(function(c){ console.log('opened'); return c.put('k', new Response('BODY', {status: 200})).then(function(){ console.log('put'); return c.match('k'); }); }).then(function(r){ console.log('m:' + (r ? r.status : 'none')); return r.text(); }).then(function(t){ console.log('t:' + t); });");
        assert!(out.iter().any(|l| l == "t:BODY"), "{out:?}");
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
            let f_cap = grab(&it, "cap");
            let f_bub = grab(&it, "bub");
            let f_tgt = grab(&it, "tgt");
            it.listeners.push(Listener { node: 1, event: "click".into(), func: f_cap, capture: true });
            it.listeners.push(Listener { node: 1, event: "click".into(), func: f_bub, capture: false });
            it.listeners.push(Listener { node: 5, event: "click".into(), func: f_tgt, capture: false });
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
            let f_bub = grab(&it, "bub");
            let f_tgt = grab(&it, "tgt");
            it.listeners.push(Listener { node: 1, event: "click".into(), func: f_bub, capture: false });
            it.listeners.push(Listener { node: 5, event: "click".into(), func: f_tgt, capture: false });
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
    let mut cur = v.clone();
    for _ in 0..64 {
        let mut next: Option<Value> = None;
        if let Value::Obj(rc) = &cur {
            let b = rc.borrow();
            if matches!(b.props.get("__promise"), Some(Value::Bool(true))) {
                let val = b.props.get("__value").cloned().unwrap_or(Value::Undef);
                next = Some(if !matches!(val, Value::Undef) {
                    val
                } else {
                    // 还没落定（或回调返回的 Promise 尚未 settle）：沿 __follow 追下去
                    b.props.get("__follow").cloned().unwrap_or(Value::Undef)
                });
            }
        }
        match next {
            Some(n) if n != cur => cur = n,
            _ => break,
        }
    }
    cur
}

/// Promise 是否仍未落定（`__settled:false`，或链上跟着一个未落定的 Promise）
fn value_pending(v: &Value) -> bool {
    let mut cur = v.clone();
    for _ in 0..64 {
        let mut next: Option<Value> = None;
        if let Value::Obj(rc) = &cur {
            let b = rc.borrow();
            if matches!(b.props.get("__promise"), Some(Value::Bool(true))) {
                if matches!(b.props.get("__settled"), Some(Value::Bool(false))) {
                    return true;
                }
                let val = b.props.get("__value").cloned().unwrap_or(Value::Undef);
                if matches!(val, Value::Undef) {
                    if let Some(f) = b.props.get("__follow").cloned() {
                        if f != cur {
                            next = Some(f);
                        }
                    }
                } else if val != cur {
                    next = Some(val);
                }
            }
        }
        match next {
            Some(n) => cur = n,
            None => return false,
        }
    }
    false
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
             console.log(typeof [1,2,3].map);
             console.log(sq(4));",
        );
        assert_eq!(out, vec!["5", "function", "16"]);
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
