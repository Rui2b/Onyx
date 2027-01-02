//! P3 更新检查：读取 GitHub Release 元数据并与当前版本比较。
//!
//! - CLI：`prism --check-update`
//! - 主菜单：最后一项「检查更新」（GUI 可见入口）
//! - 默认请求 `https://api.github.com/repos/Rui2b/Prism/releases/latest`；
//!   可用 `PRISM_UPDATE_URL` 覆盖；仓库为 private 时可用 `PRISM_UPDATE_TOKEN`
//!   提供只读 token。当前只做检查与提示，不自动替换正在运行的二进制。

use std::cmp::Ordering;

pub const CURRENT_VERSION: &str = "1.0";
pub const DEFAULT_UPDATE_URL: &str = "https://api.github.com/repos/Rui2b/Prism/releases/latest";

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ReleaseInfo {
    pub tag: String,
    pub html_url: String,
    pub assets: Vec<(String, String)>,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum CheckResult {
    UpToDate { latest: String },
    UpdateAvailable { latest: String, url: String, asset: Option<String> },
    Error(String),
}

fn json_string_field(text: &str, key: &str) -> Option<String> {
    let needle = format!("\"{key}\"");
    let pos = text.find(&needle)?;
    let mut rest = &text[pos + needle.len()..];
    rest = rest.trim_start();
    rest = rest.strip_prefix(':')?.trim_start();
    if !rest.starts_with('"') { return None; }
    let mut out = String::new();
    let mut chars = rest[1..].chars();
    while let Some(c) = chars.next() {
        match c {
            '"' => return Some(out),
            '\\' => {
                if let Some(n) = chars.next() {
                    out.push(match n {
                        'n' => '\n', 't' => '\t', 'r' => '\r', 'u' => {
                            let hex: String = chars.by_ref().take(4).collect();
                            char::from_u32(u32::from_str_radix(&hex, 16).unwrap_or(0xFFFD)).unwrap_or('\u{FFFD}')
                        }
                        other => other,
                    });
                }
            }
            _ => out.push(c),
        }
    }
    None
}

/// 提取 `assets` 数组里的 `name` 与 `browser_download_url` 字段。
fn parse_assets(text: &str) -> Vec<(String, String)> {
    let Some(pos) = text.find("\"assets\"") else { return Vec::new() };
    let rest = &text[pos..];
    let mut out = Vec::new();
    let mut cursor = 0usize;
    while let Some(p) = rest[cursor..].find("\"name\"") {
        let start = cursor + p;
        let chunk_end = rest[start..].find("\"browser_download_url\"")
            .map(|i| start + i)
            .unwrap_or(rest.len());
        // browser_download_url 通常在 name 之后：取下一段 name 的窗口
        let next_name = rest[start + 6..].find("\"name\"").map(|i| start + 6 + i).unwrap_or(rest.len());
        let head = &rest[start..next_name.min(rest.len())];
        let name = json_string_field(head, "name").unwrap_or_default();
        let url = if chunk_end < next_name {
            let tail_end = rest[chunk_end..].find('}').map(|i| chunk_end + i + 1).unwrap_or(rest.len());
            json_string_field(&rest[chunk_end..tail_end], "browser_download_url").unwrap_or_default()
        } else {
            String::new()
        };
        if !name.is_empty() {
            out.push((name, url));
        }
        cursor = next_name.min(rest.len());
        if cursor <= start { break; }
        if cursor >= rest.len() { break; }
    }
    out
}

pub fn parse_release(json: &str) -> Result<ReleaseInfo, String> {
    let tag = json_string_field(json, "tag_name").ok_or_else(|| "Release JSON 缺少 tag_name".to_string())?;
    let html_url = json_string_field(json, "html_url").unwrap_or_default();
    let assets = parse_assets(json);
    Ok(ReleaseInfo { tag, html_url, assets })
}

pub fn normalize_version(v: &str) -> String {
    v.trim().trim_start_matches('v').trim_start_matches('V').trim().to_string()
}

fn version_parts(v: &str) -> Vec<u64> {
    let mut p: Vec<u64> = normalize_version(v).split('.').map(|x| x.parse().unwrap_or(0)).collect();
    while p.len() > 1 && p.last() == Some(&0) { p.pop(); }
    p
}

pub fn compare_versions(a: &str, b: &str) -> Ordering {
    let pa = version_parts(a);
    let pb = version_parts(b);
    let n = pa.len().max(pb.len());
    for i in 0..n {
        let x = pa.get(i).copied().unwrap_or(0);
        let y = pb.get(i).copied().unwrap_or(0);
        match x.cmp(&y) {
            Ordering::Equal => continue,
            o => return o,
        }
    }
    Ordering::Equal
}

/// 当前平台最匹配的 Release 资产名（找不到返回 None）。
pub fn current_platform_asset(assets: &[(String, String)]) -> Option<String> {
    let os = if cfg!(target_os = "macos") { "macos" } else if cfg!(target_os = "windows") { "windows" } else { "linux" };
    let arch = if cfg!(target_arch = "aarch64") { "arm64" } else { "x86_64" };
    for (name, _) in assets {
        let low = name.to_ascii_lowercase();
        let hit = match os {
            "macos" => low.ends_with(".pkg"),
            "windows" => low.contains("windows") && low.contains(if arch == "arm64" { "arm64" } else { "x86_64" }),
            _ => low.ends_with(".deb") && low.contains(if arch == "arm64" { "arm64" } else { "amd64" }),
        };
        if hit { return Some(name.clone()); }
    }
    None
}

pub fn evaluate_release_json(json: &str, current: &str) -> CheckResult {
    let info = match parse_release(json) {
        Ok(i) => i,
        Err(e) => return CheckResult::Error(e),
    };
    let latest = normalize_version(&info.tag);
    if compare_versions(&latest, current) == Ordering::Greater {
        CheckResult::UpdateAvailable {
            latest,
            url: info.html_url,
            asset: current_platform_asset(&info.assets),
        }
    } else {
        CheckResult::UpToDate { latest }
    }
}

pub fn check_now() -> CheckResult {
    let url = std::env::var("PRISM_UPDATE_URL").unwrap_or_else(|_| DEFAULT_UPDATE_URL.to_string());
    let token = std::env::var("PRISM_UPDATE_TOKEN").ok();
    let resp = match crate::net::fetch_github_json(&url, token.as_deref()) {
        Ok(r) => r,
        Err(e) => return CheckResult::Error(e),
    };
    if resp.status != 200 {
        let hint = if resp.status == 404 || resp.status == 403 {
            "（private 仓库需设置 PRISM_UPDATE_TOKEN，或把仓库改为公开）"
        } else { "" };
        return CheckResult::Error(format!("HTTP {} {}，检查更新失败{}", resp.status,
            resp.header("status").unwrap_or(""), hint));
    }
    let body = String::from_utf8_lossy(&resp.body);
    evaluate_release_json(&body, CURRENT_VERSION)
}

pub fn format_result(r: &CheckResult) -> String {
    match r {
        CheckResult::UpToDate { latest } => format!("当前已是最新版本 {}（Release {}）", CURRENT_VERSION, latest),
        CheckResult::UpdateAvailable { latest, url, asset } => {
            let mut s = format!("发现新版本 {}（当前 {}）。", latest, CURRENT_VERSION);
            if let Some(a) = asset { s.push_str(&format!("本平台安装包：{}。", a)); }
            if !url.is_empty() { s.push_str(&format!("发布页：{}", url)); }
            s
        }
        CheckResult::Error(e) => format!("检查更新失败：{}", e),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const SAMPLE: &str = r#"{
      "url": "https://api.github.com/repos/Rui2b/Prism/releases/1",
      "html_url": "https://github.com/Rui2b/Prism/releases/tag/2.0",
      "tag_name": "2.0",
      "assets": [
        {"name": "Prism-2.0.pkg", "browser_download_url": "https://example.com/Prism-2.0.pkg", "size": 123},
        {"name": "prism_2.0_amd64.deb", "browser_download_url": "https://example.com/prism_2.0_amd64.deb", "size": 456},
        {"name": "prism_2.0_arm64.deb", "browser_download_url": "https://example.com/prism_2.0_arm64.deb", "size": 789},
        {"name": "Prism-2.0-windows-x86_64-setup.exe", "browser_download_url": "https://example.com/win64.exe", "size": 1},
        {"name": "Prism-2.0-windows-arm64-setup.exe", "browser_download_url": "https://example.com/winarm.exe", "size": 2}
      ]
    }"#;

    #[test]
    fn version_compare_ignores_leading_v_and_trailing_zero() {
        assert_eq!(compare_versions("v1.0", "1.0"), Ordering::Equal);
        assert_eq!(compare_versions("1.0.0", "1.0"), Ordering::Equal);
        assert_eq!(compare_versions("1.1", "1.0"), Ordering::Greater);
        assert_eq!(compare_versions("0.9", "1.0"), Ordering::Less);
        assert_eq!(compare_versions("2.10", "2.9"), Ordering::Greater);
    }

    #[test]
    fn parse_and_evaluate_release() {
        let info = parse_release(SAMPLE).unwrap();
        assert_eq!(info.tag, "2.0");
        assert_eq!(info.assets.len(), 5);
        assert_eq!(info.assets[0].0, "Prism-2.0.pkg");
        assert_eq!(info.assets[0].1, "https://example.com/Prism-2.0.pkg");
        let r = evaluate_release_json(SAMPLE, "1.0");
        assert!(matches!(&r, CheckResult::UpdateAvailable { latest, asset: Some(_), .. } if latest == "2.0"));
        let up = evaluate_release_json(SAMPLE, "2.0");
        assert_eq!(up, CheckResult::UpToDate { latest: "2.0".into() });
        let msg = format_result(&r);
        assert!(msg.contains("2.0") && msg.contains("当前 1.0"));
    }

    #[test]
    fn current_asset_matches_platform() {
        let info = parse_release(SAMPLE).unwrap();
        let name = current_platform_asset(&info.assets).unwrap();
        if cfg!(target_os = "macos") {
            assert_eq!(name, "Prism-2.0.pkg");
        } else if cfg!(target_os = "windows") {
            assert!(name.contains("windows") && name.contains("setup.exe"));
        } else if cfg!(target_arch = "aarch64") {
            assert_eq!(name, "prism_2.0_arm64.deb");
        } else {
            assert_eq!(name, "prism_2.0_amd64.deb");
        }
    }
}
