//! 极简 URL 解析与相对地址解析（不是完整的 WHATWG URL 规范，够引擎用）。

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Url {
    pub scheme: String,
    pub host: String,
    pub port: u16,
    pub path: String,
    pub query: String,
}

impl Url {
    pub fn parse(input: &str) -> Result<Url, String> {
        let s = input.trim();
        let (scheme, rest) = match s.find("://") {
            Some(i) => (s[..i].to_ascii_lowercase(), &s[i + 3..]),
            None => {
                return Err(format!("不是绝对地址（缺少 scheme）：{s}"));
            }
        };
        let default_port = match scheme.as_str() {
            "http" => 80,
            "https" => 443,
            "file" => 0,
            other => return Err(format!("不支持的协议：{other}")),
        };
        let (hostport, pathq) = match rest.find('/') {
            Some(i) => (&rest[..i], &rest[i..]),
            None => (rest, "/"),
        };
        // 去掉 userinfo
        let hostport = match hostport.rfind('@') {
            Some(i) => &hostport[i + 1..],
            None => hostport,
        };
        let (host, port) = match hostport.rfind(':') {
            Some(i) => {
                let p = &hostport[i + 1..];
                if !p.is_empty() && p.chars().all(|c| c.is_ascii_digit()) {
                    (&hostport[..i], p.parse().unwrap_or(default_port))
                } else {
                    (hostport, default_port)
                }
            }
            None => (hostport, default_port),
        };
        if host.is_empty() {
            return Err("URL 缺少主机名".into());
        }
        let pathq = strip_fragment(pathq);
        let (path, query) = match pathq.find('?') {
            Some(i) => (&pathq[..i], pathq[i + 1..].to_string()),
            None => (pathq.as_str(), String::new()),
        };
        let path = if path.is_empty() { "/".to_string() } else { encode_path(path) };
        Ok(Url {
            scheme,
            host: host.to_ascii_lowercase(),
            port,
            path,
            query: encode_query(&query),
        })
    }

    pub fn request_target(&self) -> String {
        if self.query.is_empty() {
            self.path.clone()
        } else {
            format!("{}?{}", self.path, self.query)
        }
    }

    pub fn host_header(&self) -> String {
        let default = if self.scheme == "https" { 443 } else { 80 };
        if self.port == default {
            self.host.clone()
        } else {
            format!("{}:{}", self.host, self.port)
        }
    }

    pub fn display(&self) -> String {
        let default = if self.scheme == "https" { 443 } else { 80 };
        let host = if self.port == default { self.host.clone() } else { format!("{}:{}", self.host, self.port) };
        if self.query.is_empty() {
            format!("{}://{}{}", self.scheme, host, self.path)
        } else {
            format!("{}://{}{}?{}", self.scheme, host, self.path, self.query)
        }
    }

    /// 相对地址解析（`<a href>`、`<img src>`、CSS url() 等）。
    pub fn resolve(&self, reference: &str) -> Option<Url> {
        let r = reference.trim();
        if r.is_empty() {
            return None;
        }
        let lower = r.to_ascii_lowercase();
        if lower.starts_with("http://") || lower.starts_with("https://") {
            return Url::parse(r).ok();
        }
        if let Some(rest) = r.strip_prefix("//") {
            return Url::parse(&format!("{}://{}", self.scheme, rest)).ok();
        }
        if lower.starts_with("data:") || lower.starts_with("javascript:") || lower.starts_with("mailto:") {
            return None;
        }
        if r.starts_with('#') {
            return None;
        }
        let (path_part, query_part) = match r.find('?') {
            Some(i) => (&r[..i], Some(&r[i + 1..])),
            None => (r, None),
        };
        let path_part = strip_fragment(path_part);
        let new_path = if path_part.starts_with('/') {
            encode_path(&path_part)
        } else if path_part.is_empty() {
            self.path.clone()
        } else {
            let dir = match self.path.rfind('/') {
                Some(i) => &self.path[..i + 1],
                None => "/",
            };
            encode_path(&normalize(&format!("{dir}{path_part}")))
        };
        let query = match query_part {
            Some(q) => encode_query(q),
            None => self.query.clone(),
        };
        Some(Url {
            scheme: self.scheme.clone(),
            host: self.host.clone(),
            port: self.port,
            path: new_path,
            query,
        })
    }
}

fn strip_fragment(s: &str) -> String {
    match s.find('#') {
        Some(i) => s[..i].to_string(),
        None => s.to_string(),
    }
}

fn normalize(path: &str) -> String {
    let mut parts: Vec<&str> = Vec::new();
    for seg in path.split('/') {
        match seg {
            "" | "." => {}
            ".." => {
                parts.pop();
            }
            other => parts.push(other),
        }
    }
    let joined = parts.join("/");
    if path.ends_with('/') {
        format!("/{joined}/")
    } else {
        format!("/{joined}")
    }
}

fn encode_path(path: &str) -> String {
    let mut out = String::with_capacity(path.len() + 8);
    for b in path.bytes() {
        match b {
            b'A'..=b'Z' | b'a'..=b'z' | b'0'..=b'9' | b'/' | b'-' | b'_' | b'.' | b'~' | b'%' | b':' | b'@' | b'!' | b'$' | b'&' | b'\'' | b'(' | b')' | b'*' | b'+' | b',' | b';' | b'=' => {
                out.push(b as char)
            }
            _ => out.push_str(&format!("%{b:02X}")),
        }
    }
    out
}

fn encode_query(q: &str) -> String {
    let mut out = String::with_capacity(q.len() + 8);
    for b in q.bytes() {
        match b {
            b'A'..=b'Z' | b'a'..=b'z' | b'0'..=b'9' | b'&' | b'=' | b'-' | b'_' | b'.' | b'~' | b'%' | b'/' | b':' | b'?' | b',' | b';' | b'+' => {
                out.push(b as char)
            }
            _ => out.push_str(&format!("%{b:02X}")),
        }
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parse_basic() {
        let u = Url::parse("https://Example.com/a/b?x=1#frag").unwrap();
        assert_eq!(u.host, "example.com");
        assert_eq!(u.port, 443);
        assert_eq!(u.path, "/a/b");
        assert_eq!(u.query, "x=1");
        assert_eq!(u.request_target(), "/a/b?x=1");
    }

    #[test]
    fn resolve_relative() {
        let base = Url::parse("http://example.com/dir/page.html").unwrap();
        assert_eq!(base.resolve("img/x.png").unwrap().path, "/dir/img/x.png");
        assert_eq!(base.resolve("../y.png").unwrap().path, "/y.png");
        assert_eq!(base.resolve("/z.png").unwrap().path, "/z.png");
    }
}
