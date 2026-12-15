use crate::error::{AppError, Result};
use sha2::{Digest, Sha256};
use std::{
    ffi::{OsStr, OsString},
    path::{Component, Path, PathBuf},
};

pub fn id() -> String {
    uuid::Uuid::new_v4().to_string()
}
pub fn now() -> String {
    chrono::Utc::now().to_rfc3339_opts(chrono::SecondsFormat::Millis, true)
}
pub fn digest(bytes: &[u8]) -> String {
    format!("{:x}", Sha256::digest(bytes))
}
/// 去掉 Windows verbatim 路径前缀（`\\?\D:\...` -> `D:\...`，`\\?\UNC\server\share` -> `\\server\share`），
/// 仅用于面向用户的展示路径与外部进程工作目录，保留底层 canonical 字节作为仓库身份。
pub fn strip_windows_verbatim(path: &str) -> String {
    if let Some(rest) = path.strip_prefix(r"\\?\") {
        if rest.len() >= 4
            && rest.as_bytes()[..3].eq_ignore_ascii_case(b"UNC")
            && rest.as_bytes()[3] == b'\\'
        {
            return format!(r"\\{}", &rest[4..]);
        }
        let bytes = rest.as_bytes();
        if bytes.len() >= 2 && bytes[0].is_ascii_alphabetic() && bytes[1] == b':' {
            return rest.to_string();
        }
    }
    path.to_string()
}
pub fn display_path(path: &Path) -> String {
    strip_windows_verbatim(&path.to_string_lossy())
}
#[cfg(unix)]
pub fn raw(s: &OsStr) -> Vec<u8> {
    use std::os::unix::ffi::OsStrExt;
    s.as_bytes().to_vec()
}
#[cfg(unix)]
pub fn os(bytes: &[u8]) -> OsString {
    use std::os::unix::ffi::OsStringExt;
    OsString::from_vec(bytes.to_vec())
}
#[cfg(windows)]
pub fn raw(s: &OsStr) -> Vec<u8> {
    s.to_string_lossy().as_bytes().to_vec()
}
#[cfg(windows)]
pub fn os(bytes: &[u8]) -> OsString {
    OsString::from(String::from_utf8_lossy(bytes).as_ref())
}
pub fn safe_relative(bytes: &[u8]) -> Result<PathBuf> {
    let p = PathBuf::from(os(bytes));
    if bytes.contains(&0)
        || p.is_absolute()
        || p.components().any(|c| !matches!(c, Component::Normal(_)))
    {
        return Err(AppError::i18n(
            "FORBIDDEN_PATH",
            "storage.pathOutsideAuthorized",
            "路径不在已授权目录内",
        ));
    }
    Ok(p)
}
pub fn checked_path(root: &Path, bytes: &[u8]) -> Result<PathBuf> {
    let relative = safe_relative(bytes)?;
    let mut target = root.to_path_buf();
    let count = relative.components().count();
    for (i, part) in relative.components().enumerate() {
        target.push(part.as_os_str());
        if i + 1 < count && std::fs::symlink_metadata(&target)?.file_type().is_symlink() {
            return Err(AppError::i18n(
                "FORBIDDEN_PATH",
                "storage.symlinkNotFollowed",
                "不跟随符号链接目录",
            ));
        }
    }
    Ok(target)
}

pub fn read_beneath(root: &Path, bytes: &[u8], max: usize) -> Result<Vec<u8>> {
    let dir = cap_std::fs::Dir::open_ambient_dir(root, cap_std::ambient_authority())?;
    read_beneath_dir(&dir, bytes, max)
}

pub fn read_beneath_dir(dir: &cap_std::fs::Dir, bytes: &[u8], max: usize) -> Result<Vec<u8>> {
    use std::io::Read;
    let relative = safe_relative(bytes)?;
    // Resolution is constrained by an open directory capability, even if a parent
    // component is swapped for a symlink between validation and opening.
    let file = dir.open(relative).map_err(|e| {
        AppError::i18n(
            "FORBIDDEN_PATH",
            "storage.readInsideAuthorizedFailed",
            format!("无法在授权目录内读取文件：{e}"),
        )
        .with_params([("detail", e.to_string())])
    })?;
    if !file.metadata()?.is_file() {
        return Err(AppError::i18n(
            "UNSUPPORTED_CAPABILITY",
            "storage.notRegularFile",
            "不是普通文件",
        ));
    }
    let mut data = Vec::new();
    file.take((max + 1) as u64).read_to_end(&mut data)?;
    if data.len() > max {
        return Err(AppError::i18n(
            "CONTENT_LIMIT",
            "storage.fileExceedsReadLimit",
            "文件超过读取限制",
        ));
    }
    Ok(data)
}

pub fn link_beneath(root: &Path, bytes: &[u8]) -> Result<PathBuf> {
    let dir = cap_std::fs::Dir::open_ambient_dir(root, cap_std::ambient_authority())?;
    link_beneath_dir(&dir, bytes)
}

pub fn link_beneath_dir(dir: &cap_std::fs::Dir, bytes: &[u8]) -> Result<PathBuf> {
    let relative = safe_relative(bytes)?;
    Ok(dir.read_link_contents(relative)?)
}

/// 全系统统一的默认隐私排除模式（防止 `.env*` / 私钥文件落盘或外发模型）。
pub const DEFAULT_EXCLUSIONS: &[&str] = &[".env*", "*.pem", "*.key", "id_rsa", "id_ed25519"];

/// 跨 CLI 与桌面端共用的稳定 Hook 子命令识别标记（忽略大小写，兼容 `collate`、`Collate.exe`、
/// `collate.cmd`、`run-collate.mjs`、含空格引号路径及 JSON 序列化后的转义引号）。
pub const COLLATE_HOOK_SUBCOMMAND_MARKERS: &[&str] = &[
    "hook claude-pre-tool",
    "hook claude-post-tool",
    "hook claude-stop",
    "hook cursor-post-edit",
    "hook cursor-stop",
    "collate hook ",
    "collate\" hook ",
    "collate' hook ",
    "collate\\\" hook ",
    "collate.exe hook ",
    "collate.exe\" hook ",
    "collate.exe' hook ",
    "collate.exe\\\" hook ",
    "collate.cmd hook ",
    "collate.cmd\" hook ",
    "collate.cmd' hook ",
    "collate.cmd\\\" hook ",
];

/// 判断命令文本或 JSON 序列化片段是否包含 Collate 注册的 Agent Hook 调用。
pub fn text_contains_collate_hook(text: &str) -> bool {
    let lower = text.to_ascii_lowercase();
    COLLATE_HOOK_SUBCOMMAND_MARKERS
        .iter()
        .any(|marker| lower.contains(marker))
}

/// 跨 Core 与桌面端共用的无正则通配符路径排除匹配器（忽略大小写）。
/// 支持 `*`（单段内任意字符）、`?`（单段内单个字符）与 `**`（零层或多层目录），
/// 并保留 `[...]` 字面语义以防路径中含方括号被误当字符类。
pub fn excluded_by_patterns(patterns: &[String], path: &[u8]) -> bool {
    // 大小写折叠：排除规则是隐私边界，避免大小写不敏感文件系统上 .ENV 绕过 .env*。
    let normalized_path = String::from_utf8_lossy(path)
        .replace('\\', "/")
        .to_lowercase();
    let name = normalized_path.trim_start_matches("./").trim_matches('/');
    if name.is_empty() {
        return false;
    }
    let path_segs: Vec<&str> = name.split('/').filter(|s| !s.is_empty()).collect();
    patterns.iter().any(|p| {
        let normalized = p.trim().replace('\\', "/").to_lowercase();
        let pattern = normalized.trim_start_matches("./").trim_matches('/');
        if pattern.is_empty() {
            return false;
        }
        if !pattern.contains('/') {
            if pattern == "**" {
                return true;
            }
            return path_segs
                .iter()
                .any(|part| segment_wildcard_match(pattern, part));
        }
        let pat_segs: Vec<&str> = pattern.split('/').filter(|s| !s.is_empty()).collect();
        if pat_segs.is_empty() {
            return false;
        }
        // 逐级前缀匹配：保持 `docs/internal`、`dir/*` 对其子树目录的排除语义。
        (1..=path_segs.len()).any(|prefix_len| segments_match(&pat_segs, &path_segs[..prefix_len]))
    })
}

fn segments_match(pat_segs: &[&str], path_segs: &[&str]) -> bool {
    let (m, n) = (pat_segs.len(), path_segs.len());
    // dp[j] 表示 pat_segs[..i] 是否匹配 path_segs[..j]
    let mut prev = vec![false; n + 1];
    prev[0] = true;
    for &p in pat_segs.iter().take(m) {
        let mut curr = vec![false; n + 1];
        if p == "**" {
            // `**` 匹配 0 个或多个完整路径段（使 `**/*.env` 也能匹配根目录 `.env`）。
            curr[0] = prev[0];
            for j in 1..=n {
                curr[j] = prev[j] || curr[j - 1];
            }
        } else {
            for j in 1..=n {
                if prev[j - 1] && segment_wildcard_match(p, path_segs[j - 1]) {
                    curr[j] = true;
                }
            }
        }
        prev = curr;
    }
    prev[n]
}

fn segment_wildcard_match(pattern: &str, text: &str) -> bool {
    let p_chars: Vec<char> = pattern.chars().collect();
    let t_chars: Vec<char> = text.chars().collect();
    let (mut p, mut t, mut star, mut retry) = (0usize, 0usize, None, 0usize);
    while t < t_chars.len() {
        if p < p_chars.len() && p_chars[p] == '*' {
            star = Some(p);
            p += 1;
            retry = t;
        } else if p < p_chars.len() && (p_chars[p] == '?' || p_chars[p] == t_chars[t]) {
            p += 1;
            t += 1;
        } else if let Some(s) = star {
            retry += 1;
            t = retry;
            p = s + 1;
        } else {
            return false;
        }
    }
    while p < p_chars.len() && p_chars[p] == '*' {
        p += 1;
    }
    p == p_chars.len()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn strip_windows_verbatim_removes_drive_and_unc_prefixes_safely() {
        assert_eq!(
            strip_windows_verbatim(r"\\?\D:\MySpace\gitee"),
            r"D:\MySpace\gitee"
        );
        assert_eq!(strip_windows_verbatim(r"\\?\c:\work\repo"), r"c:\work\repo");
        assert_eq!(
            strip_windows_verbatim(r"\\?\UNC\server\share\proj"),
            r"\\server\share\proj"
        );
        assert_eq!(
            strip_windows_verbatim(r"\\?\unc\filesrv\repos"),
            r"\\filesrv\repos"
        );
        assert_eq!(
            strip_windows_verbatim(r"\\?\Volume{01234567-89ab-cdef-0123-456789abcdef}\repo"),
            r"\\?\Volume{01234567-89ab-cdef-0123-456789abcdef}\repo"
        );
        assert_eq!(
            strip_windows_verbatim("/Users/dev/gitee"),
            "/Users/dev/gitee"
        );
        assert_eq!(
            strip_windows_verbatim(r"D:\MySpace\gitee"),
            r"D:\MySpace\gitee"
        );
    }

    #[test]
    fn excluded_by_patterns_supports_globstar_and_question_mark() {
        let globstar = vec!["**/*.env".to_string()];
        assert!(excluded_by_patterns(&globstar, b".env"));
        assert!(excluded_by_patterns(&globstar, b".ENV"));
        assert!(excluded_by_patterns(&globstar, b"a/.env"));
        assert!(excluded_by_patterns(&globstar, b"a/b/c/.env"));
        assert!(!excluded_by_patterns(&globstar, b"a/b/env.ts"));

        let nested = vec!["src/**/secret?.json".to_string()];
        assert!(excluded_by_patterns(&nested, b"src/secret1.json"));
        assert!(excluded_by_patterns(&nested, b"src/a/b/secretA.json"));
        assert!(!excluded_by_patterns(&nested, b"src/a/b/secret12.json"));
        assert!(!excluded_by_patterns(&nested, b"other/secret1.json"));

        // 方括号继续按字面量匹配，不被误当作字符类。
        let literal_bracket = vec!["dir/[private]".to_string()];
        assert!(excluded_by_patterns(
            &literal_bracket,
            b"dir/[private]/a.txt"
        ));
        assert!(!excluded_by_patterns(
            &literal_bracket,
            b"dir/private/a.txt"
        ));
    }

    #[test]
    fn text_contains_collate_hook_matches_case_insensitively_and_ignores_unrelated_paths() {
        assert!(text_contains_collate_hook("collate hook claude-stop"));
        assert!(text_contains_collate_hook(
            "\"D:\\Tools\\Collate.exe\" hook custom"
        ));
        assert!(text_contains_collate_hook(
            r#"{"command":"\"D:\\Tools\\Collate.exe\" hook custom"}"#
        ));
        assert!(text_contains_collate_hook(
            "\"C:\\Users\\Alice\\AppData\\Local\\Programs\\Collate\\bin\\collate.cmd\" hook custom"
        ));
        assert!(text_contains_collate_hook(
            "node \"${CLAUDE_PLUGIN_ROOT}/bin/run-collate.mjs\" hook cursor-stop"
        ));
        assert!(!text_contains_collate_hook(
            "/Users/dev/work/collate/scripts/lint.sh"
        ));
        assert!(!text_contains_collate_hook("echo hello"));
    }
}
