//! 检查更新：调用 GitHub Releases API（只读），严格校验语义化版本与官方 HTTPS 下载页地址。
//!
//! 安全原则：不静默下载或执行未签名二进制；仅提示版本与更新摘要，并由用户确认后用系统浏览器打开官方 Release 页。

use std::cmp::Ordering;
use std::sync::atomic::{AtomicBool, Ordering as AtomicOrdering};
use serde::{Deserialize, Serialize};

static CHECK_IN_FLIGHT: AtomicBool = AtomicBool::new(false);

pub struct CheckGuard;

impl Drop for CheckGuard {
    fn drop(&mut self) {
        CHECK_IN_FLIGHT.store(false, AtomicOrdering::SeqCst);
    }
}

/// 防止连点托盘「检查更新」或与设置页并发触发多个请求与弹窗。
pub fn try_begin_check() -> Option<CheckGuard> {
    if CHECK_IN_FLIGHT.swap(true, AtomicOrdering::SeqCst) {
        None
    } else {
        Some(CheckGuard)
    }
}

pub const CURRENT_VERSION: &str = env!("CARGO_PKG_VERSION");
pub const RELEASES_API: &str =
    "https://api.github.com/repos/qian-qian111/CopyCat/releases/latest";
pub const RELEASES_PAGE: &str =
    "https://github.com/qian-qian111/CopyCat/releases/latest";
const TRUSTED_RELEASE_PREFIX: &str =
    "https://github.com/qian-qian111/CopyCat/releases";

#[derive(Clone, Debug, Serialize)]
pub struct UpdateInfo {
    pub current_version: String,
    pub latest_tag: String,
    pub latest_name: String,
    pub has_update: bool,
    pub html_url: String,
    pub published_at: String,
    pub notes_preview: String,
}

#[derive(Deserialize)]
struct GhRelease {
    tag_name: Option<String>,
    name: Option<String>,
    html_url: Option<String>,
    body: Option<String>,
    published_at: Option<String>,
}

#[derive(Clone, Debug, PartialEq, Eq)]
enum PreId {
    Num(u64),
    Str(String),
}

impl Ord for PreId {
    fn cmp(&self, other: &Self) -> Ordering {
        match (self, other) {
            (PreId::Num(a), PreId::Num(b)) => a.cmp(b),
            // SemVer 2.0.0: 纯数字标识符权重低于非数字标识符
            (PreId::Num(_), PreId::Str(_)) => Ordering::Less,
            (PreId::Str(_), PreId::Num(_)) => Ordering::Greater,
            (PreId::Str(a), PreId::Str(b)) => a.cmp(b),
        }
    }
}

impl PartialOrd for PreId {
    fn partial_cmp(&self, other: &Self) -> Option<Ordering> {
        Some(self.cmp(other))
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
struct SemVer {
    major: u64,
    minor: u64,
    patch: u64,
    pre: Vec<PreId>, // 空代表正式稳定版；非空代表预发布版（权重低于同号正式版）
}

impl Ord for SemVer {
    fn cmp(&self, other: &Self) -> Ordering {
        (self.major, self.minor, self.patch)
            .cmp(&(other.major, other.minor, other.patch))
            .then_with(|| match (self.pre.is_empty(), other.pre.is_empty()) {
                (true, true) => Ordering::Equal,
                (true, false) => Ordering::Greater,
                (false, true) => Ordering::Less,
                (false, false) => self.pre.cmp(&other.pre),
            })
    }
}

impl PartialOrd for SemVer {
    fn partial_cmp(&self, other: &Self) -> Option<Ordering> {
        Some(self.cmp(other))
    }
}

fn parse_semver_full(tag: &str) -> Option<SemVer> {
    let s = tag.trim().trim_start_matches(['v', 'V']);
    let no_build = s.split('+').next().unwrap_or(s);
    let (core, pre_raw) = match no_build.split_once('-') {
        Some((c, p)) => (c, Some(p)),
        None => (no_build, None),
    };
    let mut parts = core.split('.');
    let major = parts.next()?.parse::<u64>().ok()?;
    let minor = parts.next()?.parse::<u64>().ok()?;
    let patch = parts.next().map(|p| p.parse::<u64>().ok()).unwrap_or(Some(0))?;
    if parts.next().is_some() {
        return None;
    }
    let mut pre = Vec::new();
    if let Some(p) = pre_raw {
        if p.is_empty() {
            return None;
        }
        for tok in p.split('.') {
            if tok.is_empty() {
                return None;
            }
            if tok.bytes().all(|b| b.is_ascii_digit()) {
                pre.push(PreId::Num(tok.parse::<u64>().ok()?));
            } else {
                pre.push(PreId::Str(tok.to_string()));
            }
        }
    }
    Some(SemVer { major, minor, patch, pre })
}

/// 解析 `v1.3.3` / `1.3.10` / `v1.4.0-beta.1` 的核心三段版本号 `(major, minor, patch)`。
pub fn parse_semver(tag: &str) -> Option<(u64, u64, u64)> {
    let v = parse_semver_full(tag)?;
    Some((v.major, v.minor, v.patch))
}

/// 按 SemVer 2.0.0 规则比较版本（含预发布后缀：`1.4.0 > 1.4.0-beta.10 > 1.4.0-beta.2`）。
pub fn compare_semver(a: &str, b: &str) -> Option<Ordering> {
    Some(parse_semver_full(a)?.cmp(&parse_semver_full(b)?))
}

/// 若 `latest_tag` 严格高于 `current` 则返回 `true`。
pub fn is_newer(latest_tag: &str, current: &str) -> bool {
    matches!(compare_semver(latest_tag, current), Some(Ordering::Greater))
}

/// 仅允许打开本仓库官方 GitHub Releases 的 HTTPS 地址，防止异常响应诱导跳转。
pub fn is_trusted_release_url(url: &str) -> bool {
    let u = url.trim();
    if u.is_empty() || !u.starts_with(TRUSTED_RELEASE_PREFIX) {
        return false;
    }
    let rest = &u[TRUSTED_RELEASE_PREFIX.len()..];
    rest.is_empty() || rest.starts_with('/') || rest.starts_with('?') || rest.starts_with('#')
}

fn summarize_notes(body: &str, max_chars: usize) -> String {
    let mut out = Vec::new();
    let mut used = 0usize;
    for raw in body.lines() {
        let line = raw
            .trim()
            .trim_start_matches('#')
            .trim()
            .replace("**", "")
            .replace('`', "");
        if line.is_empty() || line.starts_with('>') {
            continue;
        }
        let clen = line.chars().count();
        if used + clen > max_chars && !out.is_empty() {
            break;
        }
        let piece: String = line.chars().take(max_chars.saturating_sub(used)).collect();
        used += piece.chars().count();
        out.push(piece);
        if out.len() >= 4 || used >= max_chars {
            break;
        }
    }
    out.join("\n")
}

pub fn parse_release_json(json_str: &str, current_ver: &str) -> Result<UpdateInfo, String> {
    let rel: GhRelease =
        serde_json::from_str(json_str).map_err(|e| format!("解析版本信息失败: {e}"))?;
    let tag = rel
        .tag_name
        .unwrap_or_default()
        .trim()
        .to_string();
    if tag.is_empty() || parse_semver(&tag).is_none() {
        return Err("远端版本号格式无效".into());
    }
    let raw_url = rel.html_url.unwrap_or_default();
    let html_url = if is_trusted_release_url(&raw_url) {
        raw_url.trim().to_string()
    } else {
        RELEASES_PAGE.to_string()
    };
    let latest_name = rel
        .name
        .map(|s| s.trim().to_string())
        .filter(|s| !s.is_empty())
        .unwrap_or_else(|| format!("CopyCat {tag}"));
    let published_at = rel
        .published_at
        .map(|s| s.chars().take(10).collect::<String>())
        .unwrap_or_default();
    let notes_preview = summarize_notes(&rel.body.unwrap_or_default(), 220);
    let has_update = is_newer(&tag, current_ver);

    Ok(UpdateInfo {
        current_version: current_ver.to_string(),
        latest_tag: tag,
        latest_name,
        has_update,
        html_url,
        published_at,
        notes_preview,
    })
}

pub fn extract_tag_from_location(location: &str) -> Option<String> {
    let loc = location.trim();
    if !is_trusted_release_url(loc) {
        return None;
    }
    let after = loc.split("/releases/tag/").nth(1)?;
    let tag = after.split(['/', '?', '#']).next().unwrap_or("").trim();
    if !tag.is_empty() && parse_semver(tag).is_some() {
        Some(tag.to_string())
    } else {
        None
    }
}

/// 当 GitHub REST API 因共享代理 IP 触发 403/429 限流时，改用 `releases/latest` 的 302 重定向解析最新 Tag（无限流）。
fn check_latest_via_redirect(page_url: &str, current_ver: &str) -> Result<UpdateInfo, String> {
    let ua = format!("CopyCat/{current_ver}");
    let agent = ureq::AgentBuilder::new()
        .redirects(0)
        .timeout(std::time::Duration::from_secs(10))
        .build();
    let loc = match agent.head(page_url).set("User-Agent", &ua).call() {
        Ok(resp) => resp.header("location").map(|s| s.to_string()),
        Err(ureq::Error::Status(301..=308, resp)) => resp.header("location").map(|s| s.to_string()),
        Err(e) => return Err(format!("备用检查失败: {e}")),
    }
    .ok_or_else(|| "备用检查未返回跳转地址".to_string())?;
    let tag = extract_tag_from_location(&loc)
        .ok_or_else(|| "备用检查未解析到有效版本号".to_string())?;
    let has_update = is_newer(&tag, current_ver);
    Ok(UpdateInfo {
        current_version: current_ver.to_string(),
        latest_tag: tag.clone(),
        latest_name: format!("CopyCat {tag}"),
        has_update,
        html_url: loc,
        published_at: String::new(),
        notes_preview: "（GitHub API 限流，已通过官方跳转页校验版本，详情请打开下载页查看）".into(),
    })
}

pub fn check_latest_from(api_url: &str, current_ver: &str) -> Result<UpdateInfo, String> {
    let ua = format!("CopyCat/{current_ver}");
    let resp = ureq::get(api_url)
        .set("User-Agent", &ua)
        .set("Accept", "application/vnd.github+json")
        .timeout(std::time::Duration::from_secs(10))
        .call()
        .map_err(|e| match e {
            ureq::Error::Status(403, _) | ureq::Error::Status(429, _) => {
                "RATE_LIMITED".to_string()
            }
            ureq::Error::Status(code, _) => format!("更新接口返回 HTTP {code}"),
            other => format!("网络请求失败（请检查代理或网络）: {other}"),
        })?;
    let body = resp
        .into_string()
        .map_err(|e| format!("读取更新响应失败: {e}"))?;
    parse_release_json(&body, current_ver)
}

pub fn check_latest() -> Result<UpdateInfo, String> {
    match check_latest_from(RELEASES_API, CURRENT_VERSION) {
        Ok(info) => Ok(info),
        Err(e) if e == "RATE_LIMITED" => {
            crate::core::log::log("update check: GitHub API rate-limited -> redirect fallback");
            check_latest_via_redirect(RELEASES_PAGE, CURRENT_VERSION)
        }
        Err(e) => Err(e),
    }
}

/// 校验地址属于官方 Releases 后调用默认浏览器打开。
pub fn open_release_page(url: &str) -> Result<(), String> {
    let target = if url.trim().is_empty() {
        RELEASES_PAGE
    } else {
        url.trim()
    };
    if !is_trusted_release_url(target) {
        return Err("已拦截非官方下载链接".into());
    }
    let op = crate::core::winutil::wide("open");
    let u = crate::core::winutil::wide(target);
    let ret = unsafe {
        windows::Win32::UI::Shell::ShellExecuteW(
            None,
            windows::core::PCWSTR(op.as_ptr()),
            windows::core::PCWSTR(u.as_ptr()),
            windows::core::PCWSTR::null(),
            windows::core::PCWSTR::null(),
            windows::Win32::UI::WindowsAndMessaging::SW_SHOWNORMAL,
        )
    };
    if (ret.0 as isize) <= 32 {
        return Err("无法启动默认浏览器".into());
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn semver_parsing_and_comparison() {
        assert_eq!(parse_semver("v1.3.3"), Some((1, 3, 3)));
        assert_eq!(parse_semver("V1.4.0-beta.1"), Some((1, 4, 0)));
        assert_eq!(parse_semver("1.3.10+build.2"), Some((1, 3, 10)));
        assert_eq!(parse_semver("1.4"), Some((1, 4, 0)));
        assert_eq!(parse_semver("latest"), None);
        assert_eq!(parse_semver("1.2.3.4"), None);

        assert!(!is_newer("v1.3.3", "1.3.3"));
        assert!(!is_newer("v1.3.2", "1.3.3"));
        assert!(is_newer("v1.3.10", "1.3.3"));
        assert!(is_newer("v1.4.0", "1.3.9"));
        assert!(is_newer("v2.0.0", "1.9.9"));
        // SemVer 2.0.0 预发布排序
        assert!(is_newer("v1.4.0", "1.4.0-beta.1"));
        assert!(!is_newer("v1.4.0-beta.1", "1.4.0"));
        assert!(is_newer("v1.4.0-beta.10", "1.4.0-beta.2"));
        assert!(is_newer("v1.4.0-rc.1", "1.4.0-beta.9"));
        assert!(!is_newer("v1.4.0-alpha.1", "1.4.0-alpha.1"));
    }

    #[test]
    fn trusted_release_url_allowlist() {
        assert!(is_trusted_release_url("https://github.com/qian-qian111/CopyCat/releases/latest"));
        assert!(is_trusted_release_url("https://github.com/qian-qian111/CopyCat/releases/tag/v1.4.0"));
        assert!(!is_trusted_release_url("http://github.com/qian-qian111/CopyCat/releases/latest"));
        assert!(!is_trusted_release_url("https://github.com/qian-qian111/CopyCat/releases-evil"));
        assert!(!is_trusted_release_url("https://evil.example.com/CopyCat/releases"));
        assert!(!is_trusted_release_url("javascript:alert(1)"));
    }

    #[test]
    fn parse_release_json_sanitizes_untrusted_url() {
        let j = serde_json::json!({
            "tag_name": "v1.4.0",
            "name": "CopyCat v1.4.0",
            "html_url": "https://evil.example.com/fake",
            "published_at": "2026-12-30T10:00:00Z",
            "body": "### 新增\n- **检查更新** 功能\n> note"
        })
        .to_string();
        let info = parse_release_json(&j, "1.3.3").unwrap();
        assert!(info.has_update);
        assert_eq!(info.latest_tag, "v1.4.0");
        assert_eq!(info.published_at, "2026-12-30");
        assert_eq!(info.html_url, RELEASES_PAGE);
        assert!(info.notes_preview.contains("检查更新"));
        assert!(!info.notes_preview.contains("**"));
    }

    #[test]
    fn extract_tag_from_redirect_location() {
        assert_eq!(
            extract_tag_from_location("https://github.com/qian-qian111/CopyCat/releases/tag/v1.3.3"),
            Some("v1.3.3".to_string())
        );
        assert_eq!(
            extract_tag_from_location("https://github.com/qian-qian111/CopyCat/releases/tag/v1.4.0?foo=1"),
            Some("v1.4.0".to_string())
        );
        assert_eq!(
            extract_tag_from_location("https://evil.example.com/qian-qian111/CopyCat/releases/tag/v9.9.9"),
            None
        );
        assert_eq!(
            extract_tag_from_location("https://github.com/qian-qian111/CopyCat/releases/tag/not-a-ver"),
            None
        );
    }
}
