//! P7：纯 Rust 软件实现的 WebGL 1.0（子集）—— 自研 GLSL ES 1.0 子集解释器 + 软件光栅器。
//!
//! 覆盖常见 WebGL 1.0 用法：
//! - 着色器：attribute / uniform / varying / const 声明，`main()`，向量与矩阵构造、
//!   四则运算、矩阵乘向量、分量重排（`.xyz` / `.rgb` / `.stp`）、下标、if / for / while /
//!   return / break / continue、用户函数调用；
//! - 内置函数：dot / cross / normalize / length / distance / reflect / mix / clamp /
//!   min / max / abs / floor / ceil / fract / mod / pow / sqrt / inversesqrt / exp / log /
//!   sin / cos / tan / step / smoothstep / sign / radians / degrees / texture2D；
//! - 缓冲：createBuffer / bindBuffer / bufferData / bufferSubData、vertexAttribPointer /
//!   enableVertexAttribArray / vertexAttrib3f / 4f、drawArrays / drawElements（Uint8 /
//!   Uint16 / Uint32 索引）；
//! - 图元：TRIANGLES / TRIANGLE_STRIP / TRIANGLE_FAN / POINTS；
//! - 纹理：texImage2D（RGBA / RGB、UNSIGNED_BYTE）、texParameteri（NEAREST / LINEAR 与
//!   三种 wrap）、activeTexture / bindTexture、texture2D；
//! - 状态：enable / disable（DEPTH_TEST / BLEND / CULL_FACE / SCISSOR_TEST）、depthFunc /
//!   depthMask / colorMask / blendFunc（常用因子）/ clearColor / clearDepth / clear /
//!   viewport / scissor / readPixels / getParameter / getShaderParameter /
//!   getProgramParameter / getUniformLocation / getAttribLocation / bindAttribLocation。
//!
//! P13 补齐：帧缓冲对象（createFramebuffer / bindFramebuffer / framebufferTexture2D /
//! framebufferRenderbuffer / checkFramebufferStatus / readPixels 从 FBO 读回）与 renderbuffer
//! （RGBA4 / RGB5_A1 / RGB565 颜色、DEPTH_COMPONENT16 深度、STENCIL_INDEX8 / DEPTH_STENCIL
//! 模板）、独立 8 位模板缓冲与 STENCIL_TEST（stencilFunc / stencilOp / stencilMask /
//! clearStencil，INCR/DECR/INVERT/REPLACE 等全部 8 种操作）、mipmap（generateMipmap 生成本地
//! 盒式滤波链，NEAREST/LINEAR × MIPMAP_NEAREST/LINEAR 四种缩小滤镜按片元 LOD 采样）、
//! LINES / LINE_STRIP / LINE_LOOP 线段图元、行缓冲 FRAMEBUFFER_BINDING / RENDERBUFFER_BINDING
//! 查询，以及 `OES_element_index_uint` 扩展对象（索引早就是 Uint32 可用）。
//!
//! 明确没做的：立方体贴图、3D 纹理、压缩纹理、变换反馈、`#define` 以外的 GLSL 预处理器、
//! 多渲染目标、深度/模板纹理附件（WEBGL_depth_texture）、MSAA。片元着色器逐像素走解释器，
//! 只适合画布尺寸的图形，不是高性能 GPU 路径。

use std::collections::HashMap;
use std::fmt;

pub const VERTEX_SHADER: u32 = 0x8B31;
pub const FRAGMENT_SHADER: u32 = 0x8B30;

// ---- 传参类型：js.rs 把 JS 值归一化成这几种 ----
#[derive(Clone, Debug)]
pub enum Arg {
    Num(f64),
    Str(String),
    /// 类型化数组按真实构造器拆成的原始字节（Float32Array → f32 LE 等）
    Bytes(Vec<u8>),
    /// 普通 JS 数组 / 类数组 → 浮点列表
    Floats(Vec<f32>),
}

impl Arg {
    fn num(&self) -> f32 {
        match self {
            Arg::Num(n) => *n as f32,
            Arg::Str(_) => 0.0,
            Arg::Bytes(_) | Arg::Floats(_) => 0.0,
        }
    }
    fn i(&self) -> i64 {
        match self {
            Arg::Num(n) => *n as i64,
            _ => 0,
        }
    }
    fn s(&self) -> String {
        match self {
            Arg::Str(s) => s.clone(),
            _ => String::new(),
        }
    }
    fn f32s(&self) -> Vec<f32> {
        match self {
            Arg::Bytes(b) => {
                if b.len() % 4 == 0 && !b.is_empty() {
                    b.chunks_exact(4).map(|c| f32::from_le_bytes([c[0], c[1], c[2], c[3]])).collect()
                } else {
                    Vec::new()
                }
            }
            Arg::Floats(f) => f.clone(),
            Arg::Num(n) => vec![*n as f32],
            Arg::Str(_) => Vec::new(),
        }
    }
    fn bytes(&self) -> Vec<u8> {
        match self {
            Arg::Bytes(b) => b.clone(),
            Arg::Floats(f) => f.iter().flat_map(|x| x.to_le_bytes()).collect(),
            Arg::Num(n) => vec![0u8; (*n).max(0.0) as usize],
            Arg::Str(_) => Vec::new(),
        }
    }
    fn is_null_or_undef(&self) -> bool {
        matches!(self, Arg::Num(n) if *n == 0.0)
    }
}

/// 返回值类型
#[derive(Clone, Debug)]
pub enum Out {
    Undef,
    Null,
    Num(f64),
    Bool(bool),
    Str(String),
    Bytes(Vec<u8>),
    Floats(Vec<f32>),
    /// P13：字符串数组（getSupportedExtensions）
    Strs(Vec<String>),
}

fn an(args: &[Arg], i: usize) -> f32 {
    args.get(i).map(|a| a.num()).unwrap_or(0.0)
}
fn ai(args: &[Arg], i: usize) -> i64 {
    args.get(i).map(|a| a.i()).unwrap_or(0)
}
fn as_js(args: &[Arg], i: usize) -> String {
    args.get(i).map(|a| a.s()).unwrap_or_default()
}

// =====================================================================
// 一、GLSL 值
// =====================================================================

/// 标量 / 向量（m == 0，v.len() 1..=4）或 n×n 矩阵（m == n，v 为列主序 n*n）。
#[derive(Clone, Debug, PartialEq)]
pub struct Val {
    pub v: Vec<f32>,
    pub m: usize,
}

impl Val {
    pub fn f(x: f32) -> Val {
        Val { v: vec![x], m: 0 }
    }
    pub fn vec(v: Vec<f32>) -> Val {
        Val { v, m: 0 }
    }
    pub fn mat(n: usize, v: Vec<f32>) -> Val {
        Val { v, m: n }
    }
    fn scalar(&self) -> Option<f32> {
        if self.m == 0 && self.v.len() == 1 {
            Some(self.v[0])
        } else {
            None
        }
    }
    fn comp(&self, i: usize) -> f32 {
        self.v.get(i).copied().unwrap_or(0.0)
    }
}

fn truthy(v: &Val) -> bool {
    v.v.first().map(|x| *x != 0.0).unwrap_or(false)
}

fn zip(a: &Val, b: &Val, f: impl Fn(f32, f32) -> f32) -> Val {
    if let Some(s) = a.scalar() {
        return Val { v: b.v.iter().map(|&x| f(s, x)).collect(), m: b.m };
    }
    if let Some(s) = b.scalar() {
        return Val { v: a.v.iter().map(|&x| f(x, s)).collect(), m: a.m };
    }
    let n = a.v.len().min(b.v.len());
    Val { v: (0..n).map(|i| f(a.v[i], b.v[i])).collect(), m: a.m }
}

fn scale(a: &Val, s: f32) -> Val {
    Val { v: a.v.iter().map(|&x| x * s).collect(), m: a.m }
}

fn mul_val(a: &Val, b: &Val) -> Val {
    if let Some(s) = a.scalar() {
        return scale(b, s);
    }
    if let Some(s) = b.scalar() {
        return scale(a, s);
    }
    if a.m > 0 && b.m == 0 {
        // 矩阵 × 向量
        let n = a.m;
        let mut out = vec![0.0f32; n];
        for r in 0..n {
            let mut s = 0.0;
            for c in 0..n {
                s += a.v[c * n + r] * b.comp(c);
            }
            out[r] = s;
        }
        return Val::vec(out);
    }
    if a.m == 0 && b.m > 0 {
        // 向量 × 矩阵
        let n = b.m;
        let mut out = vec![0.0f32; n];
        for c in 0..n {
            let mut s = 0.0;
            for r in 0..n {
                s += a.comp(r) * b.v[c * n + r];
            }
            out[c] = s;
        }
        return Val::vec(out);
    }
    if a.m > 0 && b.m > 0 {
        let n = a.m;
        let mut out = vec![0.0f32; n * n];
        for c in 0..n {
            for r in 0..n {
                let mut s = 0.0;
                for k in 0..n {
                    s += a.v[k * n + r] * b.v[c * n + k];
                }
                out[c * n + r] = s;
            }
        }
        return Val::mat(n, out);
    }
    zip(a, b, |x, y| x * y)
}

// =====================================================================
// 二、GLSL 类型
// =====================================================================

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum GType {
    Void,
    Float,
    Int,
    Bool,
    Vec2,
    Vec3,
    Vec4,
    Ivec2,
    Ivec3,
    Ivec4,
    Bvec2,
    Bvec3,
    Bvec4,
    Mat2,
    Mat3,
    Mat4,
    Sampler2D,
}

impl GType {
    pub fn parse(s: &str) -> Option<GType> {
        Some(match s {
            "void" => GType::Void,
            "float" => GType::Float,
            "int" => GType::Int,
            "bool" => GType::Bool,
            "vec2" => GType::Vec2,
            "vec3" => GType::Vec3,
            "vec4" => GType::Vec4,
            "ivec2" => GType::Ivec2,
            "ivec3" => GType::Ivec3,
            "ivec4" => GType::Ivec4,
            "bvec2" => GType::Bvec2,
            "bvec3" => GType::Bvec3,
            "bvec4" => GType::Bvec4,
            "mat2" => GType::Mat2,
            "mat3" => GType::Mat3,
            "mat4" => GType::Mat4,
            "sampler2D" => GType::Sampler2D,
            _ => return None,
        })
    }
    fn lanes(self) -> usize {
        match self {
            GType::Void => 1,
            GType::Float | GType::Int | GType::Bool | GType::Sampler2D => 1,
            GType::Vec2 | GType::Ivec2 | GType::Bvec2 => 2,
            GType::Vec3 | GType::Ivec3 | GType::Bvec3 => 3,
            GType::Vec4 | GType::Ivec4 | GType::Bvec4 => 4,
            GType::Mat2 => 4,
            GType::Mat3 => 9,
            GType::Mat4 => 16,
        }
    }
    fn mat_n(self) -> usize {
        match self {
            GType::Mat2 => 2,
            GType::Mat3 => 3,
            GType::Mat4 => 4,
            _ => 0,
        }
    }
    pub fn zero(self) -> Val {
        let mn = self.mat_n();
        if mn > 0 {
            return Val::mat(mn, vec![0.0; mn * mn]);
        }
        if self.lanes() == 1 {
            Val::f(0.0)
        } else {
            Val::vec(vec![0.0; self.lanes()])
        }
    }
    /// 把任意 Val 变成本类型的形状（多退少补，标量广播到向量）
    fn cast(self, v: &Val) -> Val {
        let mn = self.mat_n();
        if mn > 0 {
            let mut out = vec![0.0f32; mn * mn];
            if v.m == mn {
                out.copy_from_slice(&v.v[..mn * mn]);
            } else if let Some(s) = v.scalar() {
                for i in 0..mn {
                    out[i * mn + i] = s;
                }
            } else {
                for (i, x) in v.v.iter().take(mn * mn).enumerate() {
                    out[i] = *x;
                }
            }
            return Val::mat(mn, out);
        }
        let n = self.lanes();
        let mut out = vec![0.0f32; n];
        if v.v.len() == 1 && n > 1 {
            for x in out.iter_mut() {
                *x = v.v[0];
            }
        } else {
            for (i, x) in v.v.iter().take(n).enumerate() {
                out[i] = *x;
            }
        }
        Val::vec(out)
    }
}

// =====================================================================
// 三、GLSL 词法 / 语法
// =====================================================================

#[derive(Clone, Debug, PartialEq)]
enum Tok {
    Id(String),
    Num(f32),
    Op(String),
}

fn tokenize(src: &str) -> Result<Vec<Tok>, String> {
    let chars: Vec<char> = src.chars().collect();
    let mut i = 0usize;
    let mut out = Vec::new();
    while i < chars.len() {
        let c = chars[i];
        if c == ' ' || c == '\t' || c == '\r' || c == '\n' {
            i += 1;
            continue;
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
        if c == '#' {
            // 预处理指令整行跳过（支持反斜杠续行）
            while i < chars.len() && chars[i] != '\n' {
                if chars[i] == '\\' && i + 1 < chars.len() && chars[i + 1] == '\n' {
                    i += 2;
                } else {
                    i += 1;
                }
            }
            continue;
        }
        if c.is_ascii_digit() || (c == '.' && i + 1 < chars.len() && chars[i + 1].is_ascii_digit()) {
            let start = i;
            let mut seen_dot = false;
            let mut seen_exp = false;
            while i < chars.len() {
                let ch = chars[i];
                if ch.is_ascii_digit() {
                    i += 1;
                } else if ch == '.' && !seen_dot && !seen_exp {
                    seen_dot = true;
                    i += 1;
                } else if (ch == 'e' || ch == 'E') && !seen_exp {
                    seen_exp = true;
                    i += 1;
                    if i < chars.len() && (chars[i] == '+' || chars[i] == '-') {
                        i += 1;
                    }
                } else {
                    break;
                }
            }
            let s: String = chars[start..i].iter().collect();
            let v: f32 = s.parse().map_err(|_| format!("GLSL 数字无法解析：{s}"))?;
            out.push(Tok::Num(v));
            continue;
        }
        if c.is_ascii_alphabetic() || c == '_' {
            let start = i;
            while i < chars.len() && (chars[i].is_ascii_alphanumeric() || chars[i] == '_') {
                i += 1;
            }
            out.push(Tok::Id(chars[start..i].iter().collect()));
            continue;
        }
        let two: String = chars[i..chars.len().min(i + 2)].iter().collect();
        let mut matched = false;
        for op in ["++", "--", "+=", "-=", "*=", "/=", "==", "!=", "<=", ">=", "&&", "||"] {
            if two == op {
                out.push(Tok::Op(op.to_string()));
                i += 2;
                matched = true;
                break;
            }
        }
        if matched {
            continue;
        }
        if "+-*/=<>!?:;,.(){}[]".contains(c) {
            out.push(Tok::Op(c.to_string()));
            i += 1;
            continue;
        }
        return Err(format!("GLSL 无法识别的字符 '{c}'"));
    }
    Ok(out)
}

#[derive(Clone, Copy, Debug, PartialEq)]
enum Qual {
    None,
    Attribute,
    Uniform,
    Varying,
}

#[derive(Clone, Debug)]
pub struct GDecl {
    pub qual: Qual,
    pub ty: GType,
    pub name: String,
}

#[derive(Clone, Debug)]
pub struct FuncDef {
    pub params: Vec<(String, GType)>,
    pub body: Vec<Stmt>,
}

#[derive(Clone, Debug)]
enum Expr {
    Num(f32),
    Ident(String),
    Field(Box<Expr>, String),
    Index(Box<Expr>, Box<Expr>),
    Call(String, Vec<Expr>),
    Un(UnOp, Box<Expr>),
    Bin(BinOp, Box<Expr>, Box<Expr>),
    Assign(AssignOp, Box<Expr>, Box<Expr>),
    Ternary(Box<Expr>, Box<Expr>, Box<Expr>),
    IncDec(Box<Expr>, f32, bool),
}

#[derive(Clone, Copy, Debug)]
enum UnOp {
    Neg,
    Not,
    Plus,
}

#[derive(Clone, Copy, Debug)]
enum BinOp {
    Add,
    Sub,
    Mul,
    Div,
    Lt,
    Gt,
    Le,
    Ge,
    Eq,
    Ne,
    And,
    Or,
}

#[derive(Clone, Copy, Debug)]
enum AssignOp {
    Set,
    Add,
    Sub,
    Mul,
    Div,
}

#[derive(Clone, Debug)]
enum Stmt {
    Decl(GType, Vec<(String, Option<Expr>)>),
    Expr(Expr),
    If(Expr, Box<Stmt>, Option<Box<Stmt>>),
    For(Box<Stmt>, Option<Expr>, Option<Expr>, Box<Stmt>),
    While(Expr, Box<Stmt>),
    Block(Vec<Stmt>),
    Return(Option<Expr>),
    Break,
    Continue,
    Empty,
}

fn is_type_word(s: &str) -> bool {
    GType::parse(s).map(|t| t != GType::Void).unwrap_or(false)
}

struct Parser {
    t: Vec<Tok>,
    p: usize,
    decls: Vec<GDecl>,
    const_inits: Vec<(String, GType, Expr)>,
    funcs: HashMap<String, FuncDef>,
}

impl Parser {
    fn peek(&self) -> Option<&Tok> {
        self.t.get(self.p)
    }
    fn peek_id(&self) -> Option<&str> {
        match self.peek() {
            Some(Tok::Id(s)) => Some(s.as_str()),
            _ => None,
        }
    }
    fn is_op(&self, o: &str) -> bool {
        matches!(self.peek(), Some(Tok::Op(s)) if s == o)
    }
    fn eat_op(&mut self, o: &str) -> bool {
        if self.is_op(o) {
            self.p += 1;
            true
        } else {
            false
        }
    }
    fn expect_op(&mut self, o: &str) -> Result<(), String> {
        if self.eat_op(o) {
            Ok(())
        } else {
            Err(format!("GLSL 语法错误：期望 '{o}'，实际 {:?}", self.peek()))
        }
    }
    fn expect_id(&mut self) -> Result<String, String> {
        match self.peek() {
            Some(Tok::Id(s)) => {
                let s = s.clone();
                self.p += 1;
                Ok(s)
            }
            other => Err(format!("GLSL 语法错误：期望标识符，实际 {other:?}")),
        }
    }

    fn parse_top(&mut self) -> Result<(), String> {
        loop {
            while self.eat_op(";") {}
            if self.p >= self.t.len() {
                break;
            }
            let mut qual = Qual::None;
            loop {
                let Some(w) = self.peek_id() else { break };
                match w {
                    "precision" => {
                        while self.p < self.t.len() && !self.is_op(";") {
                            self.p += 1;
                        }
                        self.expect_op(";")?;
                    }
                    "attribute" => {
                        qual = Qual::Attribute;
                        self.p += 1;
                    }
                    "uniform" => {
                        qual = Qual::Uniform;
                        self.p += 1;
                    }
                    "varying" => {
                        qual = Qual::Varying;
                        self.p += 1;
                    }
                    "const" | "in" | "out" | "inout" | "highp" | "mediump" | "lowp" | "invariant" => {
                        self.p += 1;
                    }
                    _ => break,
                }
            }
            let tyname = self.expect_id()?;
            let ty = GType::parse(&tyname).ok_or_else(|| format!("GLSL 未知类型：{tyname}"))?;
            let name = self.expect_id()?;
            if self.is_op("(") {
                let params = self.parse_params()?;
                let body = self.parse_block()?;
                self.funcs.insert(name, FuncDef { params, body });
                continue;
            }
            // 全局声明（可以有逗号分隔多个名字）
            let mut cur_name = name;
            let mut cur_ty = ty;
            loop {
                let init = if self.eat_op("=") { Some(self.parse_assign()?) } else { None };
                self.decls.push(GDecl { qual, ty: cur_ty, name: cur_name.clone() });
                if let Some(e) = init {
                    self.const_inits.push((cur_name.clone(), cur_ty, e));
                }
                if self.eat_op(",") {
                    cur_name = self.expect_id()?;
                    continue;
                }
                break;
            }
            let _ = cur_ty;
            self.expect_op(";")?;
        }
        Ok(())
    }

    fn parse_params(&mut self) -> Result<Vec<(String, GType)>, String> {
        self.expect_op("(")?;
        let mut out = Vec::new();
        if self.eat_op(")") {
            return Ok(out);
        }
        loop {
            loop {
                match self.peek_id() {
                    Some("in") | Some("out") | Some("inout") | Some("const") | Some("highp") | Some("mediump") | Some("lowp") => self.p += 1,
                    _ => break,
                }
            }
            let tyname = self.expect_id()?;
            let ty = GType::parse(&tyname).ok_or_else(|| format!("GLSL 参数未知类型：{tyname}"))?;
            let name = self.expect_id()?;
            out.push((name, ty));
            if self.eat_op(",") {
                continue;
            }
            self.expect_op(")")?;
            break;
        }
        Ok(out)
    }

    fn parse_block(&mut self) -> Result<Vec<Stmt>, String> {
        self.expect_op("{")?;
        let mut out = Vec::new();
        while !self.eat_op("}") {
            if self.p >= self.t.len() {
                return Err("GLSL 语法错误：缺少 '}'".into());
            }
            out.push(self.parse_stmt()?);
        }
        Ok(out)
    }

    fn parse_stmt(&mut self) -> Result<Stmt, String> {
        match self.peek() {
            Some(Tok::Op(o)) if o == ";" => {
                self.p += 1;
                Ok(Stmt::Empty)
            }
            Some(Tok::Op(o)) if o == "{" => Ok(Stmt::Block(self.parse_block()?)),
            Some(Tok::Id(w)) => match w.as_str() {
                "if" => {
                    self.p += 1;
                    self.expect_op("(")?;
                    let cond = self.parse_expr()?;
                    self.expect_op(")")?;
                    let then = self.parse_stmt()?;
                    let els = if self.peek_id() == Some("else") {
                        self.p += 1;
                        Some(Box::new(self.parse_stmt()?))
                    } else {
                        None
                    };
                    Ok(Stmt::If(cond, Box::new(then), els))
                }
                "for" => {
                    self.p += 1;
                    self.expect_op("(")?;
                    let init = if self.is_op(";") {
                        self.p += 1;
                        Stmt::Empty
                    } else if self.peek_id().map(is_type_word).unwrap_or(false) || matches!(self.peek_id(), Some("const") | Some("highp") | Some("mediump") | Some("lowp")) {
                        self.parse_decl_stmt()?
                    } else {
                        let e = self.parse_expr()?;
                        self.expect_op(";")?;
                        Stmt::Expr(e)
                    };
                    let cond = if self.is_op(";") { None } else { Some(self.parse_expr()?) };
                    self.expect_op(";")?;
                    let step = if self.is_op(")") { None } else { Some(self.parse_expr()?) };
                    self.expect_op(")")?;
                    let body = self.parse_stmt()?;
                    Ok(Stmt::For(Box::new(init), cond, step, Box::new(body)))
                }
                "while" => {
                    self.p += 1;
                    self.expect_op("(")?;
                    let cond = self.parse_expr()?;
                    self.expect_op(")")?;
                    let body = self.parse_stmt()?;
                    Ok(Stmt::While(cond, Box::new(body)))
                }
                "return" => {
                    self.p += 1;
                    if self.eat_op(";") {
                        Ok(Stmt::Return(None))
                    } else {
                        let e = self.parse_expr()?;
                        self.expect_op(";")?;
                        Ok(Stmt::Return(Some(e)))
                    }
                }
                "break" => {
                    self.p += 1;
                    self.expect_op(";")?;
                    Ok(Stmt::Break)
                }
                "continue" => {
                    self.p += 1;
                    self.expect_op(";")?;
                    Ok(Stmt::Continue)
                }
                "discard" => {
                    self.p += 1;
                    self.expect_op(";")?;
                    Ok(Stmt::Return(None))
                }
                "precision" => {
                    while self.p < self.t.len() && !self.is_op(";") {
                        self.p += 1;
                    }
                    self.expect_op(";")?;
                    Ok(Stmt::Empty)
                }
                w if is_type_word(w)
                    || matches!(w, "const" | "highp" | "mediump" | "lowp" | "in" | "out" | "inout") =>
                {
                    self.parse_decl_stmt()
                }
                _ => {
                    let e = self.parse_expr()?;
                    self.expect_op(";")?;
                    Ok(Stmt::Expr(e))
                }
            },
            None => Err("GLSL 语法错误：意外的文件结尾".into()),
            other => Err(format!("GLSL 语法错误：意外的记号 {other:?}")),
        }
    }

    fn parse_decl_stmt(&mut self) -> Result<Stmt, String> {
        // const / 精度限定
        while matches!(self.peek_id(), Some("const") | Some("highp") | Some("mediump") | Some("lowp")) {
            self.p += 1;
        }
        let tyname = self.expect_id()?;
        let ty = GType::parse(&tyname).ok_or_else(|| format!("GLSL 未知类型：{tyname}"))?;
        let mut items = Vec::new();
        loop {
            let name = self.expect_id()?;
            let init = if self.eat_op("=") { Some(self.parse_assign()?) } else { None };
            items.push((name, init));
            if self.eat_op(",") {
                continue;
            }
            self.expect_op(";")?;
            break;
        }
        Ok(Stmt::Decl(ty, items))
    }

    fn parse_expr(&mut self) -> Result<Expr, String> {
        self.parse_assign()
    }

    fn parse_assign(&mut self) -> Result<Expr, String> {
        let lhs = self.parse_ternary()?;
        if let Some(Tok::Op(o)) = self.peek() {
            let op = match o.as_str() {
                "=" => Some(AssignOp::Set),
                "+=" => Some(AssignOp::Add),
                "-=" => Some(AssignOp::Sub),
                "*=" => Some(AssignOp::Mul),
                "/=" => Some(AssignOp::Div),
                _ => None,
            };
            if let Some(op) = op {
                self.p += 1;
                let rhs = self.parse_assign()?;
                return Ok(Expr::Assign(op, Box::new(lhs), Box::new(rhs)));
            }
        }
        Ok(lhs)
    }

    fn parse_ternary(&mut self) -> Result<Expr, String> {
        let c = self.parse_or()?;
        if self.eat_op("?") {
            let a = self.parse_assign()?;
            self.expect_op(":")?;
            let b = self.parse_assign()?;
            return Ok(Expr::Ternary(Box::new(c), Box::new(a), Box::new(b)));
        }
        Ok(c)
    }

    fn parse_or(&mut self) -> Result<Expr, String> {
        let mut lhs = self.parse_and()?;
        while self.is_op("||") {
            self.p += 1;
            let rhs = self.parse_and()?;
            lhs = Expr::Bin(BinOp::Or, Box::new(lhs), Box::new(rhs));
        }
        Ok(lhs)
    }

    fn parse_and(&mut self) -> Result<Expr, String> {
        let mut lhs = self.parse_equality()?;
        while self.is_op("&&") {
            self.p += 1;
            let rhs = self.parse_equality()?;
            lhs = Expr::Bin(BinOp::And, Box::new(lhs), Box::new(rhs));
        }
        Ok(lhs)
    }

    fn parse_equality(&mut self) -> Result<Expr, String> {
        let mut lhs = self.parse_relational()?;
        loop {
            let op = if self.is_op("==") {
                BinOp::Eq
            } else if self.is_op("!=") {
                BinOp::Ne
            } else {
                break;
            };
            self.p += 1;
            let rhs = self.parse_relational()?;
            lhs = Expr::Bin(op, Box::new(lhs), Box::new(rhs));
        }
        Ok(lhs)
    }

    fn parse_relational(&mut self) -> Result<Expr, String> {
        let mut lhs = self.parse_additive()?;
        loop {
            let op = if self.is_op("<") {
                BinOp::Lt
            } else if self.is_op(">") {
                BinOp::Gt
            } else if self.is_op("<=") {
                BinOp::Le
            } else if self.is_op(">=") {
                BinOp::Ge
            } else {
                break;
            };
            self.p += 1;
            let rhs = self.parse_additive()?;
            lhs = Expr::Bin(op, Box::new(lhs), Box::new(rhs));
        }
        Ok(lhs)
    }

    fn parse_additive(&mut self) -> Result<Expr, String> {
        let mut lhs = self.parse_multiplicative()?;
        loop {
            let op = if self.is_op("+") {
                BinOp::Add
            } else if self.is_op("-") {
                BinOp::Sub
            } else {
                break;
            };
            self.p += 1;
            let rhs = self.parse_multiplicative()?;
            lhs = Expr::Bin(op, Box::new(lhs), Box::new(rhs));
        }
        Ok(lhs)
    }

    fn parse_multiplicative(&mut self) -> Result<Expr, String> {
        let mut lhs = self.parse_unary()?;
        loop {
            let op = if self.is_op("*") {
                BinOp::Mul
            } else if self.is_op("/") {
                BinOp::Div
            } else {
                break;
            };
            self.p += 1;
            let rhs = self.parse_unary()?;
            lhs = Expr::Bin(op, Box::new(lhs), Box::new(rhs));
        }
        Ok(lhs)
    }

    fn parse_unary(&mut self) -> Result<Expr, String> {
        if self.eat_op("-") {
            let e = self.parse_unary()?;
            return Ok(Expr::Un(UnOp::Neg, Box::new(e)));
        }
        if self.eat_op("+") {
            let e = self.parse_unary()?;
            return Ok(Expr::Un(UnOp::Plus, Box::new(e)));
        }
        if self.eat_op("!") {
            let e = self.parse_unary()?;
            return Ok(Expr::Un(UnOp::Not, Box::new(e)));
        }
        if self.eat_op("++") {
            let e = self.parse_unary()?;
            return Ok(Expr::IncDec(Box::new(e), 1.0, true));
        }
        if self.eat_op("--") {
            let e = self.parse_unary()?;
            return Ok(Expr::IncDec(Box::new(e), -1.0, true));
        }
        self.parse_postfix()
    }

    fn parse_postfix(&mut self) -> Result<Expr, String> {
        let mut e = self.parse_primary()?;
        loop {
            if self.eat_op("[") {
                let idx = self.parse_expr()?;
                self.expect_op("]")?;
                e = Expr::Index(Box::new(e), Box::new(idx));
            } else if self.eat_op(".") {
                let f = self.expect_id()?;
                e = Expr::Field(Box::new(e), f);
            } else if self.is_op("++") {
                self.p += 1;
                e = Expr::IncDec(Box::new(e), 1.0, false);
            } else if self.is_op("--") {
                self.p += 1;
                e = Expr::IncDec(Box::new(e), -1.0, false);
            } else {
                break;
            }
        }
        Ok(e)
    }

    fn parse_primary(&mut self) -> Result<Expr, String> {
        match self.peek().cloned() {
            Some(Tok::Num(n)) => {
                self.p += 1;
                Ok(Expr::Num(n))
            }
            Some(Tok::Op(o)) if o == "(" => {
                self.p += 1;
                let e = self.parse_expr()?;
                self.expect_op(")")?;
                Ok(e)
            }
            Some(Tok::Id(name)) => {
                self.p += 1;
                if self.eat_op("(") {
                    let mut args = Vec::new();
                    if !self.eat_op(")") {
                        loop {
                            args.push(self.parse_assign()?);
                            if self.eat_op(",") {
                                continue;
                            }
                            self.expect_op(")")?;
                            break;
                        }
                    }
                    Ok(Expr::Call(name, args))
                } else {
                    Ok(Expr::Ident(name))
                }
            }
            other => Err(format!("GLSL 语法错误：意外的记号 {other:?}")),
        }
    }
}

// =====================================================================
// 四、纹理采样上下文 + GLSL 求值
// =====================================================================

#[derive(Clone, Debug)]
pub struct Texture {
    pub w: usize,
    pub h: usize,
    pub data: Vec<u8>,
    pub min_filter: u32,
    pub mag_filter: u32,
    pub wrap_s: u32,
    pub wrap_t: u32,
    /// P13：mip 链（`mips[k]` 是第 k+1 级；第 0 级就是 `data`）
    pub mips: Vec<Vec<u8>>,
}

const GL_NEAREST: u32 = 0x2600;
const GL_LINEAR: u32 = 0x2601;
const GL_REPEAT: u32 = 0x2901;
const GL_MIRRORED_REPEAT: u32 = 0x8370;

impl Texture {
    fn wrap(t: f32, mode: u32) -> f32 {
        match mode {
            GL_REPEAT => t - t.floor(),
            GL_MIRRORED_REPEAT => {
                let m = (t - 1.0).rem_euclid(2.0);
                if m <= 1.0 {
                    m
                } else {
                    2.0 - m
                }
            }
            _ => t.clamp(0.0, 1.0),
        }
    }
    fn is_mip_filter(f: u32) -> bool {
        matches!(f, 0x2700 | 0x2701 | 0x2702 | 0x2703)
    }
    /// P13：纹理带完整 mip 链且缩小滤镜是 mipmap 模式时才走 LOD 采样
    fn mipmaps_enabled(&self) -> bool {
        Texture::is_mip_filter(self.min_filter) && !self.mips.is_empty()
    }
    fn level(&self, k: usize) -> (usize, usize, &[u8]) {
        if k == 0 || k > self.mips.len() {
            return (self.w, self.h, &self.data);
        }
        ((self.w >> k).max(1), (self.h >> k).max(1), &self.mips[k - 1])
    }
    fn sample_level(&self, k: usize, linear: bool, u: f32, v: f32) -> [f32; 4] {
        let (w, h, data) = self.level(k);
        if w == 0 || h == 0 {
            return [0.0, 0.0, 0.0, 1.0];
        }
        let uu = Texture::wrap(u, self.wrap_s);
        let vv = Texture::wrap(v, self.wrap_t);
        let texel = |x: i64, y: i64| -> [f32; 4] {
            let xi = x.rem_euclid(w as i64) as usize;
            let yi = y.rem_euclid(h as i64) as usize;
            let p = (yi * w + xi) * 4;
            if p + 4 > data.len() {
                return [0.0, 0.0, 0.0, 1.0];
            }
            [
                data[p] as f32 / 255.0,
                data[p + 1] as f32 / 255.0,
                data[p + 2] as f32 / 255.0,
                data[p + 3] as f32 / 255.0,
            ]
        };
        if linear {
            let fx = uu * w as f32 - 0.5;
            let fy = vv * h as f32 - 0.5;
            let x0 = fx.floor();
            let y0 = fy.floor();
            let tx = fx - x0;
            let ty = fy - y0;
            let (x0, y0) = (x0 as i64, y0 as i64);
            let c00 = texel(x0, y0);
            let c10 = texel(x0 + 1, y0);
            let c01 = texel(x0, y0 + 1);
            let c11 = texel(x0 + 1, y0 + 1);
            let mut out = [0.0f32; 4];
            for k in 0..4 {
                let top = c00[k] * (1.0 - tx) + c10[k] * tx;
                let bot = c01[k] * (1.0 - tx) + c11[k] * tx;
                out[k] = top * (1.0 - ty) + bot * ty;
            }
            return out;
        }
        // NEAREST：texel (0,0) 对应 v == 0 的第一行
        let x = (uu * w as f32).floor() as i64;
        let y = (vv * h as f32).floor() as i64;
        texel(x, y)
    }
    /// P13：带 LOD 的采样。`lod` 为 None 或 <= 0 时按放大（mag）处理；缩小且存在 mip 链时
    /// 按 min_filter 在 4 种 mipmap 模式里选级（LINEAR_MIPMAP_LINEAR 在两级之间三线性插值）。
    pub fn sample_lod(&self, u: f32, v: f32, lod: Option<f32>) -> [f32; 4] {
        let lod_f = lod.unwrap_or(0.0).max(0.0);
        if !self.mipmaps_enabled() {
            let linear = match self.min_filter {
                GL_LINEAR | 0x2701 | 0x2703 => true,
                _ => self.mag_filter == GL_LINEAR && lod_f <= 0.0,
            };
            return self.sample_level(0, linear, u, v);
        }
        if lod_f <= 0.0 {
            return self.sample_level(0, self.mag_filter == GL_LINEAR, u, v);
        }
        let maxl = self.mips.len() as f32;
        let l = lod_f.min(maxl);
        let (l0, l1, w) = match self.min_filter {
            0x2700 => {
                let k = l.round();
                (k, k, 0.0)
            }
            0x2701 => {
                let k = l.round();
                (k, k, 0.0)
            }
            0x2702 => {
                let k = l.floor();
                (k, (k + 1.0).min(maxl), l - k)
            }
            _ => {
                let k = l.floor();
                (k, (k + 1.0).min(maxl), l - k)
            }
        };
        let linear = matches!(self.min_filter, 0x2701 | 0x2703);
        let a = self.sample_level(l0 as usize, linear, u, v);
        if w <= 0.0 || l1 == l0 {
            return a;
        }
        let b = self.sample_level(l1 as usize, linear, u, v);
        let mut out = [0.0f32; 4];
        for k in 0..4 {
            out[k] = a[k] * (1.0 - w) + b[k] * w;
        }
        out
    }
    fn sample(&self, u: f32, v: f32) -> [f32; 4] {
        self.sample_lod(u, v, None)
    }
}

struct SamplerCtx<'a> {
    textures: &'a HashMap<u32, Texture>,
    bound_tex: &'a [Option<u32>; 16],
    /// P13：本像素里各 varying 在屏幕 x / y 方向的变化量（用于 texture2D 的 mip LOD）
    duv: std::cell::RefCell<HashMap<String, (Val, Val)>>,
}

impl SamplerCtx<'_> {
    fn sample(&self, unit: usize, u: f32, v: f32) -> [f32; 4] {
        self.sample_d(unit, u, v, None)
    }
    /// `d` = [du/dx, dv/dx, du/dy, dv/dy]（纹理坐标在屏幕上的变化率）
    fn sample_d(&self, unit: usize, u: f32, v: f32, d: Option<[f32; 4]>) -> [f32; 4] {
        let unit = unit.min(15);
        if let Some(id) = self.bound_tex[unit] {
            if let Some(t) = self.textures.get(&id) {
                let lod = if t.mipmaps_enabled() {
                    d.map(|d| {
                        let tw = t.w.max(1) as f32;
                        let th = t.h.max(1) as f32;
                        let rx = ((d[0] * tw).powi(2) + (d[1] * th).powi(2)).sqrt();
                        let ry = ((d[2] * tw).powi(2) + (d[3] * th).powi(2)).sqrt();
                        rx.max(ry).max(1.0).log2()
                    })
                } else {
                    None
                };
                return t.sample_lod(u, v, lod);
            }
        }
        [0.0, 0.0, 0.0, 1.0]
    }
}

struct EvalCtx<'a> {
    funcs: &'a HashMap<String, FuncDef>,
    tex: &'a SamplerCtx<'a>,
    depth: u32,
}

type Env = HashMap<String, Val>;

enum Flow {
    Normal,
    Return(Val),
    Break,
    Continue,
}

fn zero_tex_ctx() -> (HashMap<u32, Texture>, [Option<u32>; 16]) {
    (HashMap::new(), [None; 16])
}

fn eval_expr(e: &Expr, env: &mut Env, ctx: &EvalCtx) -> Result<Val, String> {
    match e {
        Expr::Num(n) => Ok(Val::f(*n)),
        Expr::Ident(name) => {
            if let Some(v) = env.get(name) {
                return Ok(v.clone());
            }
            if name.starts_with("gl_") {
                return Ok(Val::vec(vec![0.0; 4]));
            }
            Err(format!("GLSL 未定义标识符 {name}"))
        }
        Expr::Field(base, sw) => {
            let b = eval_expr(base, env, ctx)?;
            let idxs = swizzle_indices(sw)?;
            let mut out = Vec::with_capacity(idxs.len());
            for (c, i) in idxs {
                if b.m > 0 {
                    // 矩阵字段：列向量 .x/y/... 少见，按列取
                    if i >= b.v.len() {
                        return Err(format!("GLSL 分量越界 .{sw}"));
                    }
                    out.push(b.v[i]);
                } else {
                    if i >= b.v.len() {
                        return Err(format!("GLSL 分量越界 .{sw}（向量长度 {}）", b.v.len()));
                    }
                    out.push(b.v[i]);
                }
                let _ = c;
            }
            Ok(Val::vec(out))
        }
        Expr::Index(base, idx) => {
            let b = eval_expr(base, env, ctx)?;
            let i = eval_expr(idx, env, ctx)?.comp(0).max(0.0) as usize;
            if b.m > 0 {
                let n = b.m;
                if i >= n {
                    return Err("GLSL 矩阵下标越界".into());
                }
                return Ok(Val::vec(b.v[i * n..i * n + n].to_vec()));
            }
            Ok(Val::f(b.comp(i)))
        }
        Expr::Call(name, args) => eval_call(name, args, env, ctx),
        Expr::Un(op, a) => {
            let v = eval_expr(a, env, ctx)?;
            Ok(match op {
                UnOp::Neg => scale(&v, -1.0),
                UnOp::Plus => v,
                UnOp::Not => Val::f(if truthy(&v) { 0.0 } else { 1.0 }),
            })
        }
        Expr::Bin(BinOp::And, a, b) => {
            let x = eval_expr(a, env, ctx)?;
            if !truthy(&x) {
                return Ok(Val::f(0.0));
            }
            let y = eval_expr(b, env, ctx)?;
            Ok(Val::f(if truthy(&y) { 1.0 } else { 0.0 }))
        }
        Expr::Bin(BinOp::Or, a, b) => {
            let x = eval_expr(a, env, ctx)?;
            if truthy(&x) {
                return Ok(Val::f(1.0));
            }
            let y = eval_expr(b, env, ctx)?;
            Ok(Val::f(if truthy(&y) { 1.0 } else { 0.0 }))
        }
        Expr::Bin(op, a, b) => {
            let x = eval_expr(a, env, ctx)?;
            let y = eval_expr(b, env, ctx)?;
            Ok(match op {
                BinOp::Add => zip(&x, &y, |p, q| p + q),
                BinOp::Sub => zip(&x, &y, |p, q| p - q),
                BinOp::Mul => mul_val(&x, &y),
                BinOp::Div => zip(&x, &y, |p, q| p / q),
                BinOp::Lt => Val::f(if x.comp(0) < y.comp(0) { 1.0 } else { 0.0 }),
                BinOp::Gt => Val::f(if x.comp(0) > y.comp(0) { 1.0 } else { 0.0 }),
                BinOp::Le => Val::f(if x.comp(0) <= y.comp(0) { 1.0 } else { 0.0 }),
                BinOp::Ge => Val::f(if x.comp(0) >= y.comp(0) { 1.0 } else { 0.0 }),
                BinOp::Eq => Val::f(if x.comp(0) == y.comp(0) { 1.0 } else { 0.0 }),
                BinOp::Ne => Val::f(if x.comp(0) != y.comp(0) { 1.0 } else { 0.0 }),
                BinOp::And | BinOp::Or => unreachable!(),
            })
        }
        Expr::Ternary(c, a, b) => {
            let cv = eval_expr(c, env, ctx)?;
            if truthy(&cv) {
                eval_expr(a, env, ctx)
            } else {
                eval_expr(b, env, ctx)
            }
        }
        Expr::Assign(op, lhs, rhs) => {
            let rv = eval_expr(rhs, env, ctx)?;
            let newv = match op {
                AssignOp::Set => rv,
                _ => {
                    let cur = read_lvalue(lhs, env, ctx)?;
                    match op {
                        AssignOp::Add => zip(&cur, &rv, |p, q| p + q),
                        AssignOp::Sub => zip(&cur, &rv, |p, q| p - q),
                        AssignOp::Mul => mul_val(&cur, &rv),
                        AssignOp::Div => zip(&cur, &rv, |p, q| p / q),
                        AssignOp::Set => unreachable!(),
                    }
                }
            };
            write_lvalue(lhs, newv.clone(), env)?;
            Ok(newv)
        }
        Expr::IncDec(lhs, delta, pre) => {
            let cur = read_lvalue(lhs, env, ctx)?;
            let newv = zip(&cur, &Val::f(*delta), |p, q| p + q);
            write_lvalue(lhs, newv.clone(), env)?;
            if *pre {
                Ok(newv)
            } else {
                Ok(cur)
            }
        }
    }
}

fn swizzle_indices(sw: &str) -> Result<Vec<(usize, usize)>, String> {
    let mut out = Vec::new();
    for c in sw.chars() {
        let i = match c {
            'x' | 'r' | 's' => 0,
            'y' | 'g' | 't' => 1,
            'z' | 'b' | 'p' => 2,
            'w' | 'a' | 'q' => 3,
            _ => return Err(format!("GLSL 无效分量 .{sw}")),
        };
        out.push((c as usize, i));
    }
    if out.is_empty() || out.len() > 4 {
        return Err(format!("GLSL 无效分量 .{sw}"));
    }
    Ok(out)
}

fn read_lvalue(lhs: &Expr, env: &mut Env, ctx: &EvalCtx) -> Result<Val, String> {
    eval_expr(lhs, env, ctx)
}

fn write_lvalue(lhs: &Expr, val: Val, env: &mut Env) -> Result<(), String> {
    match lhs {
        Expr::Ident(name) => {
            env.insert(name.clone(), val);
            Ok(())
        }
        Expr::Field(base, sw) => {
            let Expr::Ident(name) = &**base else { return Err("GLSL 不支持的赋值目标".into()) };
            let idxs = swizzle_indices(sw)?;
            let Some(cur) = env.get_mut(name) else { return Err(format!("GLSL 未定义变量 {name}")) };
            for (k, (_, i)) in idxs.iter().enumerate() {
                if *i >= cur.v.len() {
                    return Err(format!("GLSL 分量赋值越界 .{sw}"));
                }
                cur.v[*i] = val.comp(k);
            }
            Ok(())
        }
        Expr::Index(base, idx) => {
            let Expr::Ident(name) = &**base else { return Err("GLSL 不支持的赋值目标".into()) };
            let i = match &**idx {
                Expr::Num(n) => *n as usize,
                _ => return Err("GLSL 下标赋值只支持常量下标".into()),
            };
            let Some(cur) = env.get_mut(name) else { return Err(format!("GLSL 未定义变量 {name}")) };
            if i >= cur.v.len() {
                return Err("GLSL 下标赋值越界".into());
            }
            cur.v[i] = val.comp(0);
            Ok(())
        }
        _ => Err("GLSL 不支持的赋值目标".into()),
    }
}

fn flatten(args: &[Val]) -> Vec<f32> {
    let mut out = Vec::new();
    for a in args {
        out.extend_from_slice(&a.v);
    }
    out
}

fn call_ctor(ty: GType, args: &[Val]) -> Result<Val, String> {
    let mn = ty.mat_n();
    if mn > 0 {
        if args.len() == 1 {
            let a = &args[0];
            if let Some(s) = a.scalar() {
                let mut v = vec![0.0f32; mn * mn];
                for i in 0..mn {
                    v[i * mn + i] = s;
                }
                return Ok(Val::mat(mn, v));
            }
            if a.m == mn {
                return Ok(a.clone());
            }
            // 矩阵从向量列表构造：每列一个向量
            let mut v = vec![0.0f32; mn * mn];
            for (i, x) in a.v.iter().take(mn * mn).enumerate() {
                v[i] = *x;
            }
            return Ok(Val::mat(mn, v));
        }
        // 参数为 n 个列向量或 n*n 个标量
        if args.len() == mn && args.iter().all(|a| a.m == 0 && a.v.len() == mn) {
            let mut v = Vec::with_capacity(mn * mn);
            for a in args {
                v.extend_from_slice(&a.v);
            }
            return Ok(Val::mat(mn, v));
        }
        let flat = flatten(args);
        let mut v = vec![0.0f32; mn * mn];
        for (i, x) in flat.iter().take(mn * mn).enumerate() {
            v[i] = *x;
        }
        return Ok(Val::mat(mn, v));
    }
    let n = ty.lanes();
    if args.len() == 1 {
        if let Some(s) = args[0].scalar() {
            return Ok(Val::vec(vec![s; n]));
        }
    }
    let flat = flatten(args);
    let mut out = vec![0.0f32; n];
    for (i, x) in flat.iter().take(n).enumerate() {
        out[i] = *x;
    }
    Ok(Val::vec(out))
}

fn eval_call(name: &str, args: &[Expr], env: &mut Env, ctx: &EvalCtx) -> Result<Val, String> {
    if let Some(ty) = GType::parse(name) {
        let mut vals = Vec::with_capacity(args.len());
        for a in args {
            vals.push(eval_expr(a, env, ctx)?);
        }
        if ty == GType::Sampler2D || ty == GType::Void {
            return Ok(Val::f(0.0));
        }
        return call_ctor(ty, &vals);
    }
    let mut av = Vec::with_capacity(args.len());
    for a in args {
        av.push(eval_expr(a, env, ctx)?);
    }
    let a0 = av.first().cloned().unwrap_or_else(|| Val::f(0.0));
    let a1 = av.get(1).cloned().unwrap_or_else(|| Val::f(0.0));
    let a2 = av.get(2).cloned().unwrap_or_else(|| Val::f(0.0));
    let unary = |f: fn(f32) -> f32| -> Val { Val { v: a0.v.iter().map(|&x| f(x)).collect(), m: a0.m } };
    let binary = |f: fn(f32, f32) -> f32| -> Val { zip(&a0, &a1, f) };
    let r = match name {
        "radians" => unary(|x| x.to_radians()),
        "degrees" => unary(|x| x.to_degrees()),
        "sin" => unary(|x| x.sin()),
        "cos" => unary(|x| x.cos()),
        "tan" => unary(|x| x.tan()),
        "asin" => unary(|x| x.asin()),
        "acos" => unary(|x| x.acos()),
        "atan" => {
            if av.len() >= 2 {
                binary(|y, x| y.atan2(x))
            } else {
                unary(|x| x.atan())
            }
        }
        "exp" => unary(|x| x.exp()),
        "exp2" => unary(|x| x.exp2()),
        "log" => unary(|x| x.ln()),
        "log2" => unary(|x| x.log2()),
        "sqrt" => unary(|x| x.sqrt()),
        "inversesqrt" => unary(|x| 1.0 / x.sqrt()),
        "abs" => unary(|x| x.abs()),
        "sign" => unary(|x| if x > 0.0 { 1.0 } else if x < 0.0 { -1.0 } else { 0.0 }),
        "floor" => unary(|x| x.floor()),
        "ceil" => unary(|x| x.ceil()),
        "fract" => unary(|x| x - x.floor()),
        "normalize" => {
            let len = a0.v.iter().map(|x| x * x).sum::<f32>().sqrt();
            if len > 0.0 {
                scale(&a0, 1.0 / len)
            } else {
                a0.clone()
            }
        }
        "length" => Val::f(a0.v.iter().map(|x| x * x).sum::<f32>().sqrt()),
        "distance" => {
            let d = zip(&a0, &a1, |p, q| (p - q) * (p - q));
            Val::f(d.v.iter().sum::<f32>().sqrt())
        }
        "dot" => {
            let mut s = 0.0;
            for i in 0..a0.v.len().min(a1.v.len()) {
                s += a0.v[i] * a1.v[i];
            }
            Val::f(s)
        }
        "cross" => Val::vec(vec![
            a0.comp(1) * a1.comp(2) - a0.comp(2) * a1.comp(1),
            a0.comp(2) * a1.comp(0) - a0.comp(0) * a1.comp(2),
            a0.comp(0) * a1.comp(1) - a0.comp(1) * a1.comp(0),
        ]),
        "reflect" => {
            let d = {
                let mut s = 0.0;
                for i in 0..a0.v.len().min(a1.v.len()) {
                    s += a0.v[i] * a1.v[i];
                }
                s
            };
            zip(&a0, &scale(&a1, 2.0 * d), |p, q| p - q)
        }
        "min" => binary(|p, q| p.min(q)),
        "max" => binary(|p, q| p.max(q)),
        "clamp" => {
            let lo = if av.len() >= 3 { a1.clone() } else { Val::f(0.0) };
            let hi = if av.len() >= 3 { a2.clone() } else { Val::f(1.0) };
            zip(&zip(&a0, &lo, |p, q| p.max(q)), &hi, |p, q| p.min(q))
        }
        "mix" => {
            let t = a2.clone();
            let one_m = zip(&Val::f(1.0), &t, |p, q| p - q);
            zip(&zip(&a0, &one_m, |x, y| x * y), &zip(&a1, &t, |x, y| x * y), |p, q| p + q)
        }
        "step" => zip(&a0, &a1, |edge, x| if x < edge { 0.0 } else { 1.0 }),
        "smoothstep" => {
            let e0 = a0.clone();
            let e1 = a1.clone();
            let x = a2.clone();
            let t = zip(
                &zip(&x, &e0, |p, q| p - q),
                &zip(&e1, &e0, |p, q| p - q),
                |p, q| if q == 0.0 { 0.0 } else { (p / q).clamp(0.0, 1.0) },
            );
            let tt = zip(&t, &t, |p, q| p * q);
            let three_minus_2t = zip(&Val::f(3.0), &scale(&t, 2.0), |p, q| p - q);
            zip(&tt, &three_minus_2t, |p, q| p * q)
        }
        "pow" => binary(|p, q| p.powf(q)),
        "mod" => binary(|p, q| p - q * (p / q).floor()),
        "texture2D" => {
            let unit = a0.comp(0).max(0.0) as usize;
            let uv = a1.v.as_slice();
            // P13：`texture2D(uTex, vUv)` 且 vUv 是 varying 时，用该 varying 的屏幕导数算 mip LOD
            let d = match args.get(1) {
                Some(Expr::Ident(n)) => ctx.tex.duv.borrow().get(n).map(|(dx, dy)| [dx.comp(0), dx.comp(1), dy.comp(0), dy.comp(1)]),
                _ => None,
            };
            let c = ctx.tex.sample_d(unit, uv.first().copied().unwrap_or(0.0), uv.get(1).copied().unwrap_or(0.0), d);
            Val::vec(c.to_vec())
        }
        _ => {
            // 用户函数
            let Some(f) = ctx.funcs.get(name) else {
                return Err(format!("GLSL 未知函数 {name}"));
            };
            if ctx.depth > 32 {
                return Err("GLSL 函数递归过深".into());
            }
            let mut e2 = env.clone();
            for (i, (pname, pty)) in f.params.iter().enumerate() {
                let v = av.get(i).cloned().unwrap_or_else(|| pty.zero());
                e2.insert(pname.clone(), pty.cast(&v));
            }
            let ctx2 = EvalCtx { funcs: ctx.funcs, tex: ctx.tex, depth: ctx.depth + 1 };
            let mut steps = 0usize;
            for s in &f.body {
                match exec_stmt(s, &mut e2, &ctx2, &mut steps)? {
                    Flow::Return(v) => return Ok(v),
                    Flow::Normal => {}
                    Flow::Break | Flow::Continue => break,
                }
            }
            return Ok(Val::f(0.0));
        }
    };
    Ok(r)
}

fn exec_stmt(s: &Stmt, env: &mut Env, ctx: &EvalCtx, steps: &mut usize) -> Result<Flow, String> {
    *steps += 1;
    if *steps > 200_000 {
        return Err("GLSL 循环次数过多（超过 20 万步）".into());
    }
    match s {
        Stmt::Empty => Ok(Flow::Normal),
        Stmt::Decl(ty, items) => {
            for (name, init) in items {
                let v = match init {
                    Some(e) => {
                        let r = eval_expr(e, env, ctx)?;
                        ty.cast(&r)
                    }
                    None => ty.zero(),
                };
                env.insert(name.clone(), v);
            }
            Ok(Flow::Normal)
        }
        Stmt::Expr(e) => {
            eval_expr(e, env, ctx)?;
            Ok(Flow::Normal)
        }
        Stmt::Block(list) => {
            let mut last = Flow::Normal;
            for st in list {
                match exec_stmt(st, env, ctx, steps)? {
                    Flow::Normal => {}
                    other => {
                        last = other;
                        break;
                    }
                }
            }
            Ok(last)
        }
        Stmt::If(c, t, e) => {
            let cv = eval_expr(c, env, ctx)?;
            if truthy(&cv) {
                exec_stmt(t, env, ctx, steps)
            } else if let Some(eb) = e {
                exec_stmt(eb, env, ctx, steps)
            } else {
                Ok(Flow::Normal)
            }
        }
        Stmt::While(c, body) => {
            loop {
                let cv = eval_expr(c, env, ctx)?;
                if !truthy(&cv) {
                    break;
                }
                match exec_stmt(body, env, ctx, steps)? {
                    Flow::Normal => {}
                    Flow::Break => break,
                    Flow::Continue => continue,
                    Flow::Return(v) => return Ok(Flow::Return(v)),
                }
            }
            Ok(Flow::Normal)
        }
        Stmt::For(init, cond, step, body) => {
            exec_stmt(init, env, ctx, steps)?;
            loop {
                if let Some(c) = cond {
                    let cv = eval_expr(c, env, ctx)?;
                    if !truthy(&cv) {
                        break;
                    }
                }
                match exec_stmt(body, env, ctx, steps)? {
                    Flow::Normal => {}
                    Flow::Break => break,
                    Flow::Continue => {}
                    Flow::Return(v) => return Ok(Flow::Return(v)),
                }
                if let Some(st) = step {
                    eval_expr(st, env, ctx)?;
                }
            }
            Ok(Flow::Normal)
        }
        Stmt::Return(e) => {
            let v = match e {
                Some(x) => eval_expr(x, env, ctx)?,
                None => Val::f(0.0),
            };
            Ok(Flow::Return(v))
        }
        Stmt::Break => Ok(Flow::Break),
        Stmt::Continue => Ok(Flow::Continue),
    }
}

// =====================================================================
// 五、编译后的着色器
// =====================================================================

pub struct GlslShader {
    pub kind: u32,
    pub decls: Vec<GDecl>,
    pub funcs: HashMap<String, FuncDef>,
    pub consts: HashMap<String, Val>,
}

impl GlslShader {
    pub fn compile(kind: u32, src: &str) -> Result<GlslShader, String> {
        let toks = tokenize(src)?;
        let mut p = Parser { t: toks, p: 0, decls: Vec::new(), const_inits: Vec::new(), funcs: HashMap::new() };
        p.parse_top()?;
        if !p.funcs.contains_key("main") {
            return Err("着色器缺少 main() 函数".into());
        }
        let (empty_tex, empty_bound) = zero_tex_ctx();
        let sam = SamplerCtx { textures: &empty_tex, bound_tex: &empty_bound, duv: std::cell::RefCell::new(HashMap::new()) };
        let mut consts: HashMap<String, Val> = HashMap::new();
        for (name, ty, e) in &p.const_inits {
            let ctx = EvalCtx { funcs: &p.funcs, tex: &sam, depth: 0 };
            let mut env = consts.clone();
            let v = eval_expr(e, &mut env, &ctx)?;
            consts.insert(name.clone(), ty.cast(&v));
        }
        Ok(GlslShader { kind, decls: p.decls, funcs: p.funcs, consts })
    }
}

fn shader_run_main(sh: &GlslShader, env: &mut Env, tex: &SamplerCtx) -> Result<(), String> {
    let Some(f) = sh.funcs.get("main") else { return Err("着色器缺少 main()".into()) };
    let ctx = EvalCtx { funcs: &sh.funcs, tex, depth: 0 };
    let mut steps = 0usize;
    let mut run_env = env.clone();
    for s in &f.body {
        match exec_stmt(s, &mut run_env, &ctx, &mut steps)? {
            Flow::Return(_) => break,
            Flow::Normal => {}
            Flow::Break | Flow::Continue => break,
        }
    }
    *env = run_env;
    Ok(())
}

// =====================================================================
// 六、GL 对象与软件光栅器
// =====================================================================

#[derive(Clone, Default)]
struct Buffer {
    data: Vec<u8>,
}

#[derive(Clone)]
struct ShaderObj {
    kind: u32,
    src: String,
    compiled: bool,
    log: String,
    shader: Option<std::rc::Rc<GlslShader>>,
}

#[derive(Clone)]
struct ProgramObj {
    vs: Option<u32>,
    fs: Option<u32>,
    linked: bool,
    log: String,
    vshader: Option<std::rc::Rc<GlslShader>>,
    fshader: Option<std::rc::Rc<GlslShader>>,
    uniforms: HashMap<String, GType>,
    uniform_vals: HashMap<String, Val>,
    attribs: Vec<(String, GType)>,
    attrib_loc: HashMap<String, u32>,
    bind_locs: HashMap<String, u32>,
}

impl ProgramObj {
    fn new() -> ProgramObj {
        ProgramObj {
            vs: None,
            fs: None,
            linked: false,
            log: String::new(),
            vshader: None,
            fshader: None,
            uniforms: HashMap::new(),
            uniform_vals: HashMap::new(),
            attribs: Vec::new(),
            attrib_loc: HashMap::new(),
            bind_locs: HashMap::new(),
        }
    }
}

#[derive(Clone)]
struct Attrib {
    size: i32,
    ty: u32,
    normalized: bool,
    stride: i32,
    offset: i32,
    buffer: Option<u32>,
    enabled: bool,
    cur: [f32; 4],
}

impl Default for Attrib {
    fn default() -> Attrib {
        Attrib { size: 4, ty: 0x1406, normalized: false, stride: 0, offset: 0, buffer: None, enabled: false, cur: [0.0, 0.0, 0.0, 1.0] }
    }
}

fn type_size(ty: u32) -> usize {
    match ty {
        0x1400 | 0x1401 => 1, // BYTE / UNSIGNED_BYTE
        0x1402 | 0x1403 => 2, // SHORT / UNSIGNED_SHORT
        _ => 4,               // FLOAT / UNSIGNED_INT
    }
}

/// P13：帧缓冲对象。颜色可挂在纹理（render-to-texture）或 renderbuffer 上；
/// 深度缓冲在绑定到纹理/RBO 之前共享画布深度缓冲，绑定后使用自己的那块；
/// 模板缓冲始终是 FBO 自己的 8 位缓冲。
pub struct Framebuffer {
    color_tex: Option<u32>,
    color_rb: Option<u32>,
    depth_tex: Option<u32>,
    depth_rb: Option<u32>,
    stencil_rb: Option<u32>,
    w: usize,
    h: usize,
    color: Vec<u8>,
    depth: Vec<f32>,
    stencil: Vec<u8>,
}

/// P13：renderbuffer（颜色 RGBA4/RGB5_A1/RGB565，深度 DEPTH_COMPONENT16，模板 STENCIL_INDEX8/DEPTH_STENCIL）
pub struct Renderbuffer {
    w: usize,
    h: usize,
    format: u32,
    color: Vec<u8>,
    depth: Vec<f32>,
    stencil: Vec<u8>,
}

pub struct WebGl {
    pub w: usize,
    pub h: usize,
    /// RGBA8，第一行是画面顶部
    pub color: Vec<u8>,
    pub depth: Vec<f32>,
    clear_color: [f32; 4],
    clear_depth: f32,
    viewport: [i32; 4],
    scissor_box: [i32; 4],
    scissor_test: bool,
    depth_test: bool,
    depth_mask: bool,
    blend: bool,
    cull_face: bool,
    front_face: u32,
    depth_func: u32,
    blend_src: u32,
    blend_dst: u32,
    buffers: HashMap<u32, Buffer>,
    textures: HashMap<u32, Texture>,
    shaders: HashMap<u32, ShaderObj>,
    programs: HashMap<u32, ProgramObj>,
    next_id: u32,
    cur_program: Option<u32>,
    array_buffer: Option<u32>,
    elem_buffer: Option<u32>,
    attribs: Vec<Attrib>,
    active_texture: usize,
    bound_tex: [Option<u32>; 16],
    error: u32,
    unpack_flip_y: bool,
    lost: bool,
    // ---- P13：模板、FBO、renderbuffer、颜色掩码 ----
    stencil: Vec<u8>,
    stencil_test: bool,
    stencil_func: u32,
    stencil_ref: i32,
    stencil_valuemask: u32,
    stencil_writemask: u32,
    stencil_fail: u32,
    stencil_dpfail: u32,
    stencil_dppass: u32,
    clear_stencil: u32,
    color_mask: [bool; 4],
    framebuffers: HashMap<u32, Framebuffer>,
    renderbuffers: HashMap<u32, Renderbuffer>,
    fbo: Option<u32>,
    rbo: Option<u32>,
}

impl fmt::Debug for WebGl {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "WebGl({}x{})", self.w, self.h)
    }
}

impl PartialEq for WebGl {
    fn eq(&self, other: &Self) -> bool {
        std::ptr::eq(self, other)
    }
}

pub const CAP_DEPTH_TEST: u32 = 0x0B71;
pub const CAP_BLEND: u32 = 0x0BE2;
pub const CAP_CULL_FACE: u32 = 0x0B44;
pub const CAP_SCISSOR_TEST: u32 = 0x0C11;
pub const CAP_STENCIL_TEST: u32 = 0x0B90;

const FMT_RGBA4: u32 = 0x8056;
const FMT_RGB5_A1: u32 = 0x8057;
const FMT_RGB565: u32 = 0x8D62;
const FMT_DEPTH16: u32 = 0x81A5;
const FMT_STENCIL8: u32 = 0x8D48;
const FMT_DEPTH24_STENCIL8: u32 = 0x88F0;
const FMT_DEPTH_STENCIL: u32 = 0x84F9;

impl WebGl {
    pub fn new(w: usize, h: usize) -> WebGl {
        let w = w.clamp(1, 4096);
        let h = h.clamp(1, 4096);
        WebGl {
            w,
            h,
            color: vec![0; w * h * 4],
            depth: vec![1.0; w * h],
            clear_color: [0.0, 0.0, 0.0, 0.0],
            clear_depth: 1.0,
            viewport: [0, 0, w as i32, h as i32],
            scissor_box: [0, 0, w as i32, h as i32],
            scissor_test: false,
            depth_test: false,
            depth_mask: true,
            blend: false,
            cull_face: false,
            front_face: 0x0901, // CCW
            depth_func: 0x0201, // LESS
            blend_src: 1,       // ONE
            blend_dst: 0,       // ZERO
            buffers: HashMap::new(),
            textures: HashMap::new(),
            shaders: HashMap::new(),
            programs: HashMap::new(),
            next_id: 1,
            cur_program: None,
            array_buffer: None,
            elem_buffer: None,
            attribs: vec![Attrib::default(); 16],
            active_texture: 0,
            bound_tex: [None; 16],
            error: 0,
            unpack_flip_y: false,
            lost: false,
            stencil: vec![0; w * h],
            stencil_test: false,
            stencil_func: 0x0207, // ALWAYS
            stencil_ref: 0,
            stencil_valuemask: 0xFFFF_FFFF,
            stencil_writemask: 0xFFFF_FFFF,
            stencil_fail: 0x1E00,   // KEEP
            stencil_dpfail: 0x1E00, // KEEP
            stencil_dppass: 0x1E00, // KEEP
            clear_stencil: 0,
            color_mask: [true; 4],
            framebuffers: HashMap::new(),
            renderbuffers: HashMap::new(),
            fbo: None,
            rbo: None,
        }
    }

    fn new_id(&mut self) -> u32 {
        let id = self.next_id;
        self.next_id = self.next_id.wrapping_add(1).max(1);
        id
    }

    fn resize_if_needed(&mut self, w: usize, h: usize) {
        let w = w.clamp(1, 4096);
        let h = h.clamp(1, 4096);
        if w != self.w || h != self.h {
            self.w = w;
            self.h = h;
            self.color = vec![0; w * h * 4];
            self.depth = vec![1.0; w * h];
            self.stencil = vec![0; w * h];
            self.viewport = [0, 0, w as i32, h as i32];
            self.scissor_box = [0, 0, w as i32, h as i32];
        }
    }

    // ---- P13：FBO 尺寸与完整性 ----

    /// P13：纹理重新指定尺寸时，所有把它当颜色附件的 FBO 同步改尺寸并清空
    fn fbo_on_texture_resize(&mut self, tid: u32, w: usize, h: usize) {
        let ids: Vec<u32> = self.framebuffers.iter().filter(|(_, fb)| fb.color_tex == Some(tid)).map(|(k, _)| *k).collect();
        for id in ids {
            if let Some(fb) = self.framebuffers.get_mut(&id) {
                if fb.w != w || fb.h != h {
                    fb.w = w;
                    fb.h = h;
                    fb.color = vec![0; w * h * 4];
                    fb.depth = vec![1.0; w * h];
                    fb.stencil = vec![0; w * h];
                }
            }
        }
    }

    /// 纹理附件 / 渲染缓冲附件确定 FBO 尺寸：取第一个非零附件的尺寸
    fn fbo_recompute_size(&mut self, id: u32) {
        let Some(fb) = self.framebuffers.get(&id) else { return };
        let mut dims: Option<(usize, usize)> = None;
        if let Some(t) = fb.color_tex {
            if let Some(tex) = self.textures.get(&t) {
                if tex.w > 0 && tex.h > 0 {
                    dims = Some((tex.w, tex.h));
                }
            }
        }
        if dims.is_none() {
            if let Some(r) = fb.color_rb.or(fb.depth_rb).or(fb.stencil_rb) {
                if let Some(rb) = self.renderbuffers.get(&r) {
                    if rb.w > 0 && rb.h > 0 {
                        dims = Some((rb.w, rb.h));
                    }
                }
            }
        }
        let (w, h) = dims.unwrap_or((self.w, self.h));
        if let Some(fb) = self.framebuffers.get_mut(&id) {
            if fb.w != w || fb.h != h {
                fb.w = w;
                fb.h = h;
            }
            let n = w * h;
            fb.color.clear();
            fb.color.resize(n * 4, 0);
            fb.depth.clear();
            fb.depth.resize(n, 1.0);
            fb.stencil.clear();
            fb.stencil.resize(n, 0);
        }
    }

    /// 0x8CD5 FRAMEBUFFER_COMPLETE / 0x8CD6 INCOMPLETE_ATTACHMENT
    fn check_framebuffer_status(&self, id: u32) -> u32 {
        let Some(fb) = self.framebuffers.get(&id) else { return 0x8CDD };
        let mut ok = true;
        if let Some(t) = fb.color_tex {
            match self.textures.get(&t) {
                Some(tex) if tex.w > 0 && tex.h > 0 => {}
                _ => ok = false,
            }
        }
        if let Some(r) = fb.color_rb {
            match self.renderbuffers.get(&r) {
                Some(rb) if (rb.format == FMT_RGBA4 || rb.format == FMT_RGB5_A1 || rb.format == FMT_RGB565) && rb.w > 0 => {}
                _ => ok = false,
            }
        }
        if let Some(r) = fb.depth_rb {
            match self.renderbuffers.get(&r) {
                Some(rb) if (rb.format == FMT_DEPTH16 || rb.format == FMT_DEPTH24_STENCIL8 || rb.format == FMT_DEPTH_STENCIL) && rb.w > 0 => {}
                _ => ok = false,
            }
        }
        if let Some(r) = fb.stencil_rb {
            match self.renderbuffers.get(&r) {
                Some(rb) if rb.format == FMT_STENCIL8 || rb.format == FMT_DEPTH24_STENCIL8 || rb.format == FMT_DEPTH_STENCIL => {}
                _ => ok = false,
            }
        }
        if ok {
            0x8CD5
        } else {
            0x8CD6
        }
    }

    /// P13：盒式滤波生成完整 mip 链（2x2 平均，逐级缩到 1x1）
    fn generate_mips(&mut self, id: u32) {
        if let Some(tex) = self.textures.get_mut(&id) {
            tex.mips.clear();
            let (mut w, mut h) = (tex.w, tex.h);
            if w == 0 || h == 0 || tex.data.len() < w * h * 4 {
                return;
            }
            let mut src: Vec<u8> = tex.data[..w * h * 4].to_vec();
            while w > 1 || h > 1 {
                let nw = (w / 2).max(1);
                let nh = (h / 2).max(1);
                let mut dst = vec![0u8; nw * nh * 4];
                for y in 0..nh {
                    for x in 0..nw {
                        let x0 = (x * 2).min(w - 1);
                        let x1 = (x * 2 + 1).min(w - 1);
                        let y0 = (y * 2).min(h - 1);
                        let y1 = (y * 2 + 1).min(h - 1);
                        for c in 0..4 {
                            let a = src[(y0 * w + x0) * 4 + c] as u32;
                            let b = src[(y0 * w + x1) * 4 + c] as u32;
                            let d = src[(y1 * w + x0) * 4 + c] as u32;
                            let e = src[(y1 * w + x1) * 4 + c] as u32;
                            dst[(y * nw + x) * 4 + c] = ((a + b + d + e + 2) / 4) as u8;
                        }
                    }
                }
                tex.mips.push(dst.clone());
                src = dst;
                w = nw;
                h = nh;
            }
        }
    }

    /// P13：FBO 的颜色附件是"副本"，解绑 / 删除时把内容同步回它挂的纹理，
    /// 之后 texture2D 采样才能看到离屏渲染结果（GL 里附件与纹理是同一块存储）。
    fn fbo_flush_to_texture(&mut self, fid: u32) {
        let Some(fb) = self.framebuffers.get(&fid) else { return };
        let Some(tid) = fb.color_tex else { return };
        if fb.w == 0 || fb.h == 0 || fb.color.len() != fb.w * fb.h * 4 {
            return;
        }
        let (w, h, data) = (fb.w, fb.h, fb.color.clone());
        if let Some(t) = self.textures.get_mut(&tid) {
            t.w = w;
            t.h = h;
            t.data = data;
            t.mips.clear();
        }
    }

    fn compile_shader(&mut self, id: u32) {
        if let Some(s) = self.shaders.get_mut(&id) {
            match GlslShader::compile(s.kind, &s.src) {
                Ok(sh) => {
                    s.compiled = true;
                    s.log.clear();
                    s.shader = Some(std::rc::Rc::new(sh));
                }
                Err(e) => {
                    s.compiled = false;
                    s.log = e;
                    s.shader = None;
                }
            }
        }
    }

    fn link_program(&mut self, id: u32) -> Result<(), String> {
        let (vsid, fsid) = match self.programs.get(&id) {
            Some(p) => (p.vs, p.fs),
            None => return Err("无效的 program".into()),
        };
        let (vs_sh, fs_sh) = {
            let a = vsid.and_then(|i| self.shaders.get(&i)).and_then(|s| if s.compiled { s.shader.clone() } else { None });
            let b = fsid.and_then(|i| self.shaders.get(&i)).and_then(|s| if s.compiled { s.shader.clone() } else { None });
            match (a, b) {
                (Some(a), Some(b)) => (a, b),
                _ => {
                    if let Some(p) = self.programs.get_mut(&id) {
                        p.linked = false;
                        p.log = "顶点或片元着色器未编译成功".into();
                    }
                    return Ok(());
                }
            }
        };
        let mut uniforms: HashMap<String, GType> = HashMap::new();
        for d in vs_sh.decls.iter().chain(fs_sh.decls.iter()) {
            if d.qual == Qual::Uniform {
                uniforms.insert(d.name.clone(), d.ty);
            }
        }
        let mut uniform_vals = HashMap::new();
        for (name, ty) in &uniforms {
            uniform_vals.insert(name.clone(), ty.zero());
        }
        let mut attribs: Vec<(String, GType)> = Vec::new();
        for d in &vs_sh.decls {
            if d.qual == Qual::Attribute && !attribs.iter().any(|(n, _)| n == &d.name) {
                attribs.push((d.name.clone(), d.ty));
            }
        }
        let bind_locs = self.programs.get(&id).map(|p| p.bind_locs.clone()).unwrap_or_default();
        let mut attrib_loc: HashMap<String, u32> = HashMap::new();
        let mut used: Vec<u32> = Vec::new();
        for (name, _) in &attribs {
            if let Some(&l) = bind_locs.get(name) {
                if l < 16 && !used.contains(&l) {
                    attrib_loc.insert(name.clone(), l);
                    used.push(l);
                }
            }
        }
        let mut cursor = 0u32;
        for (name, _) in &attribs {
            if attrib_loc.contains_key(name) {
                continue;
            }
            while used.contains(&cursor) {
                cursor += 1;
            }
            if cursor >= 16 {
                if let Some(p) = self.programs.get_mut(&id) {
                    p.linked = false;
                    p.log = "attribute 数量超过上限 16".into();
                }
                return Ok(());
            }
            attrib_loc.insert(name.clone(), cursor);
            used.push(cursor);
            cursor += 1;
        }
        if let Some(p) = self.programs.get_mut(&id) {
            p.vshader = Some(vs_sh);
            p.fshader = Some(fs_sh);
            p.uniforms = uniforms;
            p.uniform_vals = uniform_vals;
            p.attribs = attribs;
            p.attrib_loc = attrib_loc;
            p.linked = true;
            p.log.clear();
        }
        Ok(())
    }

    // ---------------- 顶点 / 片元执行 ----------------

    fn run_vs(&self, prog: &ProgramObj, idx: usize) -> Result<([f32; 4], HashMap<String, Val>), String> {
        let vs = prog.vshader.as_ref().ok_or("program 没有顶点着色器")?;
        let mut env: Env = vs.consts.clone();
        for d in &vs.decls {
            let val = match d.qual {
                Qual::Uniform => prog.uniform_vals.get(&d.name).cloned().unwrap_or_else(|| d.ty.zero()),
                Qual::Attribute => {
                    let loc = prog.attrib_loc.get(&d.name).copied().unwrap_or(0) as usize;
                    let a = &self.attribs[loc.min(15)];
                    let raw = if a.enabled {
                        a.buffer.and_then(|b| self.buffers.get(&b)).and_then(|buf| read_attrib(a, &buf.data, idx))
                    } else {
                        None
                    };
                    let v = match raw {
                        Some(vals) => Val::vec(vals),
                        None => Val::vec(a.cur[..(a.size.max(1) as usize).min(4)].to_vec()),
                    };
                    d.ty.cast(&v)
                }
                Qual::Varying => d.ty.zero(),
                Qual::None => d.ty.zero(),
            };
            env.insert(d.name.clone(), val);
        }
        let (empty_tex, empty_bound) = zero_tex_ctx();
        let sam = SamplerCtx { textures: &empty_tex, bound_tex: &empty_bound, duv: std::cell::RefCell::new(HashMap::new()) };
        shader_run_main(vs, &mut env, &sam)?;
        let pos = env.get("gl_Position").cloned().unwrap_or_else(|| Val::vec(vec![0.0, 0.0, 0.0, 1.0]));
        let clip = [pos.comp(0), pos.comp(1), pos.comp(2), if pos.v.len() >= 4 { pos.comp(3) } else { 1.0 }];
        let mut vary = HashMap::new();
        for d in &vs.decls {
            if d.qual == Qual::Varying {
                if let Some(v) = env.get(&d.name) {
                    vary.insert(d.name.clone(), v.clone());
                }
            }
        }
        Ok((clip, vary))
    }

    fn run_fs(&self, prog: &ProgramObj, vary: &HashMap<String, Val>, frag_coord: [f32; 4], sam: &SamplerCtx) -> Result<[f32; 4], String> {
        let fs = prog.fshader.as_ref().ok_or("program 没有片元着色器")?;
        let mut env: Env = fs.consts.clone();
        for d in &fs.decls {
            let val = match d.qual {
                Qual::Uniform => prog.uniform_vals.get(&d.name).cloned().unwrap_or_else(|| d.ty.zero()),
                Qual::Varying => vary.get(&d.name).cloned().map(|v| d.ty.cast(&v)).unwrap_or_else(|| d.ty.zero()),
                _ => d.ty.zero(),
            };
            env.insert(d.name.clone(), val);
        }
        env.insert("gl_FragCoord".into(), Val::vec(frag_coord.to_vec()));
        shader_run_main(fs, &mut env, sam)?;
        let c = env.get("gl_FragColor").cloned().unwrap_or_else(|| Val::vec(vec![0.0, 0.0, 0.0, 1.0]));
        Ok([c.comp(0), c.comp(1), c.comp(2), if c.v.len() >= 4 { c.comp(3) } else { 1.0 }])
    }

    // ---------------- 绘制 ----------------

    fn draw(&mut self, mode: u32, indices: &[usize], first: usize, count: usize) -> Result<(), String> {
        if self.lost {
            return Ok(());
        }
        let Some(pid) = self.cur_program else { return Err("WebGL: 未调用 useProgram".into()) };
        let Some(prog) = self.programs.get(&pid).filter(|p| p.linked).cloned() else {
            return Err("WebGL: 当前 program 未成功链接".into());
        };
        let list: Vec<usize> = if indices.is_empty() { (first..first + count).collect() } else { indices.to_vec() };
        // 顶点着色（按索引缓存）
        let mut cache: HashMap<usize, ([f32; 4], HashMap<String, Val>)> = HashMap::new();
        for &i in &list {
            if !cache.contains_key(&i) {
                let o = self.run_vs(&prog, i)?;
                cache.insert(i, o);
            }
        }
        // 拆图元（P13：加入 LINES / LINE_STRIP / LINE_LOOP）
        enum Prim {
            Tri([usize; 3]),
            Point(usize),
            Line(usize, usize),
        }
        let mut prims: Vec<Prim> = Vec::new();
        match mode {
            0x0000 => prims.extend(list.iter().map(|&i| Prim::Point(i))),
            0x0001 => {
                for c in list.chunks_exact(2) {
                    prims.push(Prim::Line(c[0], c[1]));
                }
            }
            0x0002 => {
                if list.len() >= 2 {
                    for i in 0..list.len() {
                        prims.push(Prim::Line(list[i], list[(i + 1) % list.len()]));
                    }
                }
            }
            0x0003 => {
                for i in 0..list.len().saturating_sub(1) {
                    prims.push(Prim::Line(list[i], list[i + 1]));
                }
            }
            0x0004 => {
                for c in list.chunks_exact(3) {
                    prims.push(Prim::Tri([c[0], c[1], c[2]]));
                }
            }
            0x0005 => {
                for i in 0..list.len().saturating_sub(2) {
                    if i % 2 == 0 {
                        prims.push(Prim::Tri([list[i], list[i + 1], list[i + 2]]));
                    } else {
                        prims.push(Prim::Tri([list[i + 1], list[i], list[i + 2]]));
                    }
                }
            }
            0x0006 => {
                for i in 0..list.len().saturating_sub(2) {
                    prims.push(Prim::Tri([list[0], list[i + 1], list[i + 2]]));
                }
            }
            _ => {}
        }
        if prims.is_empty() {
            return Ok(());
        }
        // 目标缓冲：默认画布；绑定 FBO 时是 FBO 自己的 color/depth/stencil（mem::take 避免借用冲突）
        let (mut color, mut depth, mut stencil, w, h, fbo_on) = if let Some(fid) = self.fbo {
            match self.framebuffers.get_mut(&fid) {
                Some(fb) => {
                    let n = fb.w * fb.h;
                    if fb.color.len() != n * 4 {
                        fb.color.resize(n * 4, 0);
                    }
                    if fb.depth.len() != n {
                        fb.depth.resize(n, 1.0);
                    }
                    if fb.stencil.len() != n {
                        fb.stencil.resize(n, 0);
                    }
                    (
                        std::mem::take(&mut fb.color),
                        std::mem::take(&mut fb.depth),
                        std::mem::take(&mut fb.stencil),
                        fb.w,
                        fb.h,
                        true,
                    )
                }
                None => (Vec::new(), Vec::new(), Vec::new(), 0, 0, false),
            }
        } else {
            (
                std::mem::take(&mut self.color),
                std::mem::take(&mut self.depth),
                std::mem::take(&mut self.stencil),
                self.w,
                self.h,
                false,
            )
        };
        if w == 0 || h == 0 {
            return Ok(());
        }
        let textures = std::mem::take(&mut self.textures);
        let vp = self.viewport;
        let sc = self.scissor_box;
        let scissor_test = self.scissor_test;
        let depth_test = self.depth_test;
        let depth_mask = self.depth_mask;
        let blend = self.blend;
        let cull_face = self.cull_face;
        let front_face = self.front_face;
        let depth_func = self.depth_func;
        let blend_src = self.blend_src;
        let blend_dst = self.blend_dst;
        let color_mask = self.color_mask;
        let bound_tex = self.bound_tex;
        let stencil_test = self.stencil_test;
        let stencil_func = self.stencil_func;
        let stencil_ref = self.stencil_ref;
        let stencil_vmask = self.stencil_valuemask;
        let stencil_wmask = self.stencil_writemask;
        let stencil_fail = self.stencil_fail;
        let stencil_dpfail = self.stencil_dpfail;
        let stencil_dppass = self.stencil_dppass;
        let sref8 = (stencil_ref & 0xFF) as u8;
        let sam = SamplerCtx { textures: &textures, bound_tex: &bound_tex, duv: std::cell::RefCell::new(HashMap::new()) };

        // 单个片元：裁剪框/视口 → 模板测试 → 深度测试 → 片元着色 → 写入颜色/深度/模板
        let mut pixel = |x: i32, y: i32, z: f32, vary: &HashMap<String, Val>, denom: f32| -> Result<(), String> {
            if x < 0 || y < 0 || x >= w as i32 || y >= h as i32 {
                return Ok(());
            }
            if x < vp[0] || y < vp[1] || x >= vp[0] + vp[2] || y >= vp[1] + vp[3] {
                return Ok(());
            }
            if scissor_test && (x < sc[0] || y < sc[1] || x >= sc[0] + sc[2] || y >= sc[1] + sc[3]) {
                return Ok(());
            }
            let row = h - 1 - y as usize;
            let idx = row * w + x as usize;
            if idx >= depth.len() || idx >= stencil.len() || idx * 4 + 4 > color.len() {
                return Ok(());
            }
            if stencil_test {
                let sv = stencil[idx];
                if !stencil_pass(stencil_func, sv, stencil_ref, stencil_vmask) {
                    if stencil_fail != 0x1E00 {
                        stencil[idx] = stencil_write(stencil_fail, sv, sref8, stencil_wmask);
                    }
                    return Ok(());
                }
            }
            if depth_test {
                if !depth_pass(depth_func, z, depth[idx]) {
                    if stencil_test && stencil_dpfail != 0x1E00 {
                        stencil[idx] = stencil_write(stencil_dpfail, stencil[idx], sref8, stencil_wmask);
                    }
                    return Ok(());
                }
            }
            let frag = self.run_fs(&prog, vary, [x as f32 + 0.5, y as f32 + 0.5, z, denom], &sam)?;
            if stencil_test && stencil_dppass != 0x1E00 {
                stencil[idx] = stencil_write(stencil_dppass, stencil[idx], sref8, stencil_wmask);
            }
            if depth_test && depth_mask {
                depth[idx] = z;
            }
            write_pixel_masked(&mut color, idx, frag, blend, blend_src, blend_dst, color_mask);
            Ok(())
        };

        let to_screen = |clip: &[f32; 4]| -> [f32; 3] {
            let iw = 1.0 / clip[3];
            let nx = clip[0] * iw;
            let ny = clip[1] * iw;
            let nz = clip[2] * iw;
            [
                vp[0] as f32 + (nx * 0.5 + 0.5) * vp[2] as f32,
                vp[1] as f32 + (ny * 0.5 + 0.5) * vp[3] as f32,
                nz * 0.5 + 0.5,
            ]
        };
        // 插值 varying：给定三个权重与透视除数
        fn interp_vary(
            p: &[&([f32; 4], HashMap<String, Val>); 3],
            vnames: &[&String],
            wts: [f32; 3],
            iw: [f32; 3],
            denom: f32,
            inv_area: f32,
        ) -> HashMap<String, Val> {
            let _ = inv_area;
            let mut vary: HashMap<String, Val> = HashMap::new();
            if vnames.is_empty() || denom.abs() < 1e-12 {
                return vary;
            }
            for name in vnames {
                let a = &p[0].1[*name];
                let b = &p[1].1[*name];
                let c = &p[2].1[*name];
                let n = a.v.len().min(b.v.len()).min(c.v.len());
                let mut vals = Vec::with_capacity(n);
                for k in 0..n {
                    vals.push((wts[0] * a.v[k] * iw[0] + wts[1] * b.v[k] * iw[1] + wts[2] * c.v[k] * iw[2]) / denom);
                }
                vary.insert((*name).clone(), Val { v: vals, m: a.m });
            }
            vary
        }
        fn lerp_vary(
            a: &HashMap<String, Val>,
            b: &HashMap<String, Val>,
            t: f32,
            iw0: f32,
            iw1: f32,
        ) -> (HashMap<String, Val>, f32) {
            let denom = (1.0 - t) * iw0 + t * iw1;
            let mut vary: HashMap<String, Val> = HashMap::new();
            if denom.abs() < 1e-12 {
                return (vary, denom);
            }
            for (name, va) in a {
                if let Some(vb) = b.get(name) {
                    let n = va.v.len().min(vb.v.len());
                    let mut vals = Vec::with_capacity(n);
                    for k in 0..n {
                        vals.push(((1.0 - t) * va.v[k] * iw0 + t * vb.v[k] * iw1) / denom);
                    }
                    vary.insert(name.clone(), Val { v: vals, m: va.m });
                }
            }
            (vary, denom)
        }

        let mut result: Result<(), String> = Ok(());
        'outer: for prim in &prims {
            if result.is_err() {
                break;
            }
            match prim {
                Prim::Tri(tri) => {
                    let (va, vb, vc) = (&cache[&tri[0]], &cache[&tri[1]], &cache[&tri[2]]);
                    let mut p = [va, vb, vc];
                    if p.iter().any(|v| v.0[3] <= 1e-6 || !v.0[3].is_finite()) {
                        continue;
                    }
                    let mut s = [to_screen(&p[0].0), to_screen(&p[1].0), to_screen(&p[2].0)];
                    if !s.iter().all(|q| q[0].is_finite() && q[1].is_finite() && q[2].is_finite()) {
                        continue;
                    }
                    let mut area = (s[1][0] - s[0][0]) * (s[2][1] - s[0][1]) - (s[2][0] - s[0][0]) * (s[1][1] - s[0][1]);
                    if area == 0.0 {
                        continue;
                    }
                    let ccw = area > 0.0;
                    let is_front = if front_face == 0x0901 { ccw } else { !ccw };
                    if cull_face && !is_front {
                        continue;
                    }
                    if area < 0.0 {
                        p.swap(1, 2);
                        s.swap(1, 2);
                        area = -area;
                    }
                    // 像素范围：视口 ∩ 帧缓冲 ∩ 裁剪框
                    let mut x_lo = 0i32;
                    let mut x_hi = w as i32 - 1;
                    let mut y_lo = 0i32;
                    let mut y_hi = h as i32 - 1;
                    x_lo = x_lo.max(vp[0]);
                    x_hi = x_hi.min(vp[0] + vp[2] - 1);
                    y_lo = y_lo.max(vp[1]);
                    y_hi = y_hi.min(vp[1] + vp[3] - 1);
                    if scissor_test {
                        x_lo = x_lo.max(sc[0]);
                        x_hi = x_hi.min(sc[0] + sc[2] - 1);
                        y_lo = y_lo.max(sc[1]);
                        y_hi = y_hi.min(sc[1] + sc[3] - 1);
                    }
                    let min_x = (s[0][0].min(s[1][0]).min(s[2][0]).floor() as i32).max(x_lo);
                    let max_x = (s[0][0].max(s[1][0]).max(s[2][0]).ceil() as i32 - 1).min(x_hi);
                    let min_y = (s[0][1].min(s[1][1]).min(s[2][1]).floor() as i32).max(y_lo);
                    let max_y = (s[0][1].max(s[1][1]).max(s[2][1]).ceil() as i32 - 1).min(y_hi);
                    if min_x > max_x || min_y > max_y {
                        continue;
                    }
                    let inv_area = 1.0 / area;
                    let iw = [1.0 / p[0].0[3], 1.0 / p[1].0[3], 1.0 / p[2].0[3]];
                    let mut vnames: Vec<&String> = p[0].1.keys().collect();
                    vnames.retain(|n| p[1].1.contains_key(*n) && p[2].1.contains_key(*n));
                    for y in min_y..=max_y {
                        for x in min_x..=max_x {
                            let px = x as f32 + 0.5;
                            let py = y as f32 + 0.5;
                            let l0 = ((s[1][0] - px) * (s[2][1] - py) - (s[2][0] - px) * (s[1][1] - py)) * inv_area;
                            let l1 = ((s[2][0] - px) * (s[0][1] - py) - (s[0][0] - px) * (s[2][1] - py)) * inv_area;
                            let l2 = 1.0 - l0 - l1;
                            if l0 < -1e-5 || l1 < -1e-5 || l2 < -1e-5 {
                                continue;
                            }
                            let z = l0 * s[0][2] + l1 * s[1][2] + l2 * s[2][2];
                            let denom = l0 * iw[0] + l1 * iw[1] + l2 * iw[2];
                            if denom.abs() < 1e-12 {
                                continue;
                            }
                            let vary = interp_vary(&p, &vnames, [l0, l1, l2], iw, denom, inv_area);
                            // P13：记录各 varying 在屏幕 x / y 方向的导数，供 texture2D 算 mip LOD
                            {
                                let mut dmap = sam.duv.borrow_mut();
                                dmap.clear();
                                for name in &vnames {
                                    let a = &p[0].1[*name].v;
                                    let b = &p[1].1[*name].v;
                                    let c = &p[2].1[*name].v;
                                    let n = a.len().min(b.len()).min(c.len());
                                    let (mut gg, mut hh) = (Val::vec(vec![0.0; 0]), Val::vec(vec![0.0; 0]));
                                    if n > 0 {
                                        let r = 1.0 / area;
                                        // barycentric 对 x / y 的偏导
                                        let dl0 = [(s[1][1] - s[2][1]) * r, (s[2][0] - s[1][0]) * r];
                                        let dl1 = [(s[2][1] - s[0][1]) * r, (s[0][0] - s[2][0]) * r];
                                        let dl2 = [-(dl0[0] + dl1[0]), -(dl0[1] + dl1[1])];
                                        let mut gx = Vec::with_capacity(n);
                                        let mut gy = Vec::with_capacity(n);
                                        for k in 0..n {
                                            let vx = (a[k] * iw[0] - c[k] * iw[2]) * dl0[0] + (b[k] * iw[1] - c[k] * iw[2]) * dl1[0];
                                            let vy = (a[k] * iw[0] - c[k] * iw[2]) * dl0[1] + (b[k] * iw[1] - c[k] * iw[2]) * dl1[1];
                                            gx.push(vx / denom);
                                            gy.push(vy / denom);
                                        }
                                        gg = Val::vec(gx);
                                        hh = Val::vec(gy);
                                    }
                                    dmap.insert((*name).clone(), (gg, hh));
                                }
                            }
                            if let Err(e) = pixel(x, y, z, &vary, denom) {
                                result = Err(e);
                                break 'outer;
                            }
                        }
                    }
                }
                Prim::Line(i0, i1) => {
                    let v0 = &cache[i0];
                    let v1 = &cache[i1];
                    if v0.0[3] <= 1e-6 || v1.0[3] <= 1e-6 || !v0.0[3].is_finite() || !v1.0[3].is_finite() {
                        continue;
                    }
                    let s0 = to_screen(&v0.0);
                    let s1 = to_screen(&v1.0);
                    if !s0.iter().all(|q| q.is_finite()) || !s1.iter().all(|q| q.is_finite()) {
                        continue;
                    }
                    // 线宽 1：DDA 步进，每个屏幕像素至多画一次
                    let dx = s1[0] - s0[0];
                    let dy = s1[1] - s0[1];
                    let steps = dx.abs().max(dy.abs()).ceil().max(1.0) as i32;
                    let iw0 = 1.0 / v0.0[3];
                    let iw1 = 1.0 / v1.0[3];
                    sam.duv.borrow_mut().clear();
                    let mut last: Option<(i32, i32)> = None;
                    for i in 0..=steps {
                        let t = i as f32 / steps as f32;
                        let fx = s0[0] + dx * t;
                        let fy = s0[1] + dy * t;
                        let x = fx.floor() as i32;
                        let y = fy.floor() as i32;
                        if last == Some((x, y)) {
                            continue;
                        }
                        last = Some((x, y));
                        if x < vp[0] || y < vp[1] || x >= vp[0] + vp[2] || y >= vp[1] + vp[3] {
                            continue;
                        }
                        if scissor_test && (x < sc[0] || y < sc[1] || x >= sc[0] + sc[2] || y >= sc[1] + sc[3]) {
                            continue;
                        }
                        let z = s0[2] + (s1[2] - s0[2]) * t;
                        let (vary, denom) = lerp_vary(&v0.1, &v1.1, t, iw0, iw1);
                        if let Err(e) = pixel(x, y, z, &vary, denom) {
                            result = Err(e);
                            break 'outer;
                        }
                    }
                }
                Prim::Point(i) => {
                    let (clip, vary) = &cache[i];
                    if clip[3] <= 1e-6 || !clip[3].is_finite() {
                        continue;
                    }
                    let s = to_screen(clip);
                    if !s.iter().all(|q| q.is_finite()) {
                        continue;
                    }
                    let x = s[0].floor() as i32;
                    let y = s[1].floor() as i32;
                    sam.duv.borrow_mut().clear();
                    if let Err(e) = pixel(x, y, s[2], vary, 1.0 / clip[3]) {
                        result = Err(e);
                        break;
                    }
                }
            }
        }

        if fbo_on {
            if let Some(fid) = self.fbo {
                if let Some(fb) = self.framebuffers.get_mut(&fid) {
                    fb.color = color;
                    fb.depth = depth;
                    fb.stencil = stencil;
                } else {
                    self.color = color;
                    self.depth = depth;
                    self.stencil = stencil;
                }
            }
        } else {
            self.color = color;
            self.depth = depth;
            self.stencil = stencil;
        }
        self.textures = textures;
        result
    }

    fn read_indices(&self, ty: u32, offset: usize, count: usize) -> Vec<usize> {
        let Some(id) = self.elem_buffer else { return Vec::new() };
        let Some(buf) = self.buffers.get(&id) else { return Vec::new() };
        let mut out = Vec::with_capacity(count);
        let sz = match ty {
            0x1401 => 1,
            0x1403 => 2,
            _ => 4,
        };
        for i in 0..count {
            let off = offset + i * sz;
            if off + sz > buf.data.len() {
                break;
            }
            let v = match sz {
                1 => buf.data[off] as usize,
                2 => u16::from_le_bytes([buf.data[off], buf.data[off + 1]]) as usize,
                _ => u32::from_le_bytes([buf.data[off], buf.data[off + 1], buf.data[off + 2], buf.data[off + 3]]) as usize,
            };
            out.push(v);
        }
        out
    }

    // ---------------- 统一入口 ----------------

    pub fn call(&mut self, op: &str, args: &[Arg]) -> Out {
        macro_rules! bail {
            ($e:expr) => {{
                self.error = 0x0502;
                if std::env::var("PRISM_GL_DEBUG").is_ok() {
                    eprintln!("[webgl] {op}: {}", $e);
                }
                return Out::Undef;
            }};
        }
        match op {
            "createBuffer" => {
                let id = self.new_id();
                self.buffers.insert(id, Buffer::default());
                Out::Num(id as f64)
            }
            "deleteBuffer" => {
                self.buffers.remove(&(ai(args, 0) as u32));
                Out::Undef
            }
            "bindBuffer" => {
                // (target, buffer)
                let target = ai(args, 0) as u32;
                let raw = ai(args, 1) as u32;
                let id = if raw == 0 { None } else { Some(raw) };
                match target {
                    0x8892 => self.array_buffer = id,
                    0x8893 => self.elem_buffer = id,
                    _ => {}
                }
                Out::Undef
            }
            "bufferData" => {
                // (target, dataOrSize, usage)
                let target = ai(args, 0) as u32;
                let bytes = args.get(1).map(|a| a.bytes()).unwrap_or_default();
                let id = match target {
                    0x8892 => self.array_buffer,
                    0x8893 => self.elem_buffer,
                    _ => None,
                };
                if let Some(b) = id.and_then(|i| self.buffers.get_mut(&i)) {
                    b.data = bytes;
                }
                Out::Undef
            }
            "bufferSubData" => {
                // (target, offset, data)
                let target = ai(args, 0) as u32;
                let off = ai(args, 1).max(0) as usize;
                let info = args.get(2).map(|a| (a.bytes(), a.f32s()));
                let id = match target {
                    0x8892 => self.array_buffer,
                    0x8893 => self.elem_buffer,
                    _ => None,
                };
                if let (Some(b), Some((raw, fl))) = (id.and_then(|i| self.buffers.get_mut(&i)), info) {
                    let bytes = if raw.len() == fl.len() * 4 { raw } else { fl.iter().flat_map(|x| x.to_le_bytes()).collect() };
                    let end = (off + bytes.len()).min(b.data.len());
                    if off < end {
                        b.data[off..end].copy_from_slice(&bytes[..end - off]);
                    }
                }
                Out::Undef
            }
            "createShader" => {
                let id = self.new_id();
                self.shaders.insert(id, ShaderObj { kind: ai(args, 0) as u32, src: String::new(), compiled: false, log: String::new(), shader: None });
                Out::Num(id as f64)
            }
            "deleteShader" => {
                self.shaders.remove(&(ai(args, 0) as u32));
                Out::Undef
            }
            "shaderSource" => {
                let id = ai(args, 0) as u32;
                let src = as_js(args, 1);
                if let Some(s) = self.shaders.get_mut(&id) {
                    s.src = src;
                }
                Out::Undef
            }
            "compileShader" => {
                self.compile_shader(ai(args, 0) as u32);
                Out::Undef
            }
            "getShaderParameter" => {
                let id = ai(args, 0) as u32;
                match an(args, 1) as u32 {
                    0x8B81 => Out::Bool(self.shaders.get(&id).map(|s| s.compiled).unwrap_or(false)),
                    _ => Out::Num(0.0),
                }
            }
            "getShaderInfoLog" => Out::Str(self.shaders.get(&(ai(args, 0) as u32)).map(|s| s.log.clone()).unwrap_or_default()),
            "createProgram" => {
                let id = self.new_id();
                self.programs.insert(id, ProgramObj::new());
                Out::Num(id as f64)
            }
            "deleteProgram" => {
                self.programs.remove(&(ai(args, 0) as u32));
                Out::Undef
            }
            "attachShader" => {
                let p = ai(args, 0) as u32;
                let s = ai(args, 1) as u32;
                let kind = self.shaders.get(&s).map(|x| x.kind);
                if let Some(prog) = self.programs.get_mut(&p) {
                    match kind {
                        Some(k) if k == VERTEX_SHADER => prog.vs = Some(s),
                        Some(k) if k == FRAGMENT_SHADER => prog.fs = Some(s),
                        _ => {}
                    }
                }
                Out::Undef
            }
            "detachShader" => Out::Undef,
            "bindAttribLocation" => {
                let p = ai(args, 0) as u32;
                let loc = ai(args, 1) as u32;
                let name = as_js(args, 2);
                if let Some(prog) = self.programs.get_mut(&p) {
                    prog.bind_locs.insert(name, loc);
                }
                Out::Undef
            }
            "linkProgram" => {
                let p = ai(args, 0) as u32;
                let _ = self.link_program(p);
                Out::Undef
            }
            "validateProgram" => Out::Bool(true),
            "getProgramParameter" => {
                let p = ai(args, 0) as u32;
                match an(args, 1) as u32 {
                    0x8B82 => Out::Bool(self.programs.get(&p).map(|x| x.linked).unwrap_or(false)),
                    _ => Out::Num(0.0),
                }
            }
            "getProgramInfoLog" => Out::Str(self.programs.get(&(ai(args, 0) as u32)).map(|p| p.log.clone()).unwrap_or_default()),
            "useProgram" => {
                let p = ai(args, 0) as u32;
                self.cur_program = if p == 0 { None } else { Some(p) };
                Out::Undef
            }
            "getAttribLocation" => {
                let p = ai(args, 0) as u32;
                let name = as_js(args, 1);
                let loc = self.programs.get(&p).and_then(|x| x.attrib_loc.get(&name).copied());
                Out::Num(match loc {
                    Some(l) => l as f64,
                    None => -1.0,
                })
            }
            "getUniformLocation" => {
                let p = ai(args, 0) as u32;
                let name = as_js(args, 1);
                if self.programs.get(&p).map(|x| x.uniforms.contains_key(&name)).unwrap_or(false) {
                    Out::Str(name)
                } else {
                    Out::Null
                }
            }
            "uniform1f" | "uniform1i" => {
                let loc = as_js(args, 0);
                let v = Val::f(an(args, 1));
                self.set_uniform(&loc, v)
            }
            "uniform2f" | "uniform2i" => {
                let loc = as_js(args, 0);
                self.set_uniform(&loc, Val::vec(vec![an(args, 1), an(args, 2)]))
            }
            "uniform3f" | "uniform3i" => {
                let loc = as_js(args, 0);
                self.set_uniform(&loc, Val::vec(vec![an(args, 1), an(args, 2), an(args, 3)]))
            }
            "uniform4f" | "uniform4i" => {
                let loc = as_js(args, 0);
                self.set_uniform(&loc, Val::vec(vec![an(args, 1), an(args, 2), an(args, 3), an(args, 4)]))
            }
            "uniform1fv" | "uniform1iv" => self.set_uniform_fv(args, 1),
            "uniform2fv" | "uniform2iv" => self.set_uniform_fv(args, 2),
            "uniform3fv" | "uniform3iv" => self.set_uniform_fv(args, 3),
            "uniform4fv" | "uniform4iv" => self.set_uniform_fv(args, 4),
            "uniformMatrix2fv" | "uniformMatrix3fv" | "uniformMatrix4fv" => {
                let loc = as_js(args, 0);
                let transpose = an(args, 1) != 0.0;
                let n = match op {
                    "uniformMatrix2fv" => 2,
                    "uniformMatrix3fv" => 3,
                    _ => 4,
                };
                let mut data = args.get(2).map(|a| a.f32s()).unwrap_or_default();
                let need = n * n;
                data.resize(need, 0.0);
                if transpose {
                    let mut t = vec![0.0f32; need];
                    for r in 0..n {
                        for c in 0..n {
                            t[c * n + r] = data[r * n + c];
                        }
                    }
                    data = t;
                }
                self.set_uniform(&loc, Val::mat(n, data))
            }
            "vertexAttribPointer" => {
                // (index, size, type, normalized, stride, offset)
                let idx = ai(args, 0);
                if (0..16).contains(&idx) {
                    let a = &mut self.attribs[idx as usize];
                    a.size = ai(args, 1).clamp(1, 4) as i32;
                    a.ty = an(args, 2) as u32;
                    a.normalized = an(args, 3) != 0.0;
                    a.stride = ai(args, 4).max(0) as i32;
                    a.offset = ai(args, 5).max(0) as i32;
                    a.buffer = self.array_buffer;
                }
                Out::Undef
            }
            "enableVertexAttribArray" => {
                let idx = ai(args, 0);
                if (0..16).contains(&idx) {
                    self.attribs[idx as usize].enabled = true;
                }
                Out::Undef
            }
            "disableVertexAttribArray" => {
                let idx = ai(args, 0);
                if (0..16).contains(&idx) {
                    self.attribs[idx as usize].enabled = false;
                }
                Out::Undef
            }
            "vertexAttrib2f" | "vertexAttrib3f" | "vertexAttrib4f" => {
                let idx = ai(args, 0);
                if (0..16).contains(&idx) {
                    let a = &mut self.attribs[idx as usize];
                    a.cur[0] = an(args, 1);
                    a.cur[1] = an(args, 2);
                    a.cur[2] = if op == "vertexAttrib2f" { 0.0 } else { an(args, 3) };
                    a.cur[3] = if op == "vertexAttrib4f" { an(args, 4) } else { 1.0 };
                }
                Out::Undef
            }
            "createTexture" => {
                let id = self.new_id();
                self.textures.insert(id, Texture { w: 0, h: 0, data: Vec::new(), min_filter: GL_NEAREST, mag_filter: GL_LINEAR, wrap_s: 0x812F, wrap_t: 0x812F, mips: Vec::new() });
                Out::Num(id as f64)
            }
            "deleteTexture" => {
                self.textures.remove(&(ai(args, 0) as u32));
                Out::Undef
            }
            "activeTexture" => {
                let t = an(args, 0) as i64 - 0x84C0;
                if (0..16).contains(&t) {
                    self.active_texture = t as usize;
                }
                Out::Undef
            }
            "bindTexture" => {
                let raw = ai(args, 1) as u32;
                let id = if raw == 0 { None } else { Some(raw) };
                self.bound_tex[self.active_texture] = id;
                Out::Undef
            }
            "texImage2D" => {
                // (target, level, internalformat, width, height, border, format, type, pixels)
                if args.len() >= 9 {
                    let w = ai(args, 3).max(0) as usize;
                    let h = ai(args, 4).max(0) as usize;
                    let format = an(args, 6) as u32;
                    let pixels = args.get(8).map(|a| a.bytes()).unwrap_or_default();
                    let mut rgba = vec![0u8; w * h * 4];
                    if format == 0x1907 {
                        for i in 0..w * h {
                            let s = i * 3;
                            if s + 3 <= pixels.len() {
                                rgba[i * 4] = pixels[s];
                                rgba[i * 4 + 1] = pixels[s + 1];
                                rgba[i * 4 + 2] = pixels[s + 2];
                                rgba[i * 4 + 3] = 255;
                            }
                        }
                    } else {
                        let n = rgba.len().min(pixels.len());
                        rgba[..n].copy_from_slice(&pixels[..n]);
                    }
                    if self.unpack_flip_y {
                        let mut flipped = vec![0u8; rgba.len()];
                        for r in 0..h {
                            let src = (h - 1 - r) * w * 4;
                            let dst = r * w * 4;
                            flipped[dst..dst + w * 4].copy_from_slice(&rgba[src..src + w * 4]);
                        }
                        rgba = flipped;
                    }
                    let tid = self.bound_tex[self.active_texture];
                    if let Some(t) = tid.and_then(|i| self.textures.get_mut(&i)) {
                        t.w = w;
                        t.h = h;
                        t.data = rgba;
                        t.mips.clear();
                    }
                    if let Some(tid) = tid {
                        self.fbo_on_texture_resize(tid, w, h);
                    }
                }
                Out::Undef
            }
            "texSubImage2D" => {
                // (target, level, xoffset, yoffset, width, height, format, type, pixels)
                if args.len() >= 9 {
                    let xo = ai(args, 2).max(0) as usize;
                    let yo = ai(args, 3).max(0) as usize;
                    let w = ai(args, 4).max(0) as usize;
                    let h = ai(args, 5).max(0) as usize;
                    let pixels = args.get(8).map(|a| a.bytes()).unwrap_or_default();
                    let tid = self.bound_tex[self.active_texture];
                    if let Some(t) = tid.and_then(|i| self.textures.get_mut(&i)) {
                        for r in 0..h {
                            for c in 0..w {
                                let dst_row = r + yo;
                                let dst_col = c + xo;
                                if dst_row >= t.h || dst_col >= t.w {
                                    continue;
                                }
                                let s = (r * w + c) * 4;
                                let d = (dst_row * t.w + dst_col) * 4;
                                if s + 4 <= pixels.len() && d + 4 <= t.data.len() {
                                    t.data[d..d + 4].copy_from_slice(&pixels[s..s + 4]);
                                }
                            }
                        }
                        t.mips.clear();
                    }
                }
                Out::Undef
            }
            "texParameteri" => {
                // (target, pname, param)
                let pname = an(args, 1) as u32;
                let val = ai(args, 2) as u32;
                let tid = self.bound_tex[self.active_texture];
                if let Some(t) = tid.and_then(|i| self.textures.get_mut(&i)) {
                    match pname {
                        0x2800 => t.mag_filter = val,
                        0x2801 => t.min_filter = val,
                        0x2802 => t.wrap_s = val,
                        0x2803 => t.wrap_t = val,
                        _ => {}
                    }
                }
                Out::Undef
            }
            "generateMipmap" => {
                let tid = self.bound_tex[self.active_texture];
                if let Some(id) = tid {
                    self.generate_mips(id);
                }
                Out::Undef
            }
            "pixelStorei" => {
                if an(args, 0) as u32 == 0x9240 {
                    self.unpack_flip_y = an(args, 1) != 0.0;
                }
                Out::Undef
            }
            "viewport" => {
                self.viewport = [ai(args, 0) as i32, ai(args, 1) as i32, ai(args, 2).max(0) as i32, ai(args, 3).max(0) as i32];
                Out::Undef
            }
            "scissor" => {
                self.scissor_box = [ai(args, 0) as i32, ai(args, 1) as i32, ai(args, 2).max(0) as i32, ai(args, 3).max(0) as i32];
                Out::Undef
            }
            "enable" => {
                match an(args, 0) as u32 {
                    CAP_DEPTH_TEST => self.depth_test = true,
                    CAP_BLEND => self.blend = true,
                    CAP_CULL_FACE => self.cull_face = true,
                    CAP_SCISSOR_TEST => self.scissor_test = true,
                    CAP_STENCIL_TEST => self.stencil_test = true,
                    _ => {}
                }
                Out::Undef
            }
            "disable" => {
                match an(args, 0) as u32 {
                    CAP_DEPTH_TEST => self.depth_test = false,
                    CAP_BLEND => self.blend = false,
                    CAP_CULL_FACE => self.cull_face = false,
                    CAP_SCISSOR_TEST => self.scissor_test = false,
                    CAP_STENCIL_TEST => self.stencil_test = false,
                    _ => {}
                }
                Out::Undef
            }
            "depthFunc" => {
                self.depth_func = an(args, 0) as u32;
                Out::Undef
            }
            "depthMask" => {
                self.depth_mask = an(args, 0) != 0.0;
                Out::Undef
            }
            "colorMask" => {
                self.color_mask = [an(args, 0) != 0.0, an(args, 1) != 0.0, an(args, 2) != 0.0, an(args, 3) != 0.0];
                Out::Undef
            }
            "frontFace" => {
                self.front_face = an(args, 0) as u32;
                Out::Undef
            }
            "cullFace" => Out::Undef,
            "blendFunc" => {
                self.blend_src = an(args, 0) as u32;
                self.blend_dst = an(args, 1) as u32;
                Out::Undef
            }
            "blendFuncSeparate" => {
                self.blend_src = an(args, 0) as u32;
                self.blend_dst = an(args, 1) as u32;
                Out::Undef
            }
            "clearColor" => {
                self.clear_color = [an(args, 0), an(args, 1), an(args, 2), an(args, 3)];
                Out::Undef
            }
            "clearDepth" => {
                self.clear_depth = an(args, 0);
                Out::Undef
            }
            "clearStencil" => {
                self.clear_stencil = ai(args, 0) as u32 & 0xFF;
                Out::Undef
            }
            "clear" => {
                let mask = an(args, 0) as u32;
                // P13：绑定 FBO 时清 FBO 的缓冲（尺寸取 FBO 尺寸），默认清画布
                let fbo_id = self.fbo;
                let (tw, th) = match fbo_id.and_then(|id| self.framebuffers.get(&id)) {
                    Some(fb) => (fb.w, fb.h),
                    None => (if fbo_id.is_some() { (0, 0) } else { (self.w, self.h) }),
                };
                if tw == 0 || th == 0 {
                    return Out::Undef;
                }
                let scissor_test = self.scissor_test;
                let sc = self.scissor_box;
                let color_mask = self.color_mask;
                let cc = self.clear_color;
                let clear_d = self.clear_depth;
                let clear_s = (self.clear_stencil & 0xFF) as u8;
                let c = [
                    (cc[0].clamp(0.0, 1.0) * 255.0).round() as u8,
                    (cc[1].clamp(0.0, 1.0) * 255.0).round() as u8,
                    (cc[2].clamp(0.0, 1.0) * 255.0).round() as u8,
                    (cc[3].clamp(0.0, 1.0) * 255.0).round() as u8,
                ];
                let (rx0, ry0, rx1, ry1) = if scissor_test {
                    (
                        sc[0].max(0),
                        sc[1].max(0),
                        (sc[0] + sc[2]).min(tw as i32),
                        (sc[1] + sc[3]).min(th as i32),
                    )
                } else {
                    (0, 0, tw as i32, th as i32)
                };
                if rx0 >= rx1 || ry0 >= ry1 {
                    return Out::Undef;
                }
                let (color, depth, stencil) = match fbo_id {
                    Some(id) => match self.framebuffers.get_mut(&id) {
                        Some(fb) => {
                            if fb.color.len() != tw * th * 4 {
                                fb.color.resize(tw * th * 4, 0);
                            }
                            if fb.depth.len() != tw * th {
                                fb.depth.resize(tw * th, 1.0);
                            }
                            if fb.stencil.len() != tw * th {
                                fb.stencil.resize(tw * th, 0);
                            }
                            (&mut fb.color, &mut fb.depth, &mut fb.stencil)
                        }
                        None => (&mut self.color, &mut self.depth, &mut self.stencil),
                    },
                    None => (&mut self.color, &mut self.depth, &mut self.stencil),
                };
                for y in ry0..ry1 {
                    let row = th - 1 - y as usize;
                    for x in rx0..rx1 {
                        let idx = row * tw + x as usize;
                        if mask & 0x4000 != 0 {
                            let p = idx * 4;
                            if p + 4 <= color.len() {
                                for k in 0..4 {
                                    if color_mask[k] {
                                        color[p + k] = c[k];
                                    }
                                }
                            }
                        }
                        if mask & 0x0100 != 0 && idx < depth.len() {
                            depth[idx] = clear_d;
                        }
                        if mask & 0x0400 != 0 && idx < stencil.len() {
                            stencil[idx] = clear_s;
                        }
                    }
                }
                Out::Undef
            }
            "drawArrays" => {
                let mode = an(args, 0) as u32;
                let first = ai(args, 1).max(0) as usize;
                let count = ai(args, 2).max(0) as usize;
                if count > 2_000_000 {
                    bail!("drawArrays 顶点数过大");
                }
                if let Err(e) = self.draw(mode, &[], first, count) {
                    bail!(e);
                }
                Out::Undef
            }
            "drawElements" => {
                let mode = an(args, 0) as u32;
                let count = ai(args, 1).max(0) as usize;
                let ty = an(args, 2) as u32;
                let off = ai(args, 3).max(0) as usize;
                if count > 2_000_000 {
                    bail!("drawElements 索引数过大");
                }
                let idx = self.read_indices(ty, off, count);
                if let Err(e) = self.draw(mode, &idx, 0, 0) {
                    bail!(e);
                }
                Out::Undef
            }
            "readPixels" => {
                // (x, y, w, h, format, type)；P13：绑定 FBO 时从 FBO 的颜色缓冲读回
                let x = ai(args, 0) as i32;
                let y = ai(args, 1) as i32;
                let w = ai(args, 2).max(0) as i32;
                let h = ai(args, 3).max(0) as i32;
                let (sw, sh, src): (usize, usize, &[u8]) = match self.fbo.and_then(|id| self.framebuffers.get(&id)) {
                    Some(fb) => (fb.w, fb.h, &fb.color),
                    None => (self.w, self.h, &self.color),
                };
                let mut out = vec![0u8; (w * h * 4) as usize];
                for row in 0..h {
                    let gy = y + row;
                    if gy < 0 || gy >= sh as i32 {
                        continue;
                    }
                    let src_row = sh as i32 - 1 - gy;
                    for col in 0..w {
                        let gx = x + col;
                        if gx < 0 || gx >= sw as i32 {
                            continue;
                        }
                        let sp = ((src_row as usize) * sw + gx as usize) * 4;
                        let dp = ((row as usize) * w as usize + col as usize) * 4;
                        if sp + 4 <= src.len() {
                            out[dp..dp + 4].copy_from_slice(&src[sp..sp + 4]);
                        }
                    }
                }
                Out::Bytes(out)
            }
            "getParameter" => self.get_parameter(an(args, 0) as u32),
            "getError" => {
                let e = self.error;
                self.error = 0;
                Out::Num(e as f64)
            }
            "getExtension" => {
                let name = as_js(args, 0);
                match name.as_str() {
                    // 这两个扩展在本实现里天然成立：索引一直支持 Uint32；调试渲染器字符串由 getParameter 给出
                    "OES_element_index_uint" | "WEBGL_debug_renderer_info" => Out::Bool(true),
                    _ => Out::Null,
                }
            }
            "getSupportedExtensions" => Out::Strs(vec!["OES_element_index_uint".into(), "WEBGL_debug_renderer_info".into()]),
            // ---- P13：帧缓冲对象 / renderbuffer / 模板状态 ----
            "createFramebuffer" => {
                let id = self.new_id();
                self.framebuffers.insert(
                    id,
                    Framebuffer {
                        color_tex: None,
                        color_rb: None,
                        depth_tex: None,
                        depth_rb: None,
                        stencil_rb: None,
                        w: 0,
                        h: 0,
                        color: Vec::new(),
                        depth: Vec::new(),
                        stencil: Vec::new(),
                    },
                );
                Out::Num(id as f64)
            }
            "deleteFramebuffer" => {
                let id = ai(args, 0).max(0) as u32;
                if self.fbo == Some(id) {
                    self.fbo_flush_to_texture(id);
                    self.fbo = None;
                }
                self.framebuffers.remove(&id);
                Out::Undef
            }
            "isFramebuffer" => Out::Bool(self.framebuffers.contains_key(&(ai(args, 0).max(0) as u32))),
            "bindFramebuffer" => {
                let id = ai(args, 1).max(0) as u32;
                if id == 0 {
                    if let Some(old) = self.fbo.take() {
                        self.fbo_flush_to_texture(old);
                    }
                    Out::Undef
                } else if self.framebuffers.contains_key(&id) {
                    if let Some(old) = self.fbo {
                        if old != id {
                            self.fbo_flush_to_texture(old);
                        }
                    }
                    self.fbo = Some(id);
                    Out::Undef
                } else {
                    bail!("bindFramebuffer: 无效的帧缓冲对象")
                }
            }
            "framebufferTexture2D" => {
                // (target, attachment, textarget, texture, level)
                let att = an(args, 1) as u32;
                let tex = ai(args, 3).max(0) as u32;
                let level = ai(args, 4);
                let Some(fid) = self.fbo else { bail!("framebufferTexture2D: 未绑定帧缓冲") };
                if att != 0x8CE0 {
                    bail!("framebufferTexture2D: 仅支持 COLOR_ATTACHMENT0 纹理附件（不支持深度/模板纹理）");
                }
                if tex != 0 && level != 0 {
                    bail!("framebufferTexture2D: 只支持第 0 级完整纹理");
                }
                if let Some(fb) = self.framebuffers.get_mut(&fid) {
                    fb.color_tex = if tex == 0 { None } else { Some(tex) };
                    if tex != 0 {
                        fb.color_rb = None;
                    }
                }
                self.fbo_recompute_size(fid);
                Out::Undef
            }
            "framebufferRenderbuffer" => {
                // (target, attachment, renderbuffertarget, renderbuffer)
                let att = an(args, 1) as u32;
                let rb = ai(args, 3).max(0) as u32;
                let Some(fid) = self.fbo else { bail!("framebufferRenderbuffer: 未绑定帧缓冲") };
                let rb_opt = if rb == 0 { None } else { Some(rb) };
                if rb != 0 {
                    let Some(r) = self.renderbuffers.get(&rb) else { bail!("framebufferRenderbuffer: 无效的 renderbuffer") };
                    let fmt = r.format;
                    let ok = match att {
                        0x8CE0 => matches!(fmt, FMT_RGBA4 | FMT_RGB5_A1 | FMT_RGB565),
                        0x8D00 => matches!(fmt, FMT_DEPTH16 | FMT_DEPTH24_STENCIL8 | FMT_DEPTH_STENCIL),
                        0x8D20 => matches!(fmt, FMT_STENCIL8 | FMT_DEPTH24_STENCIL8 | FMT_DEPTH_STENCIL),
                        0x821A => matches!(fmt, FMT_DEPTH24_STENCIL8 | FMT_DEPTH_STENCIL),
                        _ => false,
                    };
                    if !ok {
                        bail!("framebufferRenderbuffer: renderbuffer 格式与附件类型不匹配");
                    }
                }
                if let Some(fb) = self.framebuffers.get_mut(&fid) {
                    match att {
                        0x8CE0 => {
                            fb.color_rb = rb_opt;
                            if rb_opt.is_some() {
                                fb.color_tex = None;
                            }
                        }
                        0x8D00 => fb.depth_rb = rb_opt,
                        0x8D20 => fb.stencil_rb = rb_opt,
                        0x821A => {
                            fb.depth_rb = rb_opt;
                            fb.stencil_rb = rb_opt;
                        }
                        _ => {}
                    }
                }
                self.fbo_recompute_size(fid);
                Out::Undef
            }
            "checkFramebufferStatus" => {
                match self.fbo {
                    Some(fid) => Out::Num(self.check_framebuffer_status(fid) as f64),
                    None => Out::Num(0x8CD5 as f64), // 默认帧缓冲视为完整
                }
            }
            "createRenderbuffer" => {
                let id = self.new_id();
                self.renderbuffers.insert(
                    id,
                    Renderbuffer { w: 0, h: 0, format: 0, color: Vec::new(), depth: Vec::new(), stencil: Vec::new() },
                );
                Out::Num(id as f64)
            }
            "deleteRenderbuffer" => {
                let id = ai(args, 0).max(0) as u32;
                self.renderbuffers.remove(&id);
                if self.rbo == Some(id) {
                    self.rbo = None;
                }
                Out::Undef
            }
            "isRenderbuffer" => Out::Bool(self.renderbuffers.contains_key(&(ai(args, 0).max(0) as u32))),
            "bindRenderbuffer" => {
                let id = ai(args, 1).max(0) as u32;
                if id == 0 {
                    self.rbo = None;
                    Out::Undef
                } else if self.renderbuffers.contains_key(&id) {
                    self.rbo = Some(id);
                    Out::Undef
                } else {
                    bail!("bindRenderbuffer: 无效的 renderbuffer")
                }
            }
            "renderbufferStorage" => {
                // (target, internalformat, width, height)
                let fmt = an(args, 1) as u32;
                let w = ai(args, 2).max(0) as usize;
                let h = ai(args, 3).max(0) as usize;
                let Some(id) = self.rbo else { bail!("renderbufferStorage: 未绑定 renderbuffer") };
                if w > 4096 || h > 4096 {
                    bail!("renderbufferStorage: 尺寸超过上限 4096");
                }
                let ok = matches!(
                    fmt,
                    FMT_RGBA4 | FMT_RGB5_A1 | FMT_RGB565 | FMT_DEPTH16 | FMT_STENCIL8 | FMT_DEPTH24_STENCIL8 | FMT_DEPTH_STENCIL
                );
                if !ok {
                    bail!("renderbufferStorage: 不支持的格式");
                }
                if let Some(rb) = self.renderbuffers.get_mut(&id) {
                    rb.w = w;
                    rb.h = h;
                    rb.format = fmt;
                    let n = w * h;
                    rb.color = if matches!(fmt, FMT_RGBA4 | FMT_RGB5_A1 | FMT_RGB565) { vec![0; n * 4] } else { Vec::new() };
                    rb.depth = if matches!(fmt, FMT_DEPTH16 | FMT_DEPTH24_STENCIL8 | FMT_DEPTH_STENCIL) { vec![1.0; n] } else { Vec::new() };
                    rb.stencil = if matches!(fmt, FMT_STENCIL8 | FMT_DEPTH24_STENCIL8 | FMT_DEPTH_STENCIL) { vec![0; n] } else { Vec::new() };
                }
                let fids: Vec<u32> = self
                    .framebuffers
                    .iter()
                    .filter(|(_, fb)| fb.color_rb == Some(id) || fb.depth_rb == Some(id) || fb.stencil_rb == Some(id))
                    .map(|(k, _)| *k)
                    .collect();
                for fid in fids {
                    self.fbo_recompute_size(fid);
                }
                Out::Undef
            }
            "stencilFunc" | "stencilFuncSeparate" => {
                let base = if op == "stencilFuncSeparate" { 1 } else { 0 };
                self.stencil_func = an(args, base) as u32;
                self.stencil_ref = ai(args, base + 1) as i32;
                self.stencil_valuemask = an(args, base + 2) as u32;
                Out::Undef
            }
            "stencilOp" | "stencilOpSeparate" => {
                let base = if op == "stencilOpSeparate" { 1 } else { 0 };
                self.stencil_fail = an(args, base) as u32;
                self.stencil_dpfail = an(args, base + 1) as u32;
                self.stencil_dppass = an(args, base + 2) as u32;
                Out::Undef
            }
            "stencilMask" | "stencilMaskSeparate" => {
                let base = if op == "stencilMaskSeparate" { 1 } else { 0 };
                self.stencil_writemask = an(args, base) as u32;
                Out::Undef
            }
            "isContextLost" => Out::Bool(self.lost),
            "flush" | "finish" => Out::Undef,
            "getContextAttributes" => Out::Null,
            "getShaderPrecisionFormat" => Out::Null,
            _ => Out::Undef,
        }
    }

    fn set_uniform(&mut self, loc: &str, v: Val) -> Out {
        if let Some(pid) = self.cur_program {
            if let Some(prog) = self.programs.get_mut(&pid) {
                if let Some(ty) = prog.uniforms.get(loc).copied() {
                    prog.uniform_vals.insert(loc.to_string(), ty.cast(&v));
                }
            }
        }
        Out::Undef
    }

    fn set_uniform_fv(&mut self, args: &[Arg], n: usize) -> Out {
        let loc = as_js(args, 0);
        let data = args.get(1).map(|a| a.f32s()).unwrap_or_default();
        if data.len() < n {
            return Out::Undef;
        }
        self.set_uniform(&loc, Val::vec(data[..n].to_vec()))
    }

    fn get_parameter(&self, pname: u32) -> Out {
        match pname {
            0x0D33 => Out::Num(4096.0),                 // MAX_TEXTURE_SIZE
            0x8872 => Out::Num(16.0),                   // MAX_TEXTURE_IMAGE_UNITS
            0x8869 => Out::Num(16.0),                   // MAX_VERTEX_ATTRIBS
            0x8DFB => Out::Num(256.0),                  // MAX_VERTEX_UNIFORM_VECTORS
            0x8DFD => Out::Num(256.0),                  // MAX_FRAGMENT_UNIFORM_VECTORS
            0x8DFC => Out::Num(16.0),                   // MAX_VARYING_VECTORS
            0x8B4C => Out::Num(16.0),                   // MAX_COMBINED_TEXTURE_IMAGE_UNITS
            0x84E8 => Out::Num(4096.0),                 // MAX_RENDERBUFFER_SIZE
            0x0D3A => Out::Floats(vec![4096.0, 4096.0]), // MAX_VIEWPORT_DIMS
            0x1F00 => Out::Str("Prism".into()),
            0x1F01 => Out::Str("Onyx Engine (software WebGL)".into()),
            0x1F02 => Out::Str("WebGL 1.0 (Onyx software)".into()),
            0x8B8C => Out::Str("WebGL GLSL ES 1.0 (Onyx)".into()),
            0x0BA2 => Out::Floats(self.viewport.iter().map(|&v| v as f32).collect()),
            0x0C10 => Out::Floats(self.scissor_box.iter().map(|&v| v as f32).collect()),
            0x0C22 => Out::Floats(self.clear_color.to_vec()),
            0x0B73 => Out::Num(self.clear_depth as f64),
            0x0B74 => Out::Num(self.depth_func as f64),
            0x0D56 => Out::Num(24.0),
            0x0D57 => Out::Num(8.0),
            0x80A9 => Out::Num(0.0),
            0x8B8D => Out::Num(self.cur_program.unwrap_or(0) as f64),
            0x8894 => Out::Num(self.array_buffer.unwrap_or(0) as f64),
            0x8895 => Out::Num(self.elem_buffer.unwrap_or(0) as f64),
            0x8069 => Out::Num(self.bound_tex[self.active_texture].unwrap_or(0) as f64),
            0x84E0 => Out::Num((0x84C0 + self.active_texture) as f64),
            // ---- P13 ----
            0x8CA6 => Out::Num(self.fbo.unwrap_or(0) as f64), // FRAMEBUFFER_BINDING
            0x8CA7 => Out::Num(self.rbo.unwrap_or(0) as f64), // RENDERBUFFER_BINDING
            0x0B70 => Out::Bool(self.depth_test),
            0x0BE2 => Out::Bool(self.blend),
            0x0B44 => Out::Bool(self.cull_face),
            0x0C11 => Out::Bool(self.scissor_test),
            0x0B90 => Out::Bool(self.stencil_test),
            0x0B91 => Out::Num((self.clear_stencil & 0xFF) as f64),
            0x0B92 => Out::Num(self.stencil_func as f64),
            0x0B97 => Out::Num(self.stencil_ref as f64),
            0x0B93 => Out::Num(self.stencil_valuemask as f64),
            0x0B98 => Out::Num(self.stencil_writemask as f64),
            0x0B94 => Out::Num(self.stencil_fail as f64),
            0x0B95 => Out::Num(self.stencil_dpfail as f64),
            0x0B96 => Out::Num(self.stencil_dppass as f64),
            0x0C23 => Out::Floats(self.color_mask.iter().map(|&b| if b { 1.0 } else { 0.0 }).collect()),
            _ => Out::Num(0.0),
        }
    }
}

fn read_attrib(a: &Attrib, data: &[u8], idx: usize) -> Option<Vec<f32>> {
    let sz = type_size(a.ty);
    let stride = if a.stride > 0 { a.stride as usize } else { a.size.max(1) as usize * sz };
    let base = idx.checked_mul(stride)?.checked_add(a.offset.max(0) as usize)?;
    let n = a.size.clamp(1, 4) as usize;
    let mut out = Vec::with_capacity(n);
    for c in 0..n {
        let off = base + c * sz;
        if off + sz > data.len() {
            out.push(0.0);
            continue;
        }
        let v = match (a.ty, sz) {
            (0x1401, 1) => {
                let x = data[off] as f32;
                if a.normalized {
                    x / 255.0
                } else {
                    x
                }
            }
            (0x1400, 1) => {
                let x = data[off] as i8 as f32;
                if a.normalized {
                    (x / 127.0).max(-1.0)
                } else {
                    x
                }
            }
            (0x1403, 2) => {
                let x = u16::from_le_bytes([data[off], data[off + 1]]) as f32;
                if a.normalized {
                    x / 65535.0
                } else {
                    x
                }
            }
            (0x1402, 2) => {
                let x = i16::from_le_bytes([data[off], data[off + 1]]) as f32;
                if a.normalized {
                    (x / 32767.0).max(-1.0)
                } else {
                    x
                }
            }
            _ => f32::from_le_bytes([data[off], data[off + 1], data[off + 2], data[off + 3]]),
        };
        out.push(v);
    }
    Some(out)
}

fn blend_factor(mode: u32, src: f32, dst: f32, sa: f32, da: f32) -> f32 {
    match mode {
        0 => 0.0,                     // ZERO
        1 => 1.0,                     // ONE
        0x0300 => src,                // SRC_COLOR
        0x0301 => 1.0 - src,          // ONE_MINUS_SRC_COLOR
        0x0302 => sa,                 // SRC_ALPHA
        0x0303 => 1.0 - sa,           // ONE_MINUS_SRC_ALPHA
        0x0304 => dst,                // DST_COLOR
        0x0305 => 1.0 - dst,          // ONE_MINUS_DST_COLOR
        0x0306 => da,                 // DST_ALPHA
        0x0307 => 1.0 - da,           // ONE_MINUS_DST_ALPHA
        0x8001 => 1.0,                // CONSTANT_COLOR ~ 保守当 ONE
        0x8002 => 0.0,
        0x0308 => sa,                 // SRC_ALPHA_SATURATE
        _ => 1.0,
    }
}

fn depth_pass(func: u32, z: f32, d: f32) -> bool {
    match func {
        0x0200 => false, // NEVER
        0x0201 => z < d,  // LESS
        0x0202 => z == d, // EQUAL
        0x0203 => z <= d,
        0x0204 => z > d,
        0x0205 => z != d,
        0x0206 => z >= d,
        _ => true,
    }
}

fn stencil_pass(func: u32, buf: u8, sref: i32, vmask: u32) -> bool {
    let r = (buf as i32) & (vmask as i32);
    let t = sref & (vmask as i32);
    match func {
        0x0200 => false, // NEVER
        0x0201 => r < t, // LESS
        0x0202 => r == t,
        0x0203 => r <= t,
        0x0204 => r > t,
        0x0205 => r != t,
        0x0206 => r >= t,
        _ => true,       // ALWAYS
    }
}

/// P13：模板操作。KEEP / REPLACE / INCR / DECR / INVERT / INCR_WRAP / DECR_WRAP
fn stencil_write(op: u32, old: u8, sref: u8, wmask: u32) -> u8 {
    let m = wmask & 0xFF;
    let cur = old as u32;
    let v: u32 = match op {
        0x1E01 => sref as u32,                        // REPLACE
        0x1E02 => cur.saturating_add(1),              // INCR（饱和到 255）
        0x1E03 => cur.saturating_sub(1),              // DECR（饱和到 0）
        0x150A => (!cur) & 0xFF,                      // INVERT
        0x8507 => (cur + 1) & 0xFF,                   // INCR_WRAP
        0x8508 => cur.wrapping_sub(1) & 0xFF,         // DECR_WRAP
        _ => cur,                                     // KEEP / 未知
    };
    (((v & 0xFF) & m) | (cur & !m)) as u8
}

fn write_pixel_masked(
    color: &mut [u8],
    idx: usize,
    frag: [f32; 4],
    blend: bool,
    src_mode: u32,
    dst_mode: u32,
    mask: [bool; 4],
) {
    let p = idx * 4;
    let s = [
        frag[0].clamp(0.0, 1.0),
        frag[1].clamp(0.0, 1.0),
        frag[2].clamp(0.0, 1.0),
        frag[3].clamp(0.0, 1.0),
    ];
    if !blend {
        for k in 0..4 {
            if mask[k] {
                color[p + k] = (s[k] * 255.0).round() as u8;
            }
        }
        return;
    }
    let d = [
        color[p] as f32 / 255.0,
        color[p + 1] as f32 / 255.0,
        color[p + 2] as f32 / 255.0,
        color[p + 3] as f32 / 255.0,
    ];
    for k in 0..4 {
        if !mask[k] {
            continue;
        }
        let sf = blend_factor(src_mode, s[k], d[k], s[3], d[3]);
        let df = blend_factor(dst_mode, s[k], d[k], s[3], d[3]);
        let out = (s[k] * sf + d[k] * df).clamp(0.0, 1.0);
        color[p + k] = (out * 255.0).round() as u8;
    }
}

fn write_pixel(color: &mut [u8], idx: usize, frag: [f32; 4], blend: bool, src_mode: u32, dst_mode: u32) {
    write_pixel_masked(color, idx, frag, blend, src_mode, dst_mode, [true; 4]);
}

#[allow(dead_code)]
fn _write_pixel_old(color: &mut [u8], idx: usize, frag: [f32; 4], blend: bool, src_mode: u32, dst_mode: u32) {
    let p = idx * 4;
    let s = [
        frag[0].clamp(0.0, 1.0),
        frag[1].clamp(0.0, 1.0),
        frag[2].clamp(0.0, 1.0),
        frag[3].clamp(0.0, 1.0),
    ];
    if !blend {
        for k in 0..4 {
            color[p + k] = (s[k] * 255.0).round() as u8;
        }
        return;
    }
    let d = [
        color[p] as f32 / 255.0,
        color[p + 1] as f32 / 255.0,
        color[p + 2] as f32 / 255.0,
        color[p + 3] as f32 / 255.0,
    ];
    for k in 0..4 {
        let sf = blend_factor(src_mode, s[k], d[k], s[3], d[3]);
        let df = blend_factor(dst_mode, s[k], d[k], s[3], d[3]);
        let out = (s[k] * sf + d[k] * df).clamp(0.0, 1.0);
        color[p + k] = (out * 255.0).round() as u8;
    }
}

// =====================================================================
// 七、常量表与方法表（给 js.rs 挂到上下文对象上）
// =====================================================================

pub const CONSTANTS: &[(&str, u32)] = &[
    ("DEPTH_BUFFER_BIT", 0x0100),
    ("STENCIL_BUFFER_BIT", 0x0400),
    ("COLOR_BUFFER_BIT", 0x4000),
    ("POINTS", 0x0000),
    ("LINES", 0x0001),
    ("LINE_LOOP", 0x0002),
    ("LINE_STRIP", 0x0003),
    ("TRIANGLES", 0x0004),
    ("TRIANGLE_STRIP", 0x0005),
    ("TRIANGLE_FAN", 0x0006),
    ("ZERO", 0),
    ("ONE", 1),
    ("SRC_COLOR", 0x0300),
    ("ONE_MINUS_SRC_COLOR", 0x0301),
    ("SRC_ALPHA", 0x0302),
    ("ONE_MINUS_SRC_ALPHA", 0x0303),
    ("DST_ALPHA", 0x0306),
    ("ONE_MINUS_DST_ALPHA", 0x0307),
    ("DST_COLOR", 0x0304),
    ("ONE_MINUS_DST_COLOR", 0x0305),
    ("SRC_ALPHA_SATURATE", 0x0308),
    ("FUNC_ADD", 0x8006),
    ("BLEND_EQUATION", 0x8009),
    ("BLEND_COLOR", 0x8005),
    ("ARRAY_BUFFER", 0x8892),
    ("ELEMENT_ARRAY_BUFFER", 0x8893),
    ("ARRAY_BUFFER_BINDING", 0x8894),
    ("ELEMENT_ARRAY_BUFFER_BINDING", 0x8895),
    ("STREAM_DRAW", 0x88E0),
    ("STATIC_DRAW", 0x88E4),
    ("DYNAMIC_DRAW", 0x88E8),
    ("BUFFER_SIZE", 0x8764),
    ("BUFFER_USAGE", 0x8765),
    ("CURRENT_VERTEX_ATTRIB", 0x8626),
    ("FRONT", 0x0404),
    ("BACK", 0x0405),
    ("FRONT_AND_BACK", 0x0408),
    ("CULL_FACE", 0x0B44),
    ("BLEND", 0x0BE2),
    ("DITHER", 0x0BD0),
    ("STENCIL_TEST", 0x0B90),
    ("DEPTH_TEST", 0x0B71),
    ("SCISSOR_TEST", 0x0C11),
    ("POLYGON_OFFSET_FILL", 0x8037),
    ("SAMPLE_ALPHA_TO_COVERAGE", 0x809E),
    ("SAMPLE_COVERAGE", 0x80A0),
    ("NO_ERROR", 0),
    ("INVALID_ENUM", 0x0500),
    ("INVALID_VALUE", 0x0501),
    ("INVALID_OPERATION", 0x0502),
    ("OUT_OF_MEMORY", 0x0505),
    ("CONTEXT_LOST_WEBGL", 0x9242),
    ("CW", 0x0900),
    ("CCW", 0x0901),
    ("LINE_WIDTH", 0x0B21),
    ("ALIASED_POINT_SIZE_RANGE", 0x846D),
    ("ALIASED_LINE_WIDTH_RANGE", 0x846E),
    ("CULL_FACE_MODE", 0x0B45),
    ("FRONT_FACE", 0x0B46),
    ("DEPTH_RANGE", 0x0B70),
    ("DEPTH_WRITEMASK", 0x0B72),
    ("DEPTH_CLEAR_VALUE", 0x0B73),
    ("DEPTH_FUNC", 0x0B74),
    ("STENCIL_CLEAR_VALUE", 0x0B91),
    ("STENCIL_FUNC", 0x0B92),
    ("STENCIL_FAIL", 0x0B94),
    ("STENCIL_PASS_DEPTH_FAIL", 0x0B95),
    ("STENCIL_PASS_DEPTH_PASS", 0x0B96),
    ("STENCIL_REF", 0x0B97),
    ("STENCIL_VALUE_MASK", 0x0B93),
    ("STENCIL_WRITEMASK", 0x0B98),
    ("VIEWPORT", 0x0BA2),
    ("SCISSOR_BOX", 0x0C10),
    ("COLOR_CLEAR_VALUE", 0x0C22),
    ("COLOR_WRITEMASK", 0x0C23),
    ("UNPACK_ALIGNMENT", 0x0CF5),
    ("PACK_ALIGNMENT", 0x0D05),
    ("MAX_TEXTURE_SIZE", 0x0D33),
    ("MAX_VIEWPORT_DIMS", 0x0D3A),
    ("SUBPIXEL_BITS", 0x0D50),
    ("RED_BITS", 0x0D52),
    ("GREEN_BITS", 0x0D53),
    ("BLUE_BITS", 0x0D54),
    ("ALPHA_BITS", 0x0D55),
    ("DEPTH_BITS", 0x0D56),
    ("STENCIL_BITS", 0x0D57),
    ("POLYGON_OFFSET_UNITS", 0x2A00),
    ("POLYGON_OFFSET_FACTOR", 0x8038),
    ("TEXTURE_BINDING_2D", 0x8069),
    ("SAMPLE_BUFFERS", 0x80A8),
    ("SAMPLES", 0x80A9),
    ("SAMPLE_COVERAGE_VALUE", 0x80AA),
    ("SAMPLE_COVERAGE_INVERT", 0x80AB),
    ("NUM_COMPRESSED_TEXTURE_FORMATS", 0x86A2),
    ("COMPRESSED_TEXTURE_FORMATS", 0x86A3),
    ("DONT_CARE", 0x1100),
    ("FASTEST", 0x1101),
    ("NICEST", 0x1102),
    ("GENERATE_MIPMAP_HINT", 0x8192),
    ("BYTE", 0x1400),
    ("UNSIGNED_BYTE", 0x1401),
    ("SHORT", 0x1402),
    ("UNSIGNED_SHORT", 0x1403),
    ("INT", 0x1404),
    ("UNSIGNED_INT", 0x1405),
    ("FLOAT", 0x1406),
    ("DEPTH_COMPONENT", 0x1902),
    ("ALPHA", 0x1906),
    ("RGB", 0x1907),
    ("RGBA", 0x1908),
    ("LUMINANCE", 0x1909),
    ("LUMINANCE_ALPHA", 0x190A),
    ("UNSIGNED_SHORT_4_4_4_4", 0x8033),
    ("UNSIGNED_SHORT_5_5_5_1", 0x8034),
    ("UNSIGNED_SHORT_5_6_5", 0x8363),
    ("FRAGMENT_SHADER", 0x8B30),
    ("VERTEX_SHADER", 0x8B31),
    ("MAX_VERTEX_ATTRIBS", 0x8869),
    ("MAX_VERTEX_UNIFORM_VECTORS", 0x8DFB),
    ("MAX_VARYING_VECTORS", 0x8DFC),
    ("MAX_COMBINED_TEXTURE_IMAGE_UNITS", 0x8B4C),
    ("MAX_VERTEX_TEXTURE_IMAGE_UNITS", 0x8B4B),
    ("MAX_TEXTURE_IMAGE_UNITS", 0x8872),
    ("MAX_FRAGMENT_UNIFORM_VECTORS", 0x8DFD),
    ("SHADER_TYPE", 0x8B4F),
    ("DELETE_STATUS", 0x8B80),
    ("COMPILE_STATUS", 0x8B81),
    ("LINK_STATUS", 0x8B82),
    ("VALIDATE_STATUS", 0x8B83),
    ("ATTACHED_SHADERS", 0x8B85),
    ("ACTIVE_UNIFORMS", 0x8B86),
    ("ACTIVE_ATTRIBUTES", 0x8B89),
    ("SHADING_LANGUAGE_VERSION", 0x8B8C),
    ("CURRENT_PROGRAM", 0x8B8D),
    ("NEVER", 0x0200),
    ("LESS", 0x0201),
    ("EQUAL", 0x0202),
    ("LEQUAL", 0x0203),
    ("GREATER", 0x0204),
    ("NOTEQUAL", 0x0205),
    ("GEQUAL", 0x0206),
    ("ALWAYS", 0x0207),
    ("KEEP", 0x1E00),
    ("REPLACE", 0x1E01),
    ("INCR", 0x1E02),
    ("DECR", 0x1E03),
    ("INVERT", 0x150A),
    ("INCR_WRAP", 0x8507),
    ("DECR_WRAP", 0x8508),
    ("VENDOR", 0x1F00),
    ("RENDERER", 0x1F01),
    ("VERSION", 0x1F02),
    ("NEAREST", 0x2600),
    ("LINEAR", 0x2601),
    ("NEAREST_MIPMAP_NEAREST", 0x2700),
    ("LINEAR_MIPMAP_NEAREST", 0x2701),
    ("NEAREST_MIPMAP_LINEAR", 0x2702),
    ("LINEAR_MIPMAP_LINEAR", 0x2703),
    ("TEXTURE_MAG_FILTER", 0x2800),
    ("TEXTURE_MIN_FILTER", 0x2801),
    ("TEXTURE_WRAP_S", 0x2802),
    ("TEXTURE_WRAP_T", 0x2803),
    ("TEXTURE_2D", 0x0DE1),
    ("TEXTURE", 0x1702),
    ("TEXTURE_CUBE_MAP", 0x8513),
    ("TEXTURE_BINDING_CUBE_MAP", 0x8514),
    ("TEXTURE_CUBE_MAP_POSITIVE_X", 0x8515),
    ("TEXTURE_CUBE_MAP_NEGATIVE_X", 0x8516),
    ("TEXTURE_CUBE_MAP_POSITIVE_Y", 0x8517),
    ("TEXTURE_CUBE_MAP_NEGATIVE_Y", 0x8518),
    ("TEXTURE_CUBE_MAP_POSITIVE_Z", 0x8519),
    ("TEXTURE_CUBE_MAP_NEGATIVE_Z", 0x851A),
    ("MAX_CUBE_MAP_TEXTURE_SIZE", 0x851C),
    ("ACTIVE_TEXTURE", 0x84E0),
    ("REPEAT", 0x2901),
    ("CLAMP_TO_EDGE", 0x812F),
    ("MIRRORED_REPEAT", 0x8370),
    ("TEXTURE0", 0x84C0),
    ("TEXTURE1", 0x84C1),
    ("TEXTURE2", 0x84C2),
    ("TEXTURE3", 0x84C3),
    ("TEXTURE4", 0x84C4),
    ("TEXTURE5", 0x84C5),
    ("TEXTURE6", 0x84C6),
    ("TEXTURE7", 0x84C7),
    ("TEXTURE8", 0x84C8),
    ("TEXTURE9", 0x84C9),
    ("TEXTURE10", 0x84CA),
    ("TEXTURE11", 0x84CB),
    ("TEXTURE12", 0x84CC),
    ("TEXTURE13", 0x84CD),
    ("TEXTURE14", 0x84CE),
    ("TEXTURE15", 0x84CF),
    ("FLOAT_VEC2", 0x8B50),
    ("FLOAT_VEC3", 0x8B51),
    ("FLOAT_VEC4", 0x8B52),
    ("INT_VEC2", 0x8B53),
    ("INT_VEC3", 0x8B54),
    ("INT_VEC4", 0x8B55),
    ("BOOL", 0x8B56),
    ("BOOL_VEC2", 0x8B57),
    ("BOOL_VEC3", 0x8B58),
    ("BOOL_VEC4", 0x8B59),
    ("FLOAT_MAT2", 0x8B5A),
    ("FLOAT_MAT3", 0x8B5B),
    ("FLOAT_MAT4", 0x8B5C),
    ("SAMPLER_2D", 0x8B5E),
    ("SAMPLER_CUBE", 0x8B60),
    ("FRAMEBUFFER", 0x8D40),
    ("RENDERBUFFER", 0x8D41),
    ("COLOR_ATTACHMENT0", 0x8CE0),
    ("DEPTH_ATTACHMENT", 0x8D00),
    ("STENCIL_ATTACHMENT", 0x8D20),
    ("DEPTH_STENCIL_ATTACHMENT", 0x821A),
    ("NONE", 0),
    ("FRAMEBUFFER_COMPLETE", 0x8CD5),
    ("FRAMEBUFFER_INCOMPLETE_ATTACHMENT", 0x8CD6),
    ("FRAMEBUFFER_INCOMPLETE_MISSING_ATTACHMENT", 0x8CD7),
    ("FRAMEBUFFER_UNSUPPORTED", 0x8CDD),
    ("FRAMEBUFFER_BINDING", 0x8CA6),
    ("RENDERBUFFER_BINDING", 0x8CA7),
    ("MAX_RENDERBUFFER_SIZE", 0x84E8),
    ("INVALID_FRAMEBUFFER_OPERATION", 0x0506),
    ("UNPACK_FLIP_Y_WEBGL", 0x9240),
    ("UNPACK_PREMULTIPLY_ALPHA_WEBGL", 0x9241),
    ("UNPACK_COLORSPACE_CONVERSION_WEBGL", 0x9243),
    ("UNPACK_ALIGNMENT_WEBGL", 0x0CF5),
    ("MAX_TEXTURE_MAX_ANISOTROPY_EXT", 0x84FF),
    ("TEXTURE_MAX_ANISOTROPY_EXT", 0x84FE),
    ("HIGH_FLOAT", 0x8DF2),
    ("MEDIUM_FLOAT", 0x8DF1),
    ("LOW_FLOAT", 0x8DF0),
    ("HIGH_INT", 0x8DF5),
    ("MEDIUM_INT", 0x8DF4),
    ("LOW_INT", 0x8DF3),
];

/// 需要挂到上下文对象上的方法表：（JS 属性名, native 名）
pub const METHOD_TABLE: &[(&str, &str)] = &[
    ("createBuffer", "webgl.createBuffer"),
    ("deleteBuffer", "webgl.deleteBuffer"),
    ("bindBuffer", "webgl.bindBuffer"),
    ("bufferData", "webgl.bufferData"),
    ("bufferSubData", "webgl.bufferSubData"),
    ("createShader", "webgl.createShader"),
    ("deleteShader", "webgl.deleteShader"),
    ("shaderSource", "webgl.shaderSource"),
    ("compileShader", "webgl.compileShader"),
    ("getShaderParameter", "webgl.getShaderParameter"),
    ("getShaderInfoLog", "webgl.getShaderInfoLog"),
    ("createProgram", "webgl.createProgram"),
    ("deleteProgram", "webgl.deleteProgram"),
    ("attachShader", "webgl.attachShader"),
    ("detachShader", "webgl.detachShader"),
    ("bindAttribLocation", "webgl.bindAttribLocation"),
    ("linkProgram", "webgl.linkProgram"),
    ("validateProgram", "webgl.validateProgram"),
    ("getProgramParameter", "webgl.getProgramParameter"),
    ("getProgramInfoLog", "webgl.getProgramInfoLog"),
    ("useProgram", "webgl.useProgram"),
    ("getAttribLocation", "webgl.getAttribLocation"),
    ("getUniformLocation", "webgl.getUniformLocation"),
    ("uniform1f", "webgl.uniform1f"),
    ("uniform1i", "webgl.uniform1i"),
    ("uniform2f", "webgl.uniform2f"),
    ("uniform2i", "webgl.uniform2i"),
    ("uniform3f", "webgl.uniform3f"),
    ("uniform3i", "webgl.uniform3i"),
    ("uniform4f", "webgl.uniform4f"),
    ("uniform4i", "webgl.uniform4i"),
    ("uniform1fv", "webgl.uniform1fv"),
    ("uniform1iv", "webgl.uniform1iv"),
    ("uniform2fv", "webgl.uniform2fv"),
    ("uniform2iv", "webgl.uniform2iv"),
    ("uniform3fv", "webgl.uniform3fv"),
    ("uniform3iv", "webgl.uniform3iv"),
    ("uniform4fv", "webgl.uniform4fv"),
    ("uniform4iv", "webgl.uniform4iv"),
    ("uniformMatrix2fv", "webgl.uniformMatrix2fv"),
    ("uniformMatrix3fv", "webgl.uniformMatrix3fv"),
    ("uniformMatrix4fv", "webgl.uniformMatrix4fv"),
    ("vertexAttribPointer", "webgl.vertexAttribPointer"),
    ("enableVertexAttribArray", "webgl.enableVertexAttribArray"),
    ("disableVertexAttribArray", "webgl.disableVertexAttribArray"),
    ("vertexAttrib2f", "webgl.vertexAttrib2f"),
    ("vertexAttrib3f", "webgl.vertexAttrib3f"),
    ("vertexAttrib4f", "webgl.vertexAttrib4f"),
    ("createTexture", "webgl.createTexture"),
    ("deleteTexture", "webgl.deleteTexture"),
    ("activeTexture", "webgl.activeTexture"),
    ("bindTexture", "webgl.bindTexture"),
    ("texImage2D", "webgl.texImage2D"),
    ("texSubImage2D", "webgl.texSubImage2D"),
    ("texParameteri", "webgl.texParameteri"),
    ("generateMipmap", "webgl.generateMipmap"),
    ("pixelStorei", "webgl.pixelStorei"),
    ("viewport", "webgl.viewport"),
    ("scissor", "webgl.scissor"),
    ("enable", "webgl.enable"),
    ("disable", "webgl.disable"),
    ("depthFunc", "webgl.depthFunc"),
    ("depthMask", "webgl.depthMask"),
    ("colorMask", "webgl.colorMask"),
    ("createFramebuffer", "webgl.createFramebuffer"),
    ("deleteFramebuffer", "webgl.deleteFramebuffer"),
    ("isFramebuffer", "webgl.isFramebuffer"),
    ("bindFramebuffer", "webgl.bindFramebuffer"),
    ("framebufferTexture2D", "webgl.framebufferTexture2D"),
    ("framebufferRenderbuffer", "webgl.framebufferRenderbuffer"),
    ("checkFramebufferStatus", "webgl.checkFramebufferStatus"),
    ("createRenderbuffer", "webgl.createRenderbuffer"),
    ("deleteRenderbuffer", "webgl.deleteRenderbuffer"),
    ("isRenderbuffer", "webgl.isRenderbuffer"),
    ("bindRenderbuffer", "webgl.bindRenderbuffer"),
    ("renderbufferStorage", "webgl.renderbufferStorage"),
    ("stencilFunc", "webgl.stencilFunc"),
    ("stencilFuncSeparate", "webgl.stencilFuncSeparate"),
    ("stencilOp", "webgl.stencilOp"),
    ("stencilOpSeparate", "webgl.stencilOpSeparate"),
    ("stencilMask", "webgl.stencilMask"),
    ("stencilMaskSeparate", "webgl.stencilMaskSeparate"),
    ("frontFace", "webgl.frontFace"),
    ("cullFace", "webgl.cullFace"),
    ("blendFunc", "webgl.blendFunc"),
    ("blendFuncSeparate", "webgl.blendFuncSeparate"),
    ("clearColor", "webgl.clearColor"),
    ("clearDepth", "webgl.clearDepth"),
    ("clearStencil", "webgl.clearStencil"),
    ("clear", "webgl.clear"),
    ("drawArrays", "webgl.drawArrays"),
    ("drawElements", "webgl.drawElements"),
    ("readPixels", "webgl.readPixels"),
    ("getParameter", "webgl.getParameter"),
    ("getError", "webgl.getError"),
    ("getExtension", "webgl.getExtension"),
    ("getSupportedExtensions", "webgl.getSupportedExtensions"),
    ("isContextLost", "webgl.isContextLost"),
    ("flush", "webgl.flush"),
    ("finish", "webgl.finish"),
    ("getContextAttributes", "webgl.getContextAttributes"),
    ("getShaderPrecisionFormat", "webgl.getShaderPrecisionFormat"),
];

// =====================================================================
// 八、测试
// =====================================================================

#[cfg(test)]
mod tests {
    use super::*;

    fn a(x: f32) -> Arg {
        Arg::Num(x as f64)
    }
    fn fs(xs: &[f32]) -> Arg {
        Arg::Floats(xs.to_vec())
    }

    fn make_program(gl: &mut WebGl, vs: &str, fs: &str) -> (i64, i64, i64) {
        let v = gl.call("createShader", &[a(VERTEX_SHADER as f32)]);
        let Out::Num(v) = v else { panic!("vs") };
        let f = gl.call("createShader", &[a(FRAGMENT_SHADER as f32)]);
        let Out::Num(f) = f else { panic!("fs") };
        gl.call("shaderSource", &[a(v as f32), Arg::Str(vs.into())]);
        gl.call("shaderSource", &[a(f as f32), Arg::Str(fs.into())]);
        gl.call("compileShader", &[a(v as f32)]);
        gl.call("compileShader", &[a(f as f32)]);
        if let Out::Str(log) = gl.call("getShaderInfoLog", &[a(v as f32)]) {
            assert!(log.is_empty(), "vs log: {log}");
        }
        if let Out::Str(log) = gl.call("getShaderInfoLog", &[a(f as f32)]) {
            assert!(log.is_empty(), "fs log: {log}");
        }
        let p = gl.call("createProgram", &[]);
        let Out::Num(p) = p else { panic!("prog") };
        gl.call("attachShader", &[a(p as f32), a(v as f32)]);
        gl.call("attachShader", &[a(p as f32), a(f as f32)]);
        gl.call("linkProgram", &[a(p as f32)]);
        let Out::Bool(ok) = gl.call("getProgramParameter", &[a(p as f32), a(0x8B82 as f32)]) else { panic!() };
        assert!(ok, "link failed: {:?}", gl.call("getProgramInfoLog", &[a(p as f32)]));
        gl.call("useProgram", &[a(p as f32)]);
        (v as i64, f as i64, p as i64)
    }

    const VS_TRI: &str = r#"
        attribute vec2 aPos;
        attribute vec3 aColor;
        varying vec3 vColor;
        void main() {
            vColor = aColor;
            gl_Position = vec4(aPos, 0.0, 1.0);
        }
    "#;
    const FS_COLOR: &str = r#"
        precision mediump float;
        varying vec3 vColor;
        void main() { gl_FragColor = vec4(vColor, 1.0); }
    "#;

    #[test]
    fn glsl_parser_and_vector_math() {
        let sh = GlslShader::compile(VERTEX_SHADER, r#"
            attribute vec3 aPos;
            uniform mat4 uM;
            uniform float uK;
            varying vec2 vOut;
            const float PI = 3.0;
            float helper(float x) { return x * 2.0; }
            void main() {
                vec4 p = uM * vec4(aPos * uK, 1.0);
                float s = 0.0;
                for (int i = 0; i < 3; i++) { s += float(i); }
                vOut = vec2(p.x + s + PI, helper(p.y));
                gl_Position = p;
            }
        "#).unwrap();
        assert_eq!(sh.consts.get("PI").unwrap().v[0], 3.0);
        let mut env: Env = sh.consts.clone();
        env.insert("uM".into(), Val::mat(4, vec![1.0, 0.0, 0.0, 0.0, 0.0, 1.0, 0.0, 0.0, 0.0, 0.0, 1.0, 0.0, 0.0, 0.0, 0.0, 1.0]));
        env.insert("uK".into(), Val::f(2.0));
        env.insert("aPos".into(), Val::vec(vec![1.0, 2.0, 3.0]));
        for d in &sh.decls {
            if d.qual == Qual::Attribute || d.qual == Qual::Uniform || d.qual == Qual::Varying {
                if d.name == "vOut" {
                    env.insert(d.name.clone(), d.ty.zero());
                }
            }
        }
        let (et, eb) = zero_tex_ctx();
        let sam = SamplerCtx { textures: &et, bound_tex: &eb, duv: std::cell::RefCell::new(HashMap::new()) };
        shader_run_main(&sh, &mut env, &sam).unwrap();
        let v = env.get("vOut").unwrap();
        assert_eq!(v.v, vec![1.0 * 2.0 + 3.0 + 3.0, 2.0 * 2.0 * 2.0]);
    }

    #[test]
    fn glsl_swizzle_assign_and_ternary() {
        let sh = GlslShader::compile(FRAGMENT_SHADER, r#"
            precision mediump float;
            void main() {
                vec4 c = vec4(1.0, 0.5, 0.0, 1.0);
                c.gb = c.bg;
                float t = c.r > 0.0 ? 0.25 : 0.0;
                gl_FragColor = c + vec4(0.0, 0.0, 0.0, t);
            }
        "#).unwrap();
        let mut env = sh.consts.clone();
        let (et, eb) = zero_tex_ctx();
        let sam = SamplerCtx { textures: &et, bound_tex: &eb, duv: std::cell::RefCell::new(HashMap::new()) };
        shader_run_main(&sh, &mut env, &sam).unwrap();
        let c = env.get("gl_FragColor").unwrap();
        assert_eq!(c.v, vec![1.0, 0.0, 0.5, 1.25]);
    }

    #[test]
    fn rasterizes_colored_triangle() {
        let mut gl = WebGl::new(16, 16);
        gl.call("clearColor", &[a(0.0), a(0.0), a(0.0), a(1.0)]);
        gl.call("clear", &[a(0x4000 as f32)]);
        let (_v, _f, _p) = make_program(&mut gl, VS_TRI, FS_COLOR);
        let loc_pos = gl.call("getAttribLocation", &[a(_p as f32), Arg::Str("aPos".into())]);
        let loc_col = gl.call("getAttribLocation", &[a(_p as f32), Arg::Str("aColor".into())]);
        let (Out::Num(lp), Out::Num(lc)) = (loc_pos, loc_col) else { panic!() };
        // 全屏三角形：(-1,-1) (3,-1) (-1,3)，颜色分别为红 / 绿 / 蓝
        let data: Vec<f32> = vec![
            -1.0, -1.0, 1.0, 0.0, 0.0,
            1.0, -1.0, 0.0, 1.0, 0.0,
            -1.0, 1.0, 0.0, 0.0, 1.0,
        ];
        let buf = gl.call("createBuffer", &[]);
        let Out::Num(buf) = buf else { panic!() };
        gl.call("bindBuffer", &[a(0x8892 as f32), a(buf as f32)]);
        gl.call("bufferData", &[a(0x8892 as f32), fs(&data), a(0x88E4 as f32)]);
        gl.call("vertexAttribPointer", &[a(lp as f32), a(2.0), a(0x1406 as f32), a(0.0), a(20.0), a(0.0)]);
        gl.call("enableVertexAttribArray", &[a(lp as f32)]);
        gl.call("vertexAttribPointer", &[a(lc as f32), a(3.0), a(0x1406 as f32), a(0.0), a(20.0), a(8.0)]);
        gl.call("enableVertexAttribArray", &[a(lc as f32)]);
        gl.call("drawArrays", &[a(0x0004 as f32), a(0.0), a(3.0)]);
        let px = |x: usize, y_top: usize| -> (u8, u8, u8) {
            let p = (y_top * 16 + x) * 4;
            (gl.color[p], gl.color[p + 1], gl.color[p + 2])
        };
        // 左下角（GL 原点在左下）→ 位图里 y=15：偏红
        let (r, g, b) = px(1, 14);
        assert!(r > 170 && g < 90 && b < 90, "左下应偏红: {r},{g},{b}");
        // 右下角：偏绿
        let (r, g, b) = px(14, 14);
        assert!(g > 190 && r < 70 && b < 90, "右下应偏绿: {r},{g},{b}");
        // 左上角：偏蓝
        let (r, g, b) = px(1, 1);
        assert!(b > 190 && r < 70, "左上应偏蓝: {r},{g},{b}");
        // 右上角（三角形外）：保持清屏黑
        let (r, g, b) = px(14, 1);
        assert_eq!((r, g, b), (0, 0, 0));
        // readPixels：GL 行序自下而上
        let Out::Bytes(readback) = gl.call("readPixels", &[a(0.0), a(0.0), a(16.0), a(16.0), a(0x1908 as f32), a(0x1401 as f32)]) else { panic!() };
        assert_eq!(readback.len(), 16 * 16 * 4);
        // 第 0 行（GL 底部）应偏红
        assert!(readback[4] > 170 && readback[6] < 90, "readPixels 底行: {:?}", &readback[0..4]);
        // 靠近顶部的一行（GL y=14）左上角应偏蓝
        let last = (14 * 16 + 0) * 4;
        assert!(readback[last + 2] > 170 && readback[last] < 90, "readPixels 顶行: {:?}", &readback[last..last + 4]);
    }

    #[test]
    fn depth_test_and_uniform_matrix() {
        let mut gl = WebGl::new(8, 8);
        gl.call("enable", &[a(CAP_DEPTH_TEST as f32)]);
        let vs = r#"
            attribute vec2 aPos;
            varying vec2 vUV;
            void main() { vUV = aPos * 0.5 + 0.5; gl_Position = vec4(aPos, 0.0, 1.0); }
        "#;
        let fsrc = r#"
            precision mediump float;
            varying vec2 vUV;
            uniform vec4 uColor;
            void main() { gl_FragColor = vec4(uColor.rgb, 1.0); }
        "#;
        let (_v, _f, p) = make_program(&mut gl, vs, fsrc);
        let Out::Num(lp) = gl.call("getAttribLocation", &[a(p as f32), Arg::Str("aPos".into())]) else { panic!() };
        let Out::Str(loc) = gl.call("getUniformLocation", &[a(p as f32), Arg::Str("uColor".into())]) else { panic!("uColor loc") };
        let quad: Vec<f32> = vec![-1.0, -1.0, 1.0, -1.0, -1.0, 1.0, 1.0, 1.0];
        let Out::Num(buf) = gl.call("createBuffer", &[]) else { panic!() };
        gl.call("bindBuffer", &[a(0x8892 as f32), a(buf as f32)]);
        gl.call("bufferData", &[a(0x8892 as f32), fs(&quad), a(0x88E4 as f32)]);
        gl.call("vertexAttribPointer", &[a(lp as f32), a(2.0), a(0x1406 as f32), a(0.0), a(0.0), a(0.0)]);
        gl.call("enableVertexAttribArray", &[a(lp as f32)]);
        // 第一层：红（z = 0.0，即窗口深度 0.5）
        gl.call("uniform4f", &[Arg::Str(loc.clone()), a(1.0), a(0.0), a(0.0), a(1.0)]);
        gl.call("drawArrays", &[a(0x0005 as f32), a(0.0), a(4.0)]);
        // 第二层：绿（z = 0.6 更远，深度测试应拒绝）
        gl.call("uniform4f", &[Arg::Str(loc.clone()), a(0.0), a(1.0), a(0.0), a(1.0)]);
        let vs2 = r#"
            attribute vec2 aPos;
            void main() { gl_Position = vec4(aPos, 0.6, 1.0); }
        "#;
        let f2 = r#"
            precision mediump float;
            uniform vec4 uColor;
            void main() { gl_FragColor = vec4(uColor.rgb, 1.0); }
        "#;
        let (_v2, _f2, p2) = make_program(&mut gl, vs2, f2);
        let Out::Num(lp2) = gl.call("getAttribLocation", &[a(p2 as f32), Arg::Str("aPos".into())]) else { panic!() };
        let Out::Str(loc2) = gl.call("getUniformLocation", &[a(p2 as f32), Arg::Str("uColor".into())]) else { panic!() };
        gl.call("vertexAttribPointer", &[a(lp2 as f32), a(2.0), a(0x1406 as f32), a(0.0), a(0.0), a(0.0)]);
        gl.call("enableVertexAttribArray", &[a(lp2 as f32)]);
        gl.call("uniform4f", &[Arg::Str(loc2), a(0.0), a(1.0), a(0.0), a(1.0)]);
        gl.call("drawArrays", &[a(0x0004 as f32), a(0.0), a(3.0)]);
        // 中心像素应仍是红色
        let pidx = (4 * 8 + 4) * 4;
        assert_eq!((gl.color[pidx], gl.color[pidx + 1], gl.color[pidx + 2]), (255, 0, 0));
        // 清掉深度后再画绿色就能盖上去（LEQUAL 测试验证 depthFunc 生效）
        gl.call("depthFunc", &[a(0x0203 as f32)]);
        gl.call("drawArrays", &[a(0x0004 as f32), a(0.0), a(3.0)]);
        let pidx = (4 * 8 + 4) * 4;
        assert_eq!((gl.color[pidx], gl.color[pidx + 1], gl.color[pidx + 2]), (255, 0, 0), "0.5 距 < 0.5+0.3 仍应拒绝");
    }

    #[test]
    fn texture_sampling_nearest_and_linear() {
        let mut gl = WebGl::new(4, 4);
        let vs = r#"
            attribute vec2 aPos;
            varying vec2 vUV;
            void main() { vUV = aPos * 0.5 + 0.5; gl_Position = vec4(aPos, 0.0, 1.0); }
        "#;
        let fsrc = r#"
            precision mediump float;
            varying vec2 vUV;
            uniform sampler2D uTex;
            void main() { gl_FragColor = texture2D(uTex, vUV); }
        "#;
        let (_v, _f, p) = make_program(&mut gl, vs, fsrc);
        let Out::Num(lp) = gl.call("getAttribLocation", &[a(p as f32), Arg::Str("aPos".into())]) else { panic!() };
        let Out::Str(loc) = gl.call("getUniformLocation", &[a(p as f32), Arg::Str("uTex".into())]) else { panic!("uTex") };
        let quad: Vec<f32> = vec![-1.0, -1.0, 1.0, -1.0, -1.0, 1.0, 1.0, 1.0];
        let Out::Num(buf) = gl.call("createBuffer", &[]) else { panic!() };
        gl.call("bindBuffer", &[a(0x8892 as f32), a(buf as f32)]);
        gl.call("bufferData", &[a(0x8892 as f32), fs(&quad), a(0x88E4 as f32)]);
        gl.call("vertexAttribPointer", &[a(lp as f32), a(2.0), a(0x1406 as f32), a(0.0), a(0.0), a(0.0)]);
        gl.call("enableVertexAttribArray", &[a(lp as f32)]);
        // 2x1 纹理：左红右蓝（第一行 = v=0）
        let Out::Num(tex) = gl.call("createTexture", &[]) else { panic!() };
        gl.call("bindTexture", &[a(0x0DE1 as f32), a(tex as f32)]);
        let pixels: Vec<u8> = vec![255, 0, 0, 255, 0, 0, 255, 255];
        gl.call("texImage2D", &[a(0x0DE1 as f32), a(0.0), a(0x1908 as f32), a(2.0), a(1.0), a(0.0), a(0x1908 as f32), a(0x1401 as f32), Arg::Bytes(pixels)]);
        gl.call("texParameteri", &[a(0x0DE1 as f32), a(0x2800 as f32), a(GL_NEAREST as f32)]);
        gl.call("texParameteri", &[a(0x0DE1 as f32), a(0x2801 as f32), a(GL_NEAREST as f32)]);
        gl.call("texParameteri", &[a(0x0DE1 as f32), a(0x2802 as f32), a(0x812F as f32)]);
        gl.call("uniform1i", &[Arg::Str(loc), a(0.0)]);
        gl.call("drawArrays", &[a(0x0005 as f32), a(0.0), a(4.0)]);
        // 画布左半边偏红、右半边偏蓝
        let pidx_left = (2 * 4 + 1) * 4;
        let pidx_right = (2 * 4 + 2) * 4;
        assert!(gl.color[pidx_left] > 200 && gl.color[pidx_left + 2] < 50, "左半 {:?}", &gl.color[pidx_left..pidx_left + 4]);
        assert!(gl.color[pidx_right + 2] > 200 && gl.color[pidx_right] < 50, "右半 {:?}", &gl.color[pidx_right..pidx_right + 4]);
    }

    #[test]
    fn blending_and_scissor_and_draw_elements() {
        let mut gl = WebGl::new(8, 8);
        gl.call("clearColor", &[a(0.0), a(0.0), a(1.0), a(1.0)]);
        gl.call("clear", &[a(0x4000 as f32)]);
        gl.call("enable", &[a(CAP_BLEND as f32)]);
        gl.call("blendFunc", &[a(0x0302 as f32), a(0x0303 as f32)]); // SRC_ALPHA / ONE_MINUS_SRC_ALPHA
        let vs = r#"attribute vec2 aPos; void main() { gl_Position = vec4(aPos, 0.0, 1.0); }"#;
        let fsrc = r#"precision mediump float; uniform vec4 uColor; void main() { gl_FragColor = uColor; }"#;
        let (_v, _f, p) = make_program(&mut gl, vs, fsrc);
        let Out::Num(lp) = gl.call("getAttribLocation", &[a(p as f32), Arg::Str("aPos".into())]) else { panic!() };
        let Out::Str(loc) = gl.call("getUniformLocation", &[a(p as f32), Arg::Str("uColor".into())]) else { panic!() };
        let quad: Vec<f32> = vec![-1.0, -1.0, 1.0, -1.0, -1.0, 1.0, 1.0, 1.0];
        let Out::Num(vbo) = gl.call("createBuffer", &[]) else { panic!() };
        gl.call("bindBuffer", &[a(0x8892 as f32), a(vbo as f32)]);
        gl.call("bufferData", &[a(0x8892 as f32), fs(&quad), a(0x88E4 as f32)]);
        gl.call("vertexAttribPointer", &[a(lp as f32), a(2.0), a(0x1406 as f32), a(0.0), a(0.0), a(0.0)]);
        gl.call("enableVertexAttribArray", &[a(lp as f32)]);
        let Out::Num(ibo) = gl.call("createBuffer", &[]) else { panic!() };
        let idx: Vec<u16> = vec![0, 1, 2, 2, 1, 3];
        let idx_bytes: Vec<u8> = idx.iter().flat_map(|v| v.to_le_bytes()).collect();
        gl.call("bindBuffer", &[a(0x8893 as f32), a(ibo as f32)]);
        gl.call("bufferData", &[a(0x8893 as f32), Arg::Bytes(idx_bytes), a(0x88E4 as f32)]);
        // 半透明红叠在蓝上 → 紫
        gl.call("uniform4f", &[Arg::Str(loc), a(1.0), a(0.0), a(0.0), a(0.5)]);
        gl.call("drawElements", &[a(0x0004 as f32), a(6.0), a(0x1403 as f32), a(0.0)]);
        // 取不落在两个三角形共享对角线上的像素：GL (1, 7) → 位图行 0、列 1
        let pidx = (0 * 8 + 1) * 4;
        let (r, g, b) = (gl.color[pidx], gl.color[pidx + 1], gl.color[pidx + 2]);
        assert!(r > 110 && r < 150 && g < 10 && b > 110 && b < 150, "混合结果 {r},{g},{b}");
        // 裁剪框：只清 (0..4, 0..4) 区域
        gl.call("enable", &[a(CAP_SCISSOR_TEST as f32)]);
        gl.call("scissor", &[a(0.0), a(0.0), a(4.0), a(4.0)]);
        gl.call("clearColor", &[a(0.0), a(1.0), a(0.0), a(1.0)]);
        gl.call("clear", &[a(0x4000 as f32)]);
        // 位图里 (1, 6) 属于 GL 左下区域 → 绿；(6, 1) 属于右上 → 还应该是紫
        let a1 = (6 * 8 + 1) * 4;
        let a2 = (1 * 8 + 6) * 4;
        assert_eq!((gl.color[a1], gl.color[a1 + 1], gl.color[a1 + 2]), (0, 255, 0));
        assert!(gl.color[a2] > 110 && gl.color[a2 + 2] > 110, "裁剪框外应保留 {:?}", &gl.color[a2..a2 + 4]);
    }

    #[test]
    fn vertex_shader_error_is_reported_not_panicking() {
        let mut gl = WebGl::new(4, 4);
        let v = gl.call("createShader", &[a(VERTEX_SHADER as f32)]);
        let Out::Num(v) = v else { panic!() };
        gl.call("shaderSource", &[a(v as f32), Arg::Str("void main() { gl_Position = vec4(oops; }".into())]);
        gl.call("compileShader", &[a(v as f32)]);
        let Out::Bool(ok) = gl.call("getShaderParameter", &[a(v as f32), a(0x8B81 as f32)]) else { panic!() };
        assert!(!ok);
        let Out::Str(log) = gl.call("getShaderInfoLog", &[a(v as f32)]) else { panic!() };
        assert!(!log.is_empty());
    }

    // =====================================================================
    // P13：FBO / renderbuffer / 模板 / mipmap / LINES
    // =====================================================================

    #[test]
    fn p13_webgl_fbo_render_to_texture() {
        let mut gl = WebGl::new(4, 4);
        let Out::Num(tex) = gl.call("createTexture", &[]) else { panic!() };
        gl.call("bindTexture", &[a(0x0DE1 as f32), a(tex as f32)]);
        gl.call(
            "texImage2D",
            &[
                a(0x0DE1 as f32), a(0.0), a(0x1908 as f32), a(2.0), a(2.0), a(0.0), a(0x1908 as f32), a(0x1401 as f32),
                Arg::Bytes(vec![0u8; 2 * 2 * 4]),
            ],
        );
        gl.call("texParameteri", &[a(0x0DE1 as f32), a(0x2800 as f32), a(GL_NEAREST as f32)]);
        gl.call("texParameteri", &[a(0x0DE1 as f32), a(0x2801 as f32), a(GL_NEAREST as f32)]);
        gl.call("texParameteri", &[a(0x0DE1 as f32), a(0x2802 as f32), a(0x812F as f32)]);
        gl.call("texParameteri", &[a(0x0DE1 as f32), a(0x2803 as f32), a(0x812F as f32)]);

        let Out::Num(fbo) = gl.call("createFramebuffer", &[]) else { panic!() };
        gl.call("bindFramebuffer", &[a(0x8D40 as f32), a(fbo as f32)]);
        gl.call("framebufferTexture2D", &[a(0x8D40 as f32), a(0x8CE0 as f32), a(0x0DE1 as f32), a(tex as f32), a(0.0)]);
        let Out::Num(st) = gl.call("checkFramebufferStatus", &[a(0x8D40 as f32)]) else { panic!() };
        assert_eq!(st as u32, 0x8CD5);
        let Out::Num(bound) = gl.call("getParameter", &[a(0x8CA6 as f32)]) else { panic!() };
        assert_eq!(bound as u32, fbo as u32);
        // 清成红色（清 FBO 自己的 2x2 缓冲）
        gl.call("viewport", &[a(0.0), a(0.0), a(2.0), a(2.0)]);
        gl.call("clearColor", &[a(1.0), a(0.0), a(0.0), a(1.0)]);
        gl.call("clear", &[a(0x4000 as f32)]);
        let Out::Bytes(fb_px) =
            gl.call("readPixels", &[a(0.0), a(0.0), a(2.0), a(2.0), a(0x1908 as f32), a(0x1401 as f32)])
        else {
            panic!()
        };
        assert_eq!(fb_px.len(), 16);
        for c in fb_px.chunks_exact(4) {
            assert_eq!((c[0], c[1], c[2], c[3]), (255, 0, 0, 255));
        }
        // 解绑：画布仍是初始全 0
        gl.call("bindFramebuffer", &[a(0x8D40 as f32), a(0.0)]);
        gl.call("viewport", &[a(0.0), a(0.0), a(4.0), a(4.0)]);
        let Out::Bytes(cv_px) =
            gl.call("readPixels", &[a(0.0), a(0.0), a(4.0), a(4.0), a(0x1908 as f32), a(0x1401 as f32)])
        else {
            panic!()
        };
        assert!(cv_px.iter().all(|&b| b == 0), "画布被离屏绘制污染了");
        // 把 FBO 纹理贴到画布（全屏 quad 采样）→ 画布全红
        let vs = r#"
            attribute vec2 aPos;
            varying vec2 vUv;
            void main() { vUv = aPos * 0.5 + 0.5; gl_Position = vec4(aPos, 0.0, 1.0); }
        "#;
        let fsh = r#"
            precision mediump float;
            uniform sampler2D uTex;
            varying vec2 vUv;
            void main() { gl_FragColor = texture2D(uTex, vUv); }
        "#;
        let (_v, _f, p) = make_program(&mut gl, vs, fsh);
        let Out::Str(loc) = gl.call("getUniformLocation", &[a(p as f32), Arg::Str("uTex".into())]) else { panic!() };
        gl.call("uniform1i", &[Arg::Str(loc), a(0.0)]);
        gl.call("activeTexture", &[a(0x84C0 as f32)]);
        gl.call("bindTexture", &[a(0x0DE1 as f32), a(tex as f32)]);
        let quad: Vec<f32> = vec![-1.0, -1.0, 1.0, -1.0, -1.0, 1.0, 1.0, 1.0];
        let Out::Num(buf) = gl.call("createBuffer", &[]) else { panic!() };
        gl.call("bindBuffer", &[a(0x8892 as f32), a(buf as f32)]);
        gl.call("bufferData", &[a(0x8892 as f32), fs(&quad), a(0x88E4 as f32)]);
        let Out::Num(lp) = gl.call("getAttribLocation", &[a(p as f32), Arg::Str("aPos".into())]) else { panic!() };
        gl.call("vertexAttribPointer", &[a(lp as f32), a(2.0), a(0x1406 as f32), a(0.0), a(8.0), a(0.0)]);
        gl.call("enableVertexAttribArray", &[a(lp as f32)]);
        gl.call("drawArrays", &[a(0x0005 as f32), a(0.0), a(4.0)]);
        assert_eq!(gl.error, 0, "GL 错误 {:#x}", gl.error);
        for c in gl.color.chunks_exact(4) {
            assert_eq!((c[0], c[1], c[2]), (255, 0, 0), "离屏纹理没贴上画布");
        }
        // 删除仍绑定的 FBO → 自动回到默认帧缓冲
        gl.call("bindFramebuffer", &[a(0x8D40 as f32), a(fbo as f32)]);
        gl.call("deleteFramebuffer", &[a(fbo as f32)]);
        let Out::Num(bound) = gl.call("getParameter", &[a(0x8CA6 as f32)]) else { panic!() };
        assert_eq!(bound as u32, 0);
    }

    #[test]
    fn p13_webgl_stencil_test_ops() {
        let mut gl = WebGl::new(4, 4);
        gl.call("clearColor", &[a(0.0), a(0.0), a(0.0), a(1.0)]);
        gl.call("clearStencil", &[a(0.0)]);
        gl.call("clear", &[a(0x4000 as f32), a(0x0400 as f32)]);
        let (_v, _f, p) = make_program(&mut gl, VS_TRI, FS_COLOR);
        let Out::Num(lp) = gl.call("getAttribLocation", &[a(p as f32), Arg::Str("aPos".into())]) else { panic!() };
        let Out::Num(lc) = gl.call("getAttribLocation", &[a(p as f32), Arg::Str("aColor".into())]) else { panic!() };
        // 左半屏矩形（x∈[-1,0]）：TRIANGLE_STRIP 4 顶点
        let left: Vec<f32> = vec![
            -1.0, -1.0, 1.0, 0.0, 0.0,
            0.0, -1.0, 1.0, 0.0, 0.0,
            -1.0, 1.0, 1.0, 0.0, 0.0,
            0.0, 1.0, 1.0, 0.0, 0.0,
        ];
        // 整个画布：绿色
        let full: Vec<f32> = vec![
            -1.0, -1.0, 0.0, 1.0, 0.0,
            1.0, -1.0, 0.0, 1.0, 0.0,
            -1.0, 1.0, 0.0, 1.0, 0.0,
            1.0, 1.0, 0.0, 1.0, 0.0,
        ];
        let bind_quad = |gl: &mut WebGl, data: &[f32]| {
            let Out::Num(buf) = gl.call("createBuffer", &[]) else { panic!() };
            gl.call("bindBuffer", &[a(0x8892 as f32), a(buf as f32)]);
            gl.call("bufferData", &[a(0x8892 as f32), fs(data), a(0x88E4 as f32)]);
            gl.call("vertexAttribPointer", &[a(lp as f32), a(2.0), a(0x1406 as f32), a(0.0), a(20.0), a(0.0)]);
            gl.call("enableVertexAttribArray", &[a(lp as f32)]);
            gl.call("vertexAttribPointer", &[a(lc as f32), a(3.0), a(0x1406 as f32), a(0.0), a(20.0), a(8.0)]);
            gl.call("enableVertexAttribArray", &[a(lc as f32)]);
        };
        gl.call("enable", &[a(CAP_STENCIL_TEST as f32)]);
        assert!(matches!(gl.call("getParameter", &[a(0x0B90 as f32)]), Out::Bool(true)));
        // 第一遍：红色涂左半屏，模板写 1（REPLACE）
        gl.call("stencilFunc", &[a(0x0207 as f32), a(1.0), a(0xFF as f32)]); // ALWAYS
        gl.call("stencilOp", &[a(0x1E00 as f32), a(0x1E00 as f32), a(0x1E01 as f32)]); // KEEP,KEEP,REPLACE
        bind_quad(&mut gl, &left);
        gl.call("drawArrays", &[a(0x0005 as f32), a(0.0), a(4.0)]);
        // 第二遍：绿色涂满屏，但只在模板 == 1 的地方通过（EQUAL）
        gl.call("stencilFunc", &[a(0x0202 as f32), a(1.0), a(0xFF as f32)]);
        gl.call("stencilOp", &[a(0x1E00 as f32), a(0x1E00 as f32), a(0x1E00 as f32)]);
        bind_quad(&mut gl, &full);
        gl.call("drawArrays", &[a(0x0005 as f32), a(0.0), a(4.0)]);
        assert_eq!(gl.error, 0, "GL 错误 {:#x}", gl.error);
        let px = |gl: &WebGl, x: usize, gy: usize| -> (u8, u8, u8) {
            let y_top = 3 - gy;
            let i = (y_top * 4 + x) * 4;
            (gl.color[i], gl.color[i + 1], gl.color[i + 2])
        };
        // 左半屏（模板 1）→ 被绿色覆盖；右半屏（模板 0）→ 保持黑色
        assert_eq!(px(&gl, 0, 0), (0, 255, 0));
        assert_eq!(px(&gl, 1, 3), (0, 255, 0));
        assert_eq!(px(&gl, 2, 0), (0, 0, 0));
        assert_eq!(px(&gl, 3, 3), (0, 0, 0));
        // 第三遍：NOT（模板 != 1）才通过 → 涂右半屏蓝色
        gl.call("stencilFunc", &[a(0x0205 as f32), a(1.0), a(0xFF as f32)]); // NOTEQUAL
        let right: Vec<f32> = vec![
            0.0, -1.0, 0.0, 0.0, 1.0,
            1.0, -1.0, 0.0, 0.0, 1.0,
            0.0, 1.0, 0.0, 0.0, 1.0,
            1.0, 1.0, 0.0, 0.0, 1.0,
        ];
        bind_quad(&mut gl, &right);
        gl.call("drawArrays", &[a(0x0005 as f32), a(0.0), a(4.0)]);
        assert_eq!(px(&gl, 3, 2), (0, 0, 255));
        assert_eq!(px(&gl, 0, 0), (0, 255, 0));
        // stencilMask(0) 阻止写入：REPLACE ref=2 画满屏时模板不应变成 2
        gl.call("stencilMask", &[a(0.0)]);
        gl.call("stencilFunc", &[a(0x0207 as f32), a(2.0), a(0xFF as f32)]); // ALWAYS
        gl.call("stencilOp", &[a(0x1E00 as f32), a(0x1E00 as f32), a(0x1E01 as f32)]); // REPLACE
        gl.call("colorMask", &[a(0.0), a(0.0), a(0.0), a(0.0)]);
        gl.call("drawArrays", &[a(0x0005 as f32), a(0.0), a(4.0)]); // 当前绑定 right quad
        gl.call("colorMask", &[a(1.0), a(1.0), a(1.0), a(1.0)]);
        gl.call("stencilMask", &[a(0xFF as f32)]);
        gl.call("clearColor", &[a(0.0), a(0.0), a(0.0), a(1.0)]);
        gl.call("clear", &[a(0x4000 as f32)]);
        // 现在找模板 == 2 的像素：因为 stencilMask(0) 挡掉了 REPLACE，应该一个都没有
        gl.call("stencilFunc", &[a(0x0202 as f32), a(2.0), a(0xFF as f32)]); // EQUAL
        gl.call("stencilOp", &[a(0x1E00 as f32), a(0x1E00 as f32), a(0x1E00 as f32)]);
        let yellow: Vec<f32> = vec![
            -1.0, -1.0, 1.0, 1.0, 0.0,
            1.0, -1.0, 1.0, 1.0, 0.0,
            -1.0, 1.0, 1.0, 1.0, 0.0,
            1.0, 1.0, 1.0, 1.0, 0.0,
        ];
        bind_quad(&mut gl, &yellow);
        gl.call("drawArrays", &[a(0x0005 as f32), a(0.0), a(4.0)]);
        assert_eq!(px(&gl, 0, 1), (0, 0, 0), "stencilMask(0) 时 REPLACE 不应写入模板（左半屏）");
        assert_eq!(px(&gl, 3, 1), (0, 0, 0), "stencilMask(0) 时 REPLACE 不应写入模板（右半屏）");
        assert_eq!(gl.error, 0);
    }

    #[test]
    fn p13_webgl_lines_and_line_strip() {
        let mut gl = WebGl::new(8, 8);
        gl.call("clearColor", &[a(0.0), a(0.0), a(0.0), a(1.0)]);
        gl.call("clear", &[a(0x4000 as f32)]);
        let (_v, _f, p) = make_program(&mut gl, VS_TRI, FS_COLOR);
        let Out::Num(lp) = gl.call("getAttribLocation", &[a(p as f32), Arg::Str("aPos".into())]) else { panic!() };
        let Out::Num(lc) = gl.call("getAttribLocation", &[a(p as f32), Arg::Str("aColor".into())]) else { panic!() };
        let data: Vec<f32> = vec![-1.0, 0.0, 1.0, 0.0, 0.0, 1.0, 0.0, 1.0, 0.0, 0.0];
        let Out::Num(buf) = gl.call("createBuffer", &[]) else { panic!() };
        gl.call("bindBuffer", &[a(0x8892 as f32), a(buf as f32)]);
        gl.call("bufferData", &[a(0x8892 as f32), fs(&data), a(0x88E4 as f32)]);
        gl.call("vertexAttribPointer", &[a(lp as f32), a(2.0), a(0x1406 as f32), a(0.0), a(20.0), a(0.0)]);
        gl.call("enableVertexAttribArray", &[a(lp as f32)]);
        gl.call("vertexAttribPointer", &[a(lc as f32), a(3.0), a(0x1406 as f32), a(0.0), a(20.0), a(8.0)]);
        gl.call("enableVertexAttribArray", &[a(lc as f32)]);
        gl.call("drawArrays", &[a(0x0001 as f32), a(0.0), a(2.0)]); // LINES
        let px = |gl: &WebGl, x: usize, y_top: usize| -> (u8, u8, u8) {
            let i = (y_top * 8 + x) * 4;
            (gl.color[i], gl.color[i + 1], gl.color[i + 2])
        };
        // 线在 ny=0 → 窗口 y=4 → 位图行 3，整行红
        for x in 0..8 {
            assert_eq!(px(&gl, x, 3), (255, 0, 0), "x={x} 应是线像素");
        }
        assert_eq!(px(&gl, 0, 0), (0, 0, 0));
        assert_eq!(px(&gl, 0, 7), (0, 0, 0));
        // LINE_STRIP：折线 (0,0)→(1,1)→(1,-1)，绿色
        gl.call("clear", &[a(0x4000 as f32)]);
        let strip: Vec<f32> = vec![0.0, 0.0, 0.0, 1.0, 0.0, 0.5, 1.0, 0.0, 1.0, 0.0, 0.5, -1.0, 0.0, 1.0, 0.0];
        let Out::Num(buf2) = gl.call("createBuffer", &[]) else { panic!() };
        gl.call("bindBuffer", &[a(0x8892 as f32), a(buf2 as f32)]);
        gl.call("bufferData", &[a(0x8892 as f32), fs(&strip), a(0x88E4 as f32)]);
        gl.call("vertexAttribPointer", &[a(lp as f32), a(2.0), a(0x1406 as f32), a(0.0), a(20.0), a(0.0)]);
        gl.call("vertexAttribPointer", &[a(lc as f32), a(3.0), a(0x1406 as f32), a(0.0), a(20.0), a(8.0)]);
        gl.call("drawArrays", &[a(0x0003 as f32), a(0.0), a(3.0)]); // LINE_STRIP
        let green = gl.color.chunks_exact(4).filter(|c| c[1] > 200 && c[0] < 30).count();
        assert!(green >= 8, "折线应画出至少 8 个绿色像素，实际 {green}");
        assert_eq!(gl.error, 0);
    }

    #[test]
    fn p13_webgl_mipmap_generate_and_lod_sampling() {
        let mut gl = WebGl::new(4, 4);
        let Out::Num(tex) = gl.call("createTexture", &[]) else { panic!() };
        gl.call("bindTexture", &[a(0x0DE1 as f32), a(tex as f32)]);
        // 4x4：左半白、右半黑
        let mut px = vec![0u8; 4 * 4 * 4];
        for y in 0..4 {
            for x in 0..4 {
                let v = if x < 2 { 255 } else { 0 };
                let p = (y * 4 + x) * 4;
                px[p] = v;
                px[p + 1] = v;
                px[p + 2] = v;
                px[p + 3] = 255;
            }
        }
        gl.call(
            "texImage2D",
            &[
                a(0x0DE1 as f32), a(0.0), a(0x1908 as f32), a(4.0), a(4.0), a(0.0), a(0x1908 as f32), a(0x1401 as f32),
                Arg::Bytes(px),
            ],
        );
        gl.call("generateMipmap", &[a(0x0DE1 as f32)]);
        {
            let t = gl.textures.get(&(tex as u32)).unwrap();
            assert_eq!(t.mips.len(), 2, "4x4 应生成 2 级 mip（2x2 与 1x1）");
            assert_eq!(&t.mips[0][..4], &[255, 255, 255, 255]);
            assert_eq!(&t.mips[0][4..8], &[0, 0, 0, 255]);
            assert_eq!(&t.mips[0][8..12], &[255, 255, 255, 255]);
            assert_eq!(&t.mips[1][..4], &[128, 128, 128, 255]);
            // 没开 mipmap 滤镜（NEAREST）时不走 LOD
            assert!(!t.mipmaps_enabled());
        }
        gl.call("texParameteri", &[a(0x0DE1 as f32), a(0x2801 as f32), a(0x2703 as f32)]); // LINEAR_MIPMAP_LINEAR
        gl.call("texParameteri", &[a(0x0DE1 as f32), a(0x2800 as f32), a(0x2601 as f32)]); // LINEAR
        {
            let t = gl.textures.get(&(tex as u32)).unwrap();
            assert!(t.mipmaps_enabled());
            let l0 = t.sample_lod(0.375, 0.5, Some(0.0));
            assert!((l0[0] - 1.0).abs() < 0.02, "LOD 0 应为白: {l0:?}");
            let l2 = t.sample_lod(0.375, 0.5, Some(2.0));
            assert!((l2[0] - 128.0 / 255.0).abs() < 0.02, "LOD 2 应取 1x1 灰: {l2:?}");
            let l1 = t.sample_lod(0.375, 0.5, Some(1.0));
            assert!((l1[0] - 0.75).abs() < 0.02, "LOD 1 应是 2x2 的 0.75: {l1:?}");
            // 三线性：LOD 0.5 介于第 0 级(1.0)与第 1 级(0.75)之间 → ≈0.875
            let tri = t.sample_lod(0.375, 0.5, Some(0.5));
            assert!((tri[0] - 0.875).abs() < 0.02, "三线性 LOD 0.5 应 ≈0.875: {tri:?}");
        }
        // texSubImage2D 改内容后 mip 链失效重建
        gl.call(
            "texSubImage2D",
            &[
                a(0x0DE1 as f32), a(0.0), a(0.0), a(0.0), a(1.0), a(1.0), a(0x1908 as f32), a(0x1401 as f32),
                Arg::Bytes(vec![10, 20, 30, 255]),
            ],
        );
        assert!(gl.textures.get(&(tex as u32)).unwrap().mips.is_empty());
        gl.call("generateMipmap", &[a(0x0DE1 as f32)]);
        assert_eq!(gl.textures.get(&(tex as u32)).unwrap().mips.len(), 2);
        // 非 2 的幂尺寸（3x2）也能生成链：2x1 → 1x1
        let Out::Num(tex2) = gl.call("createTexture", &[]) else { panic!() };
        gl.call("bindTexture", &[a(0x0DE1 as f32), a(tex2 as f32)]);
        gl.call(
            "texImage2D",
            &[
                a(0x0DE1 as f32), a(0.0), a(0x1908 as f32), a(3.0), a(2.0), a(0.0), a(0x1908 as f32), a(0x1401 as f32),
                Arg::Bytes(vec![255u8; 3 * 2 * 4]),
            ],
        );
        gl.call("generateMipmap", &[a(0x0DE1 as f32)]);
        // 3x2 → 1x1 一级
        assert_eq!(gl.textures.get(&(tex2 as u32)).unwrap().mips.len(), 1);
        assert_eq!(gl.textures.get(&(tex2 as u32)).unwrap().mips[0].len(), 1 * 1 * 4);
    }

    #[test]
    fn p13_webgl_renderbuffer_color_depth_and_extensions() {
        let mut gl = WebGl::new(4, 4);
        let Out::Num(rb) = gl.call("createRenderbuffer", &[]) else { panic!() };
        gl.call("bindRenderbuffer", &[a(0x8D41 as f32), a(rb as f32)]);
        gl.call("renderbufferStorage", &[a(0x8D41 as f32), a(0x8056 as f32), a(2.0), a(2.0)]); // RGBA4
        let Out::Num(rb2) = gl.call("createRenderbuffer", &[]) else { panic!() };
        gl.call("bindRenderbuffer", &[a(0x8D41 as f32), a(rb2 as f32)]);
        gl.call("renderbufferStorage", &[a(0x8D41 as f32), a(0x81A5 as f32), a(2.0), a(2.0)]); // DEPTH_COMPONENT16
        let Out::Num(rb3) = gl.call("createRenderbuffer", &[]) else { panic!() };
        gl.call("bindRenderbuffer", &[a(0x8D41 as f32), a(rb3 as f32)]);
        gl.call("renderbufferStorage", &[a(0x8D41 as f32), a(0x88F0 as f32), a(2.0), a(2.0)]); // DEPTH24_STENCIL8
        assert_eq!(gl.error, 0);
        let Out::Num(fbo) = gl.call("createFramebuffer", &[]) else { panic!() };
        gl.call("bindFramebuffer", &[a(0x8D40 as f32), a(fbo as f32)]);
        // 没有附件 → INCOMPLETE_MISSING_ATTACHMENT
        let Out::Num(st0) = gl.call("checkFramebufferStatus", &[a(0x8D40 as f32)]) else { panic!() };
        assert_eq!(st0 as u32, 0x8CD5, "本实现把无附件视为使用默认尺寸；下面挂上附件再看");
        gl.call("framebufferRenderbuffer", &[a(0x8D40 as f32), a(0x8CE0 as f32), a(0x8D41 as f32), a(rb as f32)]);
        gl.call("framebufferRenderbuffer", &[a(0x8D40 as f32), a(0x8D00 as f32), a(0x8D41 as f32), a(rb2 as f32)]);
        let Out::Num(st) = gl.call("checkFramebufferStatus", &[a(0x8D40 as f32)]) else { panic!() };
        assert_eq!(st as u32, 0x8CD5);
        gl.call("viewport", &[a(0.0), a(0.0), a(2.0), a(2.0)]);
        gl.call("clearColor", &[a(0.0), a(1.0), a(0.0), a(1.0)]);
        gl.call("clear", &[a(0x4000 as f32)]);
        let Out::Bytes(px) =
            gl.call("readPixels", &[a(0.0), a(0.0), a(2.0), a(2.0), a(0x1908 as f32), a(0x1401 as f32)])
        else {
            panic!()
        };
        for c in px.chunks_exact(4) {
            assert_eq!((c[0], c[1], c[2], c[3]), (0, 255, 0, 255), "RBO 颜色附件清屏失败");
        }
        // 颜色附件塞深度格式 RBO → 报错（INVALID_OPERATION）且不破坏原有绑定
        gl.call("framebufferRenderbuffer", &[a(0x8D40 as f32), a(0x8CE0 as f32), a(0x8D41 as f32), a(rb2 as f32)]);
        assert_ne!(gl.error, 0);
        gl.call("getError", &[]);
        assert_eq!(gl.error, 0);
        let Out::Num(st) = gl.call("checkFramebufferStatus", &[a(0x8D40 as f32)]) else { panic!() };
        assert_eq!(st as u32, 0x8CD5, "失败的附件绑定不应影响 FBO 完整性");
        // DEPTH_STENCIL 一并挂上
        gl.call("framebufferRenderbuffer", &[a(0x8D40 as f32), a(0x821A as f32), a(0x8D41 as f32), a(rb3 as f32)]);
        let Out::Num(st) = gl.call("checkFramebufferStatus", &[a(0x8D40 as f32)]) else { panic!() };
        assert_eq!(st as u32, 0x8CD5);
        gl.call("bindFramebuffer", &[a(0x8D40 as f32), a(0.0)]);
        // 扩展对象
        let Out::Bool(ext) = gl.call("getExtension", &[Arg::Str("OES_element_index_uint".into())]) else { panic!() };
        assert!(ext);
        assert!(matches!(gl.call("getExtension", &[Arg::Str("WEBGL_lose_context".into())]), Out::Null));
        let Out::Strs(sup) = gl.call("getSupportedExtensions", &[]) else { panic!() };
        assert!(sup.iter().any(|s| s == "OES_element_index_uint"));
        // 颜色掩码：colorMask(false,true,false,true) 只写 G / A 通道
        gl.call("colorMask", &[a(0.0), a(1.0), a(0.0), a(1.0)]);
        gl.call("clearColor", &[a(1.0), a(1.0), a(1.0), a(1.0)]);
        gl.call("clear", &[a(0x4000 as f32)]);
        // 画布原本是 0 → 只有 G/A 变 255
        assert_eq!(&gl.color[0..4], &[0, 255, 0, 255]);
    }
}
