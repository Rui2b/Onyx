//! P2 密码管理：本地保存/自动填充登录凭据。
//!
//! 文件默认 `~/.prism-passwords`（可用 `PRISM_PASSWORD_FILE` 覆盖），每行一条：
//! `host \t hex(username) \t hex(password)`。值用十六进制转义避免分隔符/换行问题；
//! Unix 上文件权限设为 0600。无痕模式下不落盘。

use crate::dom::Doc;
use std::path::PathBuf;

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Credential {
    pub host: String,
    pub username: String,
    pub password: String,
}

pub fn password_file() -> PathBuf {
    if let Some(p) = std::env::var_os("PRISM_PASSWORD_FILE") {
        if !p.is_empty() {
            return PathBuf::from(p);
        }
    }
    let home = std::env::var_os("HOME")
        .filter(|h| !h.is_empty())
        .or_else(|| std::env::var_os("USERPROFILE").filter(|h| !h.is_empty()))
        .map(PathBuf::from)
        .unwrap_or_else(|| PathBuf::from("."));
    home.join(".prism-passwords")
}

fn hex_encode(s: &str) -> String {
    let mut out = String::with_capacity(s.len() * 2);
    for b in s.as_bytes() {
        out.push_str(&format!("{b:02x}"));
    }
    out
}

fn hex_decode(s: &str) -> String {
    let b = s.as_bytes();
    let mut out = Vec::with_capacity(b.len() / 2);
    let mut i = 0;
    while i + 1 < b.len() {
        let hi = (b[i] as char).to_digit(16);
        let lo = (b[i + 1] as char).to_digit(16);
        if let (Some(h), Some(l)) = (hi, lo) {
            out.push((h * 16 + l) as u8);
        }
        i += 2;
    }
    String::from_utf8_lossy(&out).to_string()
}

pub fn normalize_host(host: &str) -> String {
    host.trim().to_ascii_lowercase().trim_start_matches("www.").to_string()
}

pub fn load_all() -> Vec<Credential> {
    let text = std::fs::read_to_string(password_file()).unwrap_or_default();
    let mut out = Vec::new();
    for line in text.lines() {
        let mut parts = line.splitn(3, '\t');
        let (Some(h), Some(u), Some(p)) = (parts.next(), parts.next(), parts.next()) else {
            continue;
        };
        if h.is_empty() || p.is_empty() { continue; }
        out.push(Credential {
            host: h.to_string(),
            username: hex_decode(u),
            password: hex_decode(p),
        });
    }
    out
}

fn save_all(list: &[Credential]) {
    let mut body = String::new();
    for c in list {
        body.push_str(&format!("{}\t{}\t{}\n", c.host, hex_encode(&c.username), hex_encode(&c.password)));
    }
    let path = password_file();
    if let Some(dir) = path.parent() {
        let _ = std::fs::create_dir_all(dir);
    }
    let _ = std::fs::write(&path, body);
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        let _ = std::fs::set_permissions(&path, std::fs::Permissions::from_mode(0o600));
    }
}

/// 保存一条凭据（同一 host + username 覆盖）；空密码/用户名返回 false。
pub fn save_credential(host: &str, username: &str, password: &str) -> bool {
    let host = normalize_host(host);
    if host.is_empty() || password.is_empty() {
        return false;
    }
    if crate::net::is_private_mode() {
        return false;
    }
    let mut list = load_all();
    list.retain(|c| !(c.host == host && c.username == username));
    list.push(Credential {
        host,
        username: username.to_string(),
        password: password.to_string(),
    });
    save_all(&list);
    true
}

pub fn credentials_for(host: &str) -> Vec<Credential> {
    let h = normalize_host(host);
    load_all().into_iter().filter(|c| c.host == h).collect()
}

pub fn delete_credential(host: &str, username: &str) -> bool {
    let host = normalize_host(host);
    let mut list = load_all();
    let before = list.len();
    list.retain(|c| !(c.host == host && c.username == username));
    if list.len() == before {
        return false;
    }
    save_all(&list);
    true
}

/// 从表单提交控件找到登录凭据（最近的 form 里的 password + username 输入框）。
pub fn credentials_from_form(doc: &Doc, control: usize) -> Option<(String, String)> {
    let mut form = None;
    let mut cur = doc.parent(control);
    while let Some(n) = cur {
        if doc.tag(n) == Some("form") {
            form = Some(n);
            break;
        }
        cur = doc.parent(n);
    }
    let form = form?;
    let mut password = None;
    let mut username = None;
    let mut stack = vec![form];
    while let Some(id) = stack.pop() {
        if doc.tag(id) == Some("input") {
            let ty = doc.attr(id, "type").unwrap_or("text").to_ascii_lowercase();
            let value = doc.attr(id, "value").unwrap_or("").to_string();
            let name = doc.attr(id, "name").unwrap_or("").to_ascii_lowercase();
            if ty == "password" {
                if password.is_none() && !value.is_empty() {
                    password = Some(value);
                }
            } else if username.is_none()
                && (ty == "email"
                    || ty == "text"
                    || ty == "tel"
                    || name.contains("user")
                    || name.contains("email")
                    || name.contains("login"))
                && !value.is_empty()
            {
                username = Some(value);
            }
        }
        for &c in doc.children(id).iter().rev() {
            stack.push(c);
        }
    }
    Some((username.unwrap_or_default(), password?))
}

/// 给页面里的登录表单自动填充已保存的凭据；返回填充的字段数。
pub fn autofill_doc(doc: &mut Doc, host: &str) -> usize {
    let creds = credentials_for(host);
    if creds.is_empty() {
        return 0;
    }
    let cred = &creds[0];
    let ids: Vec<usize> = (0..doc.nodes.len()).collect();
    let mut filled = 0usize;
    let mut forms_seen: Vec<usize> = Vec::new();
    for id in ids {
        if doc.tag(id) != Some("input") {
            continue;
        }
        let ty = doc.attr(id, "type").unwrap_or("text").to_ascii_lowercase();
        if ty != "password" {
            continue;
        }
        let mut cur = doc.parent(id);
        let mut form = None;
        while let Some(p) = cur {
            if doc.tag(p) == Some("form") { form = Some(p); break; }
            cur = doc.parent(p);
        }
        let Some(form) = form else { continue };
        if forms_seen.contains(&form) {
            continue;
        }
        forms_seen.push(form);
        let mut password_id = None;
        let mut username_id = None;
        let mut stack = vec![form];
        while let Some(n) = stack.pop() {
            if doc.tag(n) == Some("input") {
                let t = doc.attr(n, "type").unwrap_or("text").to_ascii_lowercase();
                let name = doc.attr(n, "name").unwrap_or("").to_ascii_lowercase();
                if t == "password" && password_id.is_none() {
                    password_id = Some(n);
                } else if username_id.is_none()
                    && (t == "email" || t == "text" || t == "tel"
                        || name.contains("user") || name.contains("email") || name.contains("login"))
                {
                    username_id = Some(n);
                }
            }
            for &c in doc.children(n).iter().rev() {
                stack.push(c);
            }
        }
        if let Some(pid) = password_id {
            if doc.attr(pid, "value").unwrap_or("").is_empty() {
                doc.set_attr(pid, "value", &cred.password);
                filled += 1;
            }
            if let Some(uid) = username_id {
                if doc.attr(uid, "value").unwrap_or("").is_empty() && !cred.username.is_empty() {
                    doc.set_attr(uid, "value", &cred.username);
                    filled += 1;
                }
            }
        }
    }
    filled
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn save_lookup_delete_roundtrip() {
        let _guard = crate::TEST_GLOBAL_LOCK.lock().unwrap_or_else(|e| e.into_inner());
        crate::net::set_private_mode(false);
        let dir = std::env::temp_dir().join(format!("prism_pw_{}", std::process::id()));
        let _ = std::fs::create_dir_all(&dir);
        let file = dir.join("pw.txt");
        std::env::set_var("PRISM_PASSWORD_FILE", &file);
        let _ = std::fs::remove_file(&file);
        assert!(save_credential("Example.com", "alice", "s3cret"));
        assert!(save_credential("www.example.com", "bob", "pw2"));
        let list = credentials_for("example.com");
        assert_eq!(list.len(), 2, "list={list:?}");
        assert!(list.iter().any(|c| c.username == "alice" && c.password == "s3cret"));
        assert!(credential_roundtrip_hex_utf8("中文密码"));
        assert!(delete_credential("example.com", "alice"));
        assert_eq!(credentials_for("example.com").len(), 1);
        std::env::remove_var("PRISM_PASSWORD_FILE");
        let _ = std::fs::remove_file(&file);
        let _ = std::fs::remove_dir_all(&dir);
    }

    fn credential_roundtrip_hex_utf8(s: &str) -> bool {
        hex_decode(&hex_encode(s)) == s
    }

    #[test]
    fn autofill_fills_login_form() {
        let _guard = crate::TEST_GLOBAL_LOCK.lock().unwrap_or_else(|e| e.into_inner());
        crate::net::set_private_mode(false);
        let dir = std::env::temp_dir().join(format!("prism_pw_dom_{}", std::process::id()));
        let _ = std::fs::create_dir_all(&dir);
        let file = dir.join("pw.txt");
        std::env::set_var("PRISM_PASSWORD_FILE", &file);
        let _ = std::fs::remove_file(&file);
        save_credential("example.com", "alice", "secret");
        let mut doc = crate::html::parse(
            "<html><body><form><input name='user' type='email'><input name='pw' type='password'></form></body></html>",
        );
        assert_eq!(autofill_doc(&mut doc, "www.example.com"), 2);
        let mut vals = Vec::new();
        for id in 0..doc.nodes.len() {
            if let Some(v) = doc.attr(id, "value") {
                vals.push(v.to_string());
            }
        }
        assert!(vals.contains(&"alice".to_string()));
        assert!(vals.contains(&"secret".to_string()));
        std::env::remove_var("PRISM_PASSWORD_FILE");
        let _ = std::fs::remove_file(&file);
        let _ = std::fs::remove_dir_all(&dir);
    }
}
