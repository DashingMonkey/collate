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

/// 跨 Core 与桌面端共用的无正则通配符路径排除匹配器（忽略大小写）。
pub fn excluded_by_patterns(patterns: &[String], path: &[u8]) -> bool {
    // 大小写折叠：排除规则是隐私边界，避免大小写不敏感文件系统上 .ENV 绕过 .env*。
    let normalized_path = String::from_utf8_lossy(path)
        .replace('\\', "/")
        .to_lowercase();
    let name = normalized_path.trim_start_matches("./");
    patterns.iter().any(|p| {
        let normalized = p.trim().replace('\\', "/").to_lowercase();
        let pattern = normalized.trim_start_matches("./").trim_matches('/');
        if pattern.is_empty() {
            return false;
        }
        if !pattern.contains('/') {
            return name
                .split('/')
                .any(|part| wildcard_match(pattern.as_bytes(), part.as_bytes()));
        }
        name.match_indices('/')
            .map(|(i, _)| &name[..i])
            .chain(std::iter::once(name))
            .any(|prefix| wildcard_match(pattern.as_bytes(), prefix.as_bytes()))
    })
}

fn wildcard_match(pattern: &[u8], text: &[u8]) -> bool {
    let (mut p, mut t, mut star, mut retry) = (0, 0, None, 0);
    while t < text.len() {
        if p < pattern.len() && pattern[p] == b'*' {
            star = Some(p);
            p += 1;
            retry = t;
        } else if p < pattern.len() && pattern[p] == text[t] {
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
    while p < pattern.len() && pattern[p] == b'*' {
        p += 1;
    }
    p == pattern.len()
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
}
