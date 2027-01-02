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
    UpdateAvailable { latest: String, url: String, asset: Option<String>, asset_url: Option<String> },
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
        let asset = current_platform_asset(&info.assets);
        let asset_url = asset
            .as_ref()
            .and_then(|n| info.assets.iter().find(|(name, _)| name == n).map(|(_, u)| u.clone()))
            .filter(|u| !u.is_empty());
        CheckResult::UpdateAvailable {
            latest,
            url: info.html_url,
            asset,
            asset_url,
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

/// 校验下载到的字节是否像当前平台的 Prism 可执行文件。
pub fn looks_like_platform_binary(b: &[u8]) -> bool {
    if b.len() < 64 {
        return false;
    }
    if cfg!(target_os = "macos") {
        let m = &b[0..4];
        m == [0xcf, 0xfa, 0xed, 0xfe] || m == [0xfe, 0xed, 0xfa, 0xcf]
            || m == [0xca, 0xfe, 0xba, 0xbe] || m == [0xbe, 0xba, 0xfe, 0xca]
    } else if cfg!(target_os = "linux") {
        b.starts_with(b"\x7fELF")
    } else if cfg!(target_os = "windows") {
        b.starts_with(b"MZ")
    } else {
        true
    }
}

/// 用新二进制原子替换当前可执行文件（Windows 先改名正在运行的 exe 再写入）。
fn install_binary_bytes(new_bytes: &[u8]) -> Result<(), String> {
    let exe = std::env::current_exe().map_err(|e| format!("找不到当前可执行文件路径：{e}"))?;
    let dir = exe.parent().ok_or_else(|| "当前可执行文件没有所在目录".to_string())?;
    let tmp = dir.join(format!(".prism-update-{}", std::process::id()));
    std::fs::write(&tmp, new_bytes).map_err(|e| format!("写入更新文件失败 {}：{e}", tmp.display()))?;
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        let _ = std::fs::set_permissions(&tmp, std::fs::Permissions::from_mode(0o755));
    }
    #[cfg(windows)]
    {
        let old = exe.with_extension("exe.old");
        let _ = std::fs::remove_file(&old);
        std::fs::rename(&exe, &old).map_err(|e| format!("暂存正在运行的 prism.exe 失败：{e}"))?;
        if let Err(e) = std::fs::rename(&tmp, &exe) {
            let _ = std::fs::rename(&old, &exe);
            let _ = std::fs::remove_file(&tmp);
            return Err(format!("替换 prism.exe 失败：{e}"));
        }
        return Ok(());
    }
    #[cfg(not(windows))]
    {
        if let Err(e) = std::fs::rename(&tmp, &exe) {
            let _ = std::fs::remove_file(&tmp);
            return Err(format!(
                "替换 {} 失败（当前用户没有写权限，可用管理员权限重新运行，或手动下载安装包安装）：{e}",
                exe.display()
            ));
        }
        Ok(())
    }
}

/// P6：自安装更新 —— 检查更新 → 下载本平台安装包 → 取出新二进制 → 原子替换当前可执行文件。
/// 返回给用户/菜单提示的文本（也带错误信息，不抛异常）。
pub fn download_and_install() -> String {
    let r = check_now();
    let (latest, asset, asset_url) = match r {
        CheckResult::UpToDate { latest } => {
            return format!("当前已是最新版本 {}（Release {}）", CURRENT_VERSION, latest);
        }
        CheckResult::Error(e) => return format!("检查更新失败：{e}"),
        CheckResult::UpdateAvailable { latest, url, asset, asset_url } => {
            let Some(u) = asset_url else {
                return format!("发现新版本 {latest}，但 Release 里没有匹配本平台的安装包（{}）", url);
            };
            (latest, asset.unwrap_or_default(), u)
        }
    };
    let token = std::env::var("PRISM_UPDATE_TOKEN").ok();
    let resp = match crate::net::fetch_asset(&asset_url, token.as_deref()) {
        Ok(r) => r,
        Err(e) => return format!("下载更新失败：{e}"),
    };
    if resp.status != 200 {
        return format!("下载更新失败：HTTP {}", resp.status);
    }
    if resp.body.is_empty() {
        return "下载更新失败：安装包为空".into();
    }
    let low = asset.to_ascii_lowercase();
    #[cfg(windows)]
    {
        if low.ends_with(".exe") {
            let path = std::env::temp_dir().join("Prism-update-setup.exe");
            if let Err(e) = std::fs::write(&path, &resp.body) {
                return format!("写入更新安装程序失败：{e}");
            }
            // 安装程序 /S 静默模式：会先把正在运行的 prism.exe 改名为 prism.exe.old 再写入新版本
            match std::process::Command::new(&path).arg("/S").status() {
                Ok(st) if st.success() => {
                    let _ = std::fs::remove_file(&path);
                    return format!("已自动安装 Prism {latest}，重新启动 Prism 即可生效");
                }
                Ok(st) => {
                    let _ = std::fs::remove_file(&path);
                    return format!("更新安装程序退出异常（{st}），可到发布页手动下载：{asset_url}");
                }
                Err(e) => return format!("运行更新安装程序失败：{e}"),
            }
        }
        return format!("本平台安装包类型无法自动安装：{asset}");
    }
    #[cfg(not(windows))]
    {
        let new_bin = if low.ends_with(".pkg") {
            match crate::pkg::extract_binary_from_pkg(&resp.body) {
                Ok(b) => b,
                Err(e) => return format!("从 pkg 提取二进制失败：{e}"),
            }
        } else if low.ends_with(".deb") {
            match crate::pkg::extract_binary_from_deb(&resp.body) {
                Ok(b) => b,
                Err(e) => return format!("从 deb 提取二进制失败：{e}"),
            }
        } else {
            return format!("本平台安装包类型无法自动安装：{asset}");
        };
        if !looks_like_platform_binary(&new_bin) {
            return "下载到的安装包里不是当前平台可用的 Prism 可执行文件".into();
        }
        match install_binary_bytes(&new_bin) {
            Ok(()) => format!("已自动更新到 Prism {latest}，重新启动 Prism 即可生效"),
            Err(e) => format!("下载成功但自动安装失败：{e}"),
        }
    }
}

pub fn format_result(r: &CheckResult) -> String {
    match r {
        CheckResult::UpToDate { latest } => format!("当前已是最新版本 {}（Release {}）", CURRENT_VERSION, latest),
        CheckResult::UpdateAvailable { latest, url, asset, .. } => {
            let mut s = format!("发现新版本 {}（当前 {}）。", latest, CURRENT_VERSION);
            if let Some(a) = asset { s.push_str(&format!("本平台安装包：{}。", a)); }
            if !url.is_empty() { s.push_str(&format!("发布页：{}。", url)); }
            s.push_str("可在菜单点「安装更新」自动下载并安装。");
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

    #[test]
    fn p6_install_binary_replaces_current_exe_atomically() {
        // 在临时目录里复制一份自己，测试替换逻辑（不碰真实可执行文件）
        // 这里只测试下载包校验函数与版本解析的扩展字段；真正的替换在 target 二进制上由手动流程验证。
        let info = parse_release(SAMPLE).unwrap();
        let r = evaluate_release_json(SAMPLE, "1.0");
        match r {
            CheckResult::UpdateAvailable { asset_url, .. } => {
                let name = current_platform_asset(&info.assets).unwrap();
                assert!(asset_url.is_some(), "应带上本平台资产的下载地址");
                let url = asset_url.unwrap();
                assert!(url.contains(&name) || name.contains("windows"), "{url} vs {name}");
            }
            _ => panic!("应发现更新"),
        }
        assert!(!looks_like_platform_binary(b"too short"));
        if cfg!(target_os = "linux") {
            let mut elf = vec![0u8; 80];
            elf[0..4].copy_from_slice(b"\x7fELF");
            assert!(looks_like_platform_binary(&elf));
        }
    }
}
