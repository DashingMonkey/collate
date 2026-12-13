use crate::i18n::collate_error;
use chrono::Utc;
use collate_core::{error::AppError, git::GIT_STRIPPED_ENV_VARS};
use regex::Regex;
use serde::{Deserialize, Serialize};
use serde_json::Value;
use std::{
    collections::{BTreeSet, HashSet},
    fs,
    io::{self, Read, Write},
    path::{Component, Path, PathBuf},
    sync::{Arc, Mutex, OnceLock},
    time::Duration,
};
use tokio::process::Command;
use url::Url;
use uuid::Uuid;

pub const MAX_ZIP_ENTRIES: usize = 5000;
pub const MAX_ZIP_UNCOMPRESSED_BYTES: u64 = 200 * 1024 * 1024;

const KNOWN_CLI_TOOLS: &[&str] = &[
    "python3", "python", "node", "npm", "npx", "uv", "semgrep", "gitleaks", "trivy", "rg", "jq",
    "ruff", "eslint", "bandit", "cargo", "go",
];

const MANIFEST_NAMES: &[&str] = &[
    "package.json",
    "requirements.txt",
    "pyproject.toml",
    "Cargo.toml",
    "go.mod",
    "Gemfile",
];

fn frontmatter_re() -> &'static Regex {
    static RE: OnceLock<Regex> = OnceLock::new();
    RE.get_or_init(|| Regex::new(r"(?s)^---\r?\n(.*?)\r?\n---\r?\n?").unwrap())
}

fn shorthand_repo_re() -> &'static Regex {
    static RE: OnceLock<Regex> = OnceLock::new();
    RE.get_or_init(|| Regex::new(r"^[a-zA-Z0-9_.-]+/[a-zA-Z0-9_.-]+(/.*)?$").unwrap())
}

fn host_tree_re() -> &'static Regex {
    static RE: OnceLock<Regex> = OnceLock::new();
    RE.get_or_init(|| {
        Regex::new(r"^/([^/]+)/([^/]+)/(?:-/)?(tree|blob)/([^/]+)(?:/(.*))?$").unwrap()
    })
}

#[derive(Debug, Clone, Serialize, Deserialize, Default)]
#[serde(rename_all = "camelCase")]
pub struct DetectedTool {
    pub name: String,
    pub available: bool,
}

#[derive(Debug, Clone, Serialize, Deserialize, Default)]
#[serde(rename_all = "camelCase")]
pub struct SkillDependencyCheck {
    #[serde(skip_serializing_if = "Option::is_none")]
    pub compatibility: Option<String>,
    pub has_scripts: bool,
    pub manifest_files: Vec<String>,
    pub detected_tools: Vec<DetectedTool>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct Skill {
    pub id: String,
    pub name: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub slug: Option<String>,
    pub description: String,
    pub source: String,
    pub engine: String,
    /// 缺字段时保守禁用，避免不完整记录被静默注入评审提示词。
    #[serde(default)]
    pub enabled: bool,
    #[serde(default)]
    pub caps: Vec<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub origin: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub git_url: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub git_ref: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub subpath: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub commit_sha: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub custom_name: Option<bool>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub custom_description: Option<bool>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub dependencies: Option<SkillDependencyCheck>,
    pub updated_at: String,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
struct SkillRecord {
    #[serde(flatten)]
    skill: Skill,
    dir: String,
}

#[derive(Debug, Clone, Default)]
pub struct Frontmatter {
    pub name: Option<String>,
    pub description: Option<String>,
    pub compatibility: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ParsedGitSkillUrl {
    pub git_url: String,
    pub git_ref: Option<String>,
    pub subpath: Option<String>,
    pub display_url: String,
}

fn normalize_skill_cap(raw: &str) -> &str {
    match raw {
        "readonly" | "只读工具" => "readonly",
        "subagent" | "子代理" => "subagent",
        "bash" | "Bash" => "bash",
        "write" | "写文件" => "write",
        "interactive" | "交互提问" => "interactive",
        "sandbox" | "沙箱" => "sandbox",
        other => other,
    }
}

pub fn parse_frontmatter(md: &str) -> Frontmatter {
    let Some(caps) = frontmatter_re().captures(md) else {
        return Frontmatter::default();
    };
    let body = caps.get(1).map(|m| m.as_str()).unwrap_or("");
    let lines: Vec<&str> = body.lines().collect();
    let mut out = Frontmatter::default();
    let mut i = 0;
    while i < lines.len() {
        let line = lines[i];
        let parsed = line.split_once(':').and_then(|(k, v)| {
            matches!(k, "name" | "description" | "compatibility").then_some((k, v.trim()))
        });
        if let Some((key, raw)) = parsed {
            let value = if matches!(raw, ">" | "|" | ">-" | "|-") {
                let mut folded = Vec::new();
                while i + 1 < lines.len()
                    && lines[i + 1].starts_with(|c: char| c.is_ascii_whitespace())
                {
                    i += 1;
                    folded.push(lines[i].trim());
                }
                folded.join(" ").trim().to_string()
            } else {
                raw.trim_matches(|c| c == '"' || c == '\'').to_string()
            };
            match key {
                "name" => out.name = Some(value),
                "description" => out.description = Some(value),
                "compatibility" => out.compatibility = Some(value),
                _ => {}
            }
        }
        i += 1;
    }
    out
}

pub fn strip_frontmatter(md: &str) -> String {
    frontmatter_re().replace(md, "").trim().to_string()
}

fn validate_ssh_git_url(trimmed: &str) -> Result<(), AppError> {
    if trimmed.chars().any(|c| c.is_whitespace() || c.is_control()) {
        return Err(collate_error(
            "INVALID_ARGUMENT",
            "skills.invalidGitUrl",
            &[],
        ));
    }
    if trimmed.starts_with("ssh://") {
        let parsed = Url::parse(trimmed)
            .map_err(|_| collate_error("INVALID_ARGUMENT", "skills.invalidGitUrl", &[]))?;
        if parsed.password().is_some() || parsed.query().is_some() || parsed.fragment().is_some() {
            return Err(collate_error(
                "INVALID_ARGUMENT",
                "skills.gitUrlHasSecrets",
                &[],
            ));
        }
        let Some(host) = parsed.host_str() else {
            return Err(collate_error(
                "INVALID_ARGUMENT",
                "skills.invalidGitUrl",
                &[],
            ));
        };
        let clean_path = parsed.path().trim_matches('/');
        if host.is_empty()
            || host.starts_with('-')
            || parsed.username().starts_with('-')
            || clean_path.is_empty()
        {
            return Err(collate_error(
                "INVALID_ARGUMENT",
                "skills.invalidGitUrl",
                &[],
            ));
        }
        return Ok(());
    }
    // SCP 风格：git@<host>:<repo-path>
    let rest = &trimmed["git@".len()..];
    let Some((host, repo_path)) = rest.split_once(':') else {
        return Err(collate_error(
            "INVALID_ARGUMENT",
            "skills.invalidGitUrl",
            &[],
        ));
    };
    let host_valid = !host.is_empty()
        && !host.starts_with('-')
        && host
            .chars()
            .all(|c| c.is_ascii_alphanumeric() || matches!(c, '.' | '-' | '_'));
    let path_valid = !repo_path.is_empty()
        && !repo_path.starts_with('-')
        && !repo_path.contains('?')
        && !repo_path.contains('#');
    if !host_valid || !path_valid {
        return Err(collate_error(
            "INVALID_ARGUMENT",
            "skills.invalidGitUrl",
            &[],
        ));
    }
    Ok(())
}

fn validate_git_clone_url(url: &str) -> Result<(), AppError> {
    let trimmed = url.trim();
    if trimmed != url || trimmed.is_empty() {
        return Err(collate_error(
            "INVALID_ARGUMENT",
            "skills.invalidGitUrl",
            &[],
        ));
    }
    if trimmed.starts_with("git@") || trimmed.starts_with("ssh://") {
        return validate_ssh_git_url(trimmed);
    }
    if !trimmed.starts_with("https://") {
        return Err(collate_error(
            "INVALID_ARGUMENT",
            "skills.gitCloneProtocol",
            &[],
        ));
    }
    if trimmed.chars().any(|c| c.is_whitespace() || c.is_control()) {
        return Err(collate_error(
            "INVALID_ARGUMENT",
            "skills.invalidGitUrl",
            &[],
        ));
    }
    let parsed = Url::parse(trimmed)
        .map_err(|_| collate_error("INVALID_ARGUMENT", "skills.invalidGitUrl", &[]))?;
    if !parsed.username().is_empty()
        || parsed.password().is_some()
        || parsed.query().is_some()
        || parsed.fragment().is_some()
    {
        return Err(collate_error(
            "INVALID_ARGUMENT",
            "skills.gitUrlHasSecrets",
            &[],
        ));
    }
    let Some(host) = parsed.host_str() else {
        return Err(collate_error(
            "INVALID_ARGUMENT",
            "skills.invalidGitUrl",
            &[],
        ));
    };
    if host.is_empty() || host.starts_with('-') || parsed.path().trim_matches('/').is_empty() {
        return Err(collate_error(
            "INVALID_ARGUMENT",
            "skills.invalidGitUrl",
            &[],
        ));
    }
    Ok(())
}

pub fn parse_git_skill_url(
    raw_url: &str,
    explicit_subpath: Option<&str>,
) -> Result<ParsedGitSkillUrl, AppError> {
    let trimmed = raw_url.trim();
    if trimmed.is_empty() {
        return Err(collate_error("INVALID_ARGUMENT", "skills.enterGitUrl", &[]));
    }
    let explicit = explicit_subpath.map(str::trim).filter(|s| !s.is_empty());

    if shorthand_repo_re().is_match(trimmed) {
        let parts: Vec<&str> = trimmed.split('/').filter(|p| !p.is_empty()).collect();
        let repo_url = format!("https://github.com/{}/{}", parts[0], parts[1]);
        let rest = parts[2..].join("/");
        let subpath = explicit
            .map(String::from)
            .or_else(|| (!rest.is_empty()).then_some(rest));
        let display_url = match &subpath {
            Some(sub) => format!("{repo_url}/tree/HEAD/{sub}"),
            None => repo_url.clone(),
        };
        return Ok(ParsedGitSkillUrl {
            git_url: repo_url,
            git_ref: None,
            subpath,
            display_url,
        });
    }

    if trimmed.starts_with("git@") || trimmed.starts_with("ssh://") {
        validate_ssh_git_url(trimmed)?;
        return Ok(ParsedGitSkillUrl {
            git_url: trimmed.to_string(),
            git_ref: None,
            subpath: explicit.map(String::from),
            display_url: trimmed.to_string(),
        });
    }

    if !trimmed.to_ascii_lowercase().starts_with("https://") {
        return Err(collate_error(
            "INVALID_ARGUMENT",
            "skills.unsupportedGitUrl",
            &[],
        ));
    }

    let parsed = Url::parse(trimmed)
        .map_err(|_| collate_error("INVALID_ARGUMENT", "skills.invalidGitUrl", &[]))?;
    if !parsed.username().is_empty()
        || parsed.password().is_some()
        || parsed.query().is_some()
        || parsed.fragment().is_some()
    {
        return Err(collate_error(
            "INVALID_ARGUMENT",
            "skills.gitUrlHasSecrets",
            &[],
        ));
    }

    let origin = parsed.origin().ascii_serialization();
    let clean_path = parsed.path().trim_end_matches('/');

    if let Some(caps) = host_tree_re().captures(clean_path) {
        let owner = &caps[1];
        let repo_raw = &caps[2];
        let kind = &caps[3];
        let git_ref = &caps[4];
        let rest_raw = caps.get(5).map(|m| m.as_str()).unwrap_or("");
        let repo = repo_raw
            .strip_suffix(".git")
            .or_else(|| repo_raw.strip_suffix(".GIT"))
            .unwrap_or(repo_raw);
        if git_ref.is_empty()
            || git_ref.starts_with('-')
            || git_ref.contains("..")
            || git_ref.chars().any(char::is_whitespace)
        {
            return Err(collate_error(
                "INVALID_ARGUMENT",
                "skills.invalidRefName",
                &[],
            ));
        }
        let mut inferred = rest_raw.trim_matches('/').to_string();
        if kind == "blob" {
            let lower = inferred.to_ascii_lowercase();
            if lower == "skill.md" {
                inferred.clear();
            } else if lower.ends_with("/skill.md") {
                inferred.truncate(inferred.len() - "/skill.md".len());
            }
        }
        let git_url = format!("{origin}/{owner}/{repo}");
        let subpath = explicit
            .map(String::from)
            .or_else(|| (!inferred.is_empty()).then_some(inferred));
        let display_url = match &subpath {
            Some(sub) => format!("{git_url}/tree/{git_ref}/{sub}"),
            None => format!("{git_url}/tree/{git_ref}"),
        };
        return Ok(ParsedGitSkillUrl {
            git_url,
            git_ref: Some(git_ref.to_string()),
            subpath,
            display_url,
        });
    }

    let stripped = clean_path
        .strip_suffix(".git")
        .or_else(|| clean_path.strip_suffix(".GIT"))
        .unwrap_or(clean_path);
    let normalized = format!("{origin}{stripped}");
    let subpath = explicit.map(String::from);
    let display_url = match &subpath {
        Some(sub) => format!("{normalized}/tree/HEAD/{sub}"),
        None => normalized.clone(),
    };
    Ok(ParsedGitSkillUrl {
        git_url: normalized,
        git_ref: None,
        subpath,
        display_url,
    })
}

fn detect_caps(md: &str) -> Vec<String> {
    let mut caps = Vec::new();
    let mut push = |c: &str| {
        if !caps.iter().any(|x| x == c) {
            caps.push(c.to_string());
        }
    };
    push("readonly");
    let lower = md.to_ascii_lowercase();
    if md.contains("子代理")
        || md.contains("派发")
        || lower.contains("subagent")
        || lower.contains("sub-agent")
        || lower.contains("task 工具")
        || lower.contains("parallel")
    {
        push("subagent");
    }
    if lower.contains("bash")
        || lower.contains("shell")
        || md.contains("命令行")
        || md.contains("执行命令")
        || lower.contains("git diff")
        || lower.contains("git status")
    {
        push("bash");
    }
    if md.contains("写文件")
        || md.contains("修改文件")
        || md.contains("修复")
        || lower.contains("edit")
        || lower.contains("write")
        || lower.contains("patch")
        || lower.contains("apply_ops")
    {
        push("write");
    }
    if lower.contains("askuserquestion")
        || md.contains("提问")
        || md.contains("询问")
        || md.contains("交互")
        || md.contains("问一次")
    {
        push("interactive");
    }
    if md.contains("沙箱")
        || md.contains("隔离")
        || md.contains("禁用网络")
        || lower.contains("sandbox")
        || lower.contains("scratch")
    {
        push("sandbox");
    }
    caps
}

fn command_exists(bin: &str) -> bool {
    let Some(path_env) = std::env::var_os("PATH") else {
        return false;
    };
    let exts: Vec<String> = if cfg!(windows) {
        std::env::var("PATHEXT")
            .unwrap_or_else(|_| ".EXE;.CMD;.BAT;.COM".to_string())
            .split(';')
            .filter(|s| !s.is_empty())
            .map(String::from)
            .collect()
    } else {
        vec![String::new()]
    };
    for dir in std::env::split_paths(&path_env) {
        for ext in &exts {
            let full = dir.join(format!("{bin}{ext}"));
            if let Ok(meta) = fs::metadata(&full)
                && meta.is_file()
            {
                #[cfg(unix)]
                {
                    use std::os::unix::fs::PermissionsExt;
                    if meta.permissions().mode() & 0o111 != 0 {
                        return true;
                    }
                }
                #[cfg(not(unix))]
                {
                    return true;
                }
            }
        }
    }
    false
}

fn contains_word_ci(haystack: &str, word: &str) -> bool {
    let re = Regex::new(&format!(r"(?i)\b{}\b", regex::escape(word))).ok();
    re.is_some_and(|r| r.is_match(haystack))
}

pub fn inspect_skill_dependencies(dir: &Path, md: &str) -> SkillDependencyCheck {
    let fm = parse_frontmatter(md);
    let mut has_scripts = false;
    let mut manifest_files = Vec::new();
    let mut tool_hints = BTreeSet::new();

    fn walk(
        root: &Path,
        current: &Path,
        depth: usize,
        has_scripts: &mut bool,
        manifest_files: &mut Vec<String>,
        tool_hints: &mut BTreeSet<String>,
    ) {
        if depth > 3 {
            return;
        }
        let Ok(entries) = fs::read_dir(current) else {
            return;
        };
        for entry in entries.flatten() {
            let name = entry.file_name().to_string_lossy().to_string();
            if name == ".git" || name == "node_modules" {
                continue;
            }
            let path = entry.path();
            let Ok(ft) = entry.file_type() else { continue };
            if ft.is_dir() {
                if name == "scripts" {
                    *has_scripts = true;
                }
                walk(
                    root,
                    &path,
                    depth + 1,
                    has_scripts,
                    manifest_files,
                    tool_hints,
                );
                continue;
            }
            if MANIFEST_NAMES.contains(&name.as_str())
                && let Ok(rel) = path.strip_prefix(root)
            {
                manifest_files.push(rel.to_string_lossy().replace('\\', "/"));
            }
            let lower = name.to_ascii_lowercase();
            if lower.ends_with(".py")
                || lower.ends_with(".sh")
                || lower.ends_with(".bash")
                || lower.ends_with(".zsh")
                || lower.ends_with(".mjs")
                || lower.ends_with(".cjs")
                || lower.ends_with(".js")
                || lower.ends_with(".ts")
            {
                *has_scripts = true;
                if lower.ends_with(".py") {
                    tool_hints.insert("python3".to_string());
                } else if lower.ends_with(".mjs")
                    || lower.ends_with(".cjs")
                    || lower.ends_with(".js")
                    || lower.ends_with(".ts")
                {
                    tool_hints.insert("node".to_string());
                }
            }
        }
    }

    walk(
        dir,
        dir,
        0,
        &mut has_scripts,
        &mut manifest_files,
        &mut tool_hints,
    );

    if let Some(compat) = &fm.compatibility {
        for tool in KNOWN_CLI_TOOLS {
            if contains_word_ci(compat, tool) {
                tool_hints.insert((*tool).to_string());
            }
        }
    }
    for tool in ["semgrep", "gitleaks", "trivy", "bandit", "ruff"] {
        if contains_word_ci(md, tool) {
            tool_hints.insert(tool.to_string());
        }
    }
    if manifest_files.iter().any(|f| f.ends_with("package.json")) {
        tool_hints.insert("node".to_string());
    }
    if manifest_files
        .iter()
        .any(|f| f.ends_with("requirements.txt") || f.ends_with("pyproject.toml"))
    {
        tool_hints.insert("python3".to_string());
    }

    manifest_files.sort();
    let detected_tools = tool_hints
        .into_iter()
        .map(|name| {
            let available = command_exists(&name);
            DetectedTool { name, available }
        })
        .collect();

    SkillDependencyCheck {
        compatibility: fm.compatibility,
        has_scripts,
        manifest_files,
        detected_tools,
    }
}

fn safe_name(name: &str) -> String {
    let mut out = String::new();
    let mut last_dash = false;
    for ch in name.chars() {
        if ch.is_ascii_alphanumeric() || matches!(ch, '_' | '.' | '-') {
            out.push(ch);
            last_dash = false;
        } else if !last_dash {
            out.push('-');
            last_dash = true;
        }
    }
    let trimmed = out.trim_matches(|c| c == '-' || c == '.');
    let sliced: String = trimmed.chars().take(80).collect();
    if sliced.is_empty() {
        "skill".to_string()
    } else {
        sliced
    }
}

fn is_regular_file_no_symlink(path: &Path) -> bool {
    fs::symlink_metadata(path).is_ok_and(|meta| meta.is_file())
}

fn is_real_dir_no_symlink(path: &Path) -> bool {
    fs::symlink_metadata(path).is_ok_and(|meta| meta.is_dir())
}

fn find_skill_dir(root: &Path) -> Option<PathBuf> {
    if is_regular_file_no_symlink(&root.join("SKILL.md")) {
        return Some(root.to_path_buf());
    }
    let entries = fs::read_dir(root).ok()?;
    for entry in entries.flatten() {
        let child = entry.path();
        if !is_real_dir_no_symlink(&child) {
            continue;
        }
        if is_regular_file_no_symlink(&child.join("SKILL.md")) {
            return Some(child);
        }
        let nested = child.join("skills");
        if is_real_dir_no_symlink(&nested)
            && let Ok(sub) = fs::read_dir(&nested)
        {
            for s in sub.flatten() {
                let sp = s.path();
                if is_real_dir_no_symlink(&sp) && is_regular_file_no_symlink(&sp.join("SKILL.md")) {
                    return Some(sp);
                }
            }
        }
    }
    None
}

/// 规范化可能尚未存在的路径：显式拒绝 `..`，对最近已存在的祖先执行 `canonicalize`，再拼接剩余正常段。
fn canonicalize_soft(path: &Path) -> io::Result<PathBuf> {
    if !path.is_absolute() || path.components().any(|c| matches!(c, Component::ParentDir)) {
        return Err(io::Error::new(
            io::ErrorKind::InvalidInput,
            "path must be absolute without parent traversal",
        ));
    }
    if path.exists() {
        return fs::canonicalize(path);
    }
    let mut missing = Vec::new();
    let mut cur = path;
    loop {
        if cur.exists() {
            let mut resolved = fs::canonicalize(cur)?;
            for seg in missing.into_iter().rev() {
                resolved.push(seg);
            }
            return Ok(resolved);
        }
        let Some(name) = cur.file_name() else {
            return Err(io::Error::new(
                io::ErrorKind::NotFound,
                "no existing ancestor",
            ));
        };
        missing.push(name.to_os_string());
        let Some(parent) = cur.parent() else {
            return Err(io::Error::new(
                io::ErrorKind::NotFound,
                "no existing ancestor",
            ));
        };
        cur = parent;
    }
}

/// 校验子路径严格落在仓库根目录内，阻止 `..`、绝对路径、反斜杠或符号链接逃逸。
pub fn resolve_skill_subpath(root: &Path, subpath: Option<&str>) -> Result<PathBuf, AppError> {
    let real_root = fs::canonicalize(root)
        .map_err(|_| collate_error("INVALID_ARGUMENT", "skills.subpathNotFound", &[]))?;
    let Some(raw) = subpath.map(str::trim).filter(|s| !s.is_empty()) else {
        return Ok(real_root);
    };
    if raw.contains('\0') || raw.contains('\\') || Path::new(raw).is_absolute() {
        return Err(collate_error(
            "INVALID_ARGUMENT",
            "skills.invalidSubpath",
            &[],
        ));
    }
    let segments: Vec<&str> = raw.split('/').filter(|s| !s.is_empty()).collect();
    if segments.iter().any(|p| *p == ".." || *p == ".") {
        return Err(collate_error(
            "INVALID_ARGUMENT",
            "skills.relativeSubpath",
            &[],
        ));
    }
    let mut candidate = real_root.clone();
    for seg in &segments {
        candidate.push(seg);
    }
    if !candidate.starts_with(&real_root) {
        return Err(collate_error(
            "INVALID_ARGUMENT",
            "skills.subpathOutOfRepo",
            &[],
        ));
    }
    let real_candidate = fs::canonicalize(&candidate)
        .map_err(|_| collate_error("INVALID_ARGUMENT", "skills.subpathNotFound", &[]))?;
    if !real_candidate.starts_with(&real_root) {
        return Err(collate_error(
            "INVALID_ARGUMENT",
            "skills.subpathSymlinkEscape",
            &[],
        ));
    }
    Ok(real_candidate)
}

fn copy_dir_recursive(src: &Path, dst: &Path) -> io::Result<()> {
    fs::create_dir_all(dst)?;
    for entry in fs::read_dir(src)? {
        let entry = entry?;
        let name = entry.file_name();
        if name == ".git" {
            continue;
        }
        let ft = entry.file_type()?;
        let from = entry.path();
        let to = dst.join(name);
        if ft.is_dir() {
            copy_dir_recursive(&from, &to)?;
        } else if ft.is_file() {
            fs::copy(&from, &to)?;
            // 技能目录仅承载只读提示与参考文本，复制到应用数据目录后统一去除可执行位。
            #[cfg(unix)]
            {
                use std::os::unix::fs::PermissionsExt;
                if let Ok(meta) = fs::metadata(&to) {
                    let mode = meta.permissions().mode() & !0o111;
                    let _ = fs::set_permissions(&to, fs::Permissions::from_mode(mode));
                }
            }
        }
    }
    Ok(())
}

/// 与目标目录同级的临时名，保证 rename 不跨卷。
fn sibling_path(dir: &Path, tag: &str) -> PathBuf {
    let name = dir.file_name().and_then(|s| s.to_str()).unwrap_or("skill");
    dir.with_file_name(format!(".{name}.{tag}-{}", Uuid::new_v4()))
}

fn storage_error(e: io::Error) -> AppError {
    AppError::i18n("STORAGE_ERROR", "generic.operationFailed", e.to_string())
}

/// 用已就绪的临时目录整体替换目标目录；替换失败时恢复原目录。
fn replace_dir(staged: &Path, target: &Path) -> Result<(), AppError> {
    let backup = sibling_path(target, "backup");
    let had_target = target.exists();
    if had_target {
        fs::rename(target, &backup).map_err(storage_error)?;
    }
    match fs::rename(staged, target) {
        Ok(()) => {
            if had_target {
                let _ = fs::remove_dir_all(&backup);
            }
            Ok(())
        }
        Err(e) => {
            let restored = if had_target {
                fs::rename(&backup, target).is_ok()
            } else {
                true
            };
            let _ = fs::remove_dir_all(staged);
            if !restored {
                // 回滚也失败时必须把备份位置告诉用户，不能只回一个泛化错误。
                let backup_display = backup.display().to_string();
                return Err(AppError::i18n(
                    "STORAGE_ERROR",
                    "skills.replaceRollbackFailed",
                    format!("技能目录替换失败，原目录保留在 {backup_display}：{e}"),
                )
                .with_params([("backup", backup_display)]));
            }
            Err(storage_error(e))
        }
    }
}

pub fn extract_zip_safe(
    zip_path: &Path,
    target: &Path,
    max_entries: usize,
    max_bytes: u64,
) -> Result<(), AppError> {
    let file = fs::File::open(zip_path).map_err(|e| {
        AppError::i18n("INVALID_ARGUMENT", "generic.operationFailed", e.to_string())
    })?;
    let mut archive = zip::ZipArchive::new(file).map_err(|e| {
        AppError::i18n("INVALID_ARGUMENT", "generic.operationFailed", e.to_string())
    })?;

    if archive.len() > max_entries {
        let limit_s = max_entries.to_string();
        return Err(collate_error(
            "CONTENT_LIMIT",
            "skills.zipTooManyEntries",
            &[("limit", &limit_s)],
        ));
    }

    fs::create_dir_all(target)
        .map_err(|e| AppError::i18n("STORAGE_ERROR", "generic.operationFailed", e.to_string()))?;
    let resolved_root = fs::canonicalize(target)
        .map_err(|e| AppError::i18n("STORAGE_ERROR", "generic.operationFailed", e.to_string()))?;

    let mut total_declared: u64 = 0;
    for i in 0..archive.len() {
        let entry = archive.by_index(i).map_err(|e| {
            AppError::i18n("INVALID_ARGUMENT", "generic.operationFailed", e.to_string())
        })?;
        let raw_name = entry.name().map_err(|e| {
            AppError::i18n("INVALID_ARGUMENT", "generic.operationFailed", e.to_string())
        })?;
        let has_win_drive = raw_name.len() >= 2
            && raw_name.as_bytes()[0].is_ascii_alphabetic()
            && raw_name.as_bytes()[1] == b':';
        if raw_name.contains('\0')
            || raw_name.contains('\\')
            || raw_name.starts_with('/')
            || has_win_drive
        {
            return Err(collate_error(
                "INVALID_ARGUMENT",
                "skills.zipUnsafePath",
                &[],
            ));
        }
        if let Some(mode) = entry.unix_mode()
            && (mode & 0o170000) == 0o120000
        {
            return Err(collate_error("INVALID_ARGUMENT", "skills.zipSymlink", &[]));
        }
        let segments: Vec<&str> = raw_name.split('/').filter(|s| !s.is_empty()).collect();
        if segments.contains(&"..") {
            return Err(collate_error(
                "INVALID_ARGUMENT",
                "skills.zipTraversal",
                &[],
            ));
        }
        total_declared = total_declared.saturating_add(entry.size());
        if total_declared > max_bytes {
            return Err(collate_error("CONTENT_LIMIT", "skills.zipTooLarge", &[]));
        }
    }

    let mut total_written: u64 = 0;
    for i in 0..archive.len() {
        let mut entry = archive.by_index(i).map_err(|e| {
            AppError::i18n("INVALID_ARGUMENT", "generic.operationFailed", e.to_string())
        })?;
        let raw_name = entry
            .name()
            .map_err(|e| {
                AppError::i18n("INVALID_ARGUMENT", "generic.operationFailed", e.to_string())
            })?
            .into_owned();
        let segments: Vec<&str> = raw_name.split('/').filter(|s| !s.is_empty()).collect();
        if segments.is_empty() {
            continue;
        }
        let mut dest = resolved_root.clone();
        for seg in &segments {
            dest.push(seg);
        }
        if !dest.starts_with(&resolved_root) {
            return Err(collate_error(
                "INVALID_ARGUMENT",
                "skills.zipOutOfTarget",
                &[],
            ));
        }
        if entry.is_dir() {
            fs::create_dir_all(&dest).map_err(|e| {
                AppError::i18n("STORAGE_ERROR", "generic.operationFailed", e.to_string())
            })?;
        } else {
            if let Some(parent) = dest.parent() {
                fs::create_dir_all(parent).map_err(|e| {
                    AppError::i18n("STORAGE_ERROR", "generic.operationFailed", e.to_string())
                })?;
            }
            let mut out = fs::File::create(&dest).map_err(|e| {
                AppError::i18n("STORAGE_ERROR", "generic.operationFailed", e.to_string())
            })?;
            let mut buf = [0u8; 8192];
            loop {
                let n = entry.read(&mut buf).map_err(|e| {
                    AppError::i18n("INVALID_ARGUMENT", "generic.operationFailed", e.to_string())
                })?;
                if n == 0 {
                    break;
                }
                total_written = total_written.saturating_add(n as u64);
                if total_written > max_bytes {
                    return Err(collate_error("CONTENT_LIMIT", "skills.zipTooLarge", &[]));
                }
                out.write_all(&buf[..n]).map_err(|e| {
                    AppError::i18n("STORAGE_ERROR", "generic.operationFailed", e.to_string())
                })?;
            }
        }
    }
    Ok(())
}

fn apply_hardened_git_env(cmd: &mut Command) {
    for key in GIT_STRIPPED_ENV_VARS {
        cmd.env_remove(key);
    }
    cmd.env_remove("GIT_CONFIG_GLOBAL")
        .env_remove("GIT_CONFIG_SYSTEM")
        .env("GIT_OPTIONAL_LOCKS", "0")
        .env("GIT_TERMINAL_PROMPT", "0")
        .env("GIT_HTTP_LOW_SPEED_LIMIT", "1")
        .env("GIT_HTTP_LOW_SPEED_TIME", "60")
        .env("LC_ALL", "C");
}

async fn git_clone(
    git_bin: Option<&Path>,
    url: &str,
    target: &Path,
    git_ref: Option<&str>,
) -> Result<(), AppError> {
    validate_git_clone_url(url)?;
    if let Some(r) = git_ref
        && (r.starts_with('-') || r.chars().any(char::is_whitespace))
    {
        return Err(collate_error(
            "INVALID_ARGUMENT",
            "skills.gitCloneInvalidRef",
            &[],
        ));
    }
    let mut cmd = match git_bin {
        Some(bin) => Command::new(bin),
        None => Command::new("git"),
    };
    apply_hardened_git_env(&mut cmd);
    // 禁用 fsmonitor 与 symlinks：防止不可信远端技能仓库通过钩子 RCE 或符号链接逃逸读取宿主文件。
    cmd.args([
        "-c",
        "core.fsmonitor=false",
        "-c",
        "core.symlinks=false",
        "clone",
        "--depth",
        "1",
    ]);
    if let Some(r) = git_ref {
        cmd.args(["--branch", r]);
    }
    cmd.arg("--").arg(url).arg(target);
    cmd.stdout(std::process::Stdio::null())
        .stderr(std::process::Stdio::null());
    #[cfg(windows)]
    {
        cmd.creation_flags(0x08000000);
    }
    let mut child = cmd
        .spawn()
        .map_err(|_| collate_error("INTERNAL_ERROR", "skills.gitCloneSpawnFailed", &[]))?;
    match tokio::time::timeout(Duration::from_secs(120), child.wait()).await {
        Ok(Ok(status)) if status.success() => Ok(()),
        Ok(Ok(status)) => {
            let code_s = status.code().unwrap_or(-1).to_string();
            Err(collate_error(
                "NETWORK_ERROR",
                "skills.gitCloneFailed",
                &[("code", &code_s)],
            ))
        }
        Ok(Err(_)) => Err(collate_error(
            "INTERNAL_ERROR",
            "skills.gitCloneSpawnFailed",
            &[],
        )),
        Err(_) => {
            let _ = child.kill().await;
            Err(collate_error(
                "NETWORK_ERROR",
                "skills.gitCloneTimeout",
                &[],
            ))
        }
    }
}

async fn git_head_short(git_bin: Option<&Path>, repo_dir: &Path) -> Option<String> {
    let mut cmd = match git_bin {
        Some(bin) => Command::new(bin),
        None => Command::new("git"),
    };
    apply_hardened_git_env(&mut cmd);
    cmd.args(["-c", "core.fsmonitor=false"])
        .arg("-C")
        .arg(repo_dir)
        .args(["rev-parse", "--short", "HEAD"]);
    #[cfg(windows)]
    {
        cmd.creation_flags(0x08000000);
    }
    let output = cmd.output().await.ok()?;
    if !output.status.success() {
        return None;
    }
    let text = String::from_utf8_lossy(&output.stdout).trim().to_string();
    (!text.is_empty()).then_some(text)
}

fn build_native_skill_markdown(name: &str, description: &str, body: &str) -> String {
    let esc = |s: &str| {
        s.replace("\r\n", " ")
            .replace('\n', " ")
            .replace('"', "\\\"")
            .trim()
            .to_string()
    };
    format!(
        "---\nname: \"{}\"\ndescription: \"{}\"\n---\n\n{}\n",
        esc(name),
        esc(description),
        body.trim()
    )
}

#[derive(Clone)]
pub struct SkillStore {
    data_root: PathBuf,
    skills_root: PathBuf,
    registry_file: PathBuf,
    registry_lock: Arc<Mutex<()>>,
    /// 上次读取时无法反序列化的原始记录；写回时原样保留，避免静默丢失。
    invalid_records: Arc<Mutex<Vec<Value>>>,
}

impl SkillStore {
    pub fn new(data_root: PathBuf) -> Self {
        let skills_root = data_root.join("skills");
        let registry_file = data_root.join("skills.json");
        let store = Self {
            data_root,
            skills_root,
            registry_file,
            registry_lock: Arc::new(Mutex::new(())),
            invalid_records: Arc::new(Mutex::new(Vec::new())),
        };
        store.recover_temp_dirs();
        store
    }

    /// 清理上次替换中断留下的暂存目录；若原目录缺失则先恢复备份。
    fn recover_temp_dirs(&self) {
        let Ok(entries) = fs::read_dir(&self.skills_root) else {
            return;
        };
        for entry in entries.flatten() {
            let name = entry.file_name();
            let name = name.to_string_lossy();
            let Some(rest) = name.strip_prefix('.') else {
                continue;
            };
            if let Some((target, _)) = rest.rsplit_once(".backup-") {
                if target.is_empty() {
                    continue;
                }
                let target_path = self.skills_root.join(target);
                if target_path.exists() {
                    let _ = fs::remove_dir_all(entry.path());
                } else {
                    let _ = fs::rename(entry.path(), &target_path);
                }
            } else if rest.contains(".staging-") {
                let _ = fs::remove_dir_all(entry.path());
            }
        }
    }

    /// 注册表里的目录必须严格位于 skills_root 内：拒绝 `..`、符号链接逃逸与根目录本身，防止被篡改的注册表读写/删除任意路径。
    fn validated_dir(&self, rec: &SkillRecord) -> Result<PathBuf, AppError> {
        let dir = PathBuf::from(&rec.dir);
        if !dir.is_absolute()
            || dir.components().any(|c| matches!(c, Component::ParentDir))
            || fs::symlink_metadata(&dir).is_ok_and(|m| m.file_type().is_symlink())
        {
            return Err(collate_error("STORAGE_ERROR", "skills.invalidDir", &[]));
        }
        let resolved_root = canonicalize_soft(&self.skills_root)
            .map_err(|_| collate_error("STORAGE_ERROR", "skills.invalidDir", &[]))?;
        let resolved_dir = canonicalize_soft(&dir)
            .map_err(|_| collate_error("STORAGE_ERROR", "skills.invalidDir", &[]))?;
        if !resolved_dir.starts_with(&resolved_root) || resolved_dir == resolved_root {
            return Err(collate_error("STORAGE_ERROR", "skills.invalidDir", &[]));
        }
        Ok(resolved_dir)
    }

    fn read_registry(&self) -> Result<Vec<SkillRecord>, AppError> {
        *self
            .invalid_records
            .lock()
            .unwrap_or_else(|e| e.into_inner()) = Vec::new();
        let raw = match fs::read_to_string(&self.registry_file) {
            Ok(s) => s,
            Err(e) if e.kind() == io::ErrorKind::NotFound => return Ok(Vec::new()),
            Err(_) => {
                return Err(collate_error(
                    "STORAGE_ERROR",
                    "skills.registryReadFailed",
                    &[],
                ));
            }
        };
        let values = serde_json::from_str::<Vec<Value>>(&raw)
            .map_err(|_| collate_error("STORAGE_ERROR", "skills.registryCorrupt", &[]))?;
        let mut recs = Vec::with_capacity(values.len());
        let mut invalid = Vec::new();
        for value in values {
            match serde_json::from_value::<SkillRecord>(value.clone()) {
                Ok(rec) => recs.push(rec),
                Err(_) => invalid.push(value),
            }
        }
        if !invalid.is_empty() {
            // 便于排查的副本；原始记录仍会在下次写回时保留在 skills.json 中。
            if let Ok(text) = serde_json::to_string_pretty(&invalid) {
                let _ = fs::write(self.data_root.join("skills.invalid.json"), text);
            }
        }
        *self
            .invalid_records
            .lock()
            .unwrap_or_else(|e| e.into_inner()) = invalid;
        for rec in &mut recs {
            rec.skill.engine = "native".to_string();
            let mut seen = HashSet::new();
            rec.skill.caps = rec
                .skill
                .caps
                .iter()
                .map(|c| normalize_skill_cap(c).to_string())
                .filter(|c| seen.insert(c.clone()))
                .collect();
        }
        Ok(recs)
    }

    fn write_registry(&self, recs: &[SkillRecord]) -> Result<(), AppError> {
        fs::create_dir_all(&self.data_root).map_err(|e| {
            AppError::i18n("STORAGE_ERROR", "generic.operationFailed", e.to_string())
        })?;
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            let _ = fs::set_permissions(&self.data_root, fs::Permissions::from_mode(0o700));
        }
        let mut values = Vec::with_capacity(recs.len());
        for rec in recs {
            values.push(serde_json::to_value(rec)?);
        }
        values.extend(
            self.invalid_records
                .lock()
                .unwrap_or_else(|e| e.into_inner())
                .iter()
                .cloned(),
        );
        let text = serde_json::to_string_pretty(&values).map_err(|e| {
            AppError::i18n("STORAGE_ERROR", "generic.operationFailed", e.to_string())
        })?;
        let tmp = self
            .data_root
            .join(format!(".skills.json.{}.tmp", Uuid::new_v4()));
        let write_result: io::Result<()> = (|| {
            let mut opts = fs::OpenOptions::new();
            opts.write(true).create_new(true);
            #[cfg(unix)]
            {
                use std::os::unix::fs::OpenOptionsExt;
                opts.mode(0o600);
            }
            let mut f = opts.open(&tmp)?;
            f.write_all(text.as_bytes())?;
            f.sync_all()?;
            Ok(())
        })();
        if let Err(e) = write_result {
            let _ = fs::remove_file(&tmp);
            return Err(AppError::i18n(
                "STORAGE_ERROR",
                "generic.operationFailed",
                e.to_string(),
            ));
        }
        if let Err(e) = fs::rename(&tmp, &self.registry_file) {
            let _ = fs::remove_file(&tmp);
            return Err(AppError::i18n(
                "STORAGE_ERROR",
                "generic.operationFailed",
                e.to_string(),
            ));
        }
        Ok(())
    }

    pub fn list(&self) -> Result<Vec<Skill>, AppError> {
        let _guard = self.registry_lock.lock().unwrap_or_else(|e| e.into_inner());
        Ok(self.read_registry()?.into_iter().map(|r| r.skill).collect())
    }

    #[allow(dead_code)]
    pub fn get_native_prompt(&self, id: &str) -> Result<Option<(String, String)>, AppError> {
        let found = {
            let _guard = self.registry_lock.lock().unwrap_or_else(|e| e.into_inner());
            self.read_registry()?.into_iter().find(|r| r.skill.id == id)
        };
        let Some(rec) = found else {
            return Ok(None);
        };
        if !rec.skill.enabled {
            return Ok(None);
        }
        let md = fs::read_to_string(self.validated_dir(&rec)?.join("SKILL.md")).map_err(|e| {
            AppError::i18n("STORAGE_ERROR", "generic.operationFailed", e.to_string())
        })?;
        let body = strip_frontmatter(&md);
        let prompt = if body.is_empty() { md } else { body };
        Ok(Some((rec.skill.name, prompt)))
    }

    pub fn read(&self, id: &str) -> Result<Value, AppError> {
        let rec = {
            let _guard = self.registry_lock.lock().unwrap_or_else(|e| e.into_inner());
            self.read_registry()?
                .into_iter()
                .find(|r| r.skill.id == id)
                .ok_or_else(|| collate_error("INVALID_ARGUMENT", "skills.notFound", &[]))?
        };
        let content = fs::read_to_string(self.validated_dir(&rec)?.join("SKILL.md"))
            .map_err(|_| collate_error("STORAGE_ERROR", "skills.readFailed", &[]))?;
        Ok(serde_json::json!({ "skill": rec.skill, "content": content }))
    }

    pub fn create(&self, name: &str, description: &str, content: &str) -> Result<Skill, AppError> {
        let trimmed_name = name.trim();
        let trimmed_content = content.trim();
        if trimmed_name.is_empty()
            || trimmed_name.len() > 100
            || description.len() > 500
            || trimmed_content.is_empty()
            || trimmed_content.len() > 65_536
        {
            return Err(collate_error(
                "INVALID_ARGUMENT",
                "generic.invalidArgument",
                &[],
            ));
        }
        let id = Uuid::new_v4().to_string();
        let dir = self.skills_root.join(&id);
        fs::create_dir_all(&dir).map_err(|e| {
            AppError::i18n("STORAGE_ERROR", "generic.operationFailed", e.to_string())
        })?;
        let md = if frontmatter_re().is_match(trimmed_content) {
            trimmed_content.to_string()
        } else {
            build_native_skill_markdown(trimmed_name, description, trimmed_content)
        };
        if let Err(e) = fs::write(dir.join("SKILL.md"), &md) {
            let _ = fs::remove_dir_all(&dir);
            return Err(AppError::i18n(
                "STORAGE_ERROR",
                "generic.operationFailed",
                e.to_string(),
            ));
        }
        let rec = SkillRecord {
            skill: Skill {
                id,
                name: trimmed_name.to_string(),
                slug: Some(safe_name(trimmed_name)),
                description: description.trim().to_string(),
                source: "custom".to_string(),
                engine: "native".to_string(),
                enabled: true,
                caps: vec!["readonly".to_string()],
                origin: None,
                git_url: None,
                git_ref: None,
                subpath: None,
                commit_sha: None,
                custom_name: Some(true),
                custom_description: Some(true),
                dependencies: Some(SkillDependencyCheck::default()),
                updated_at: Utc::now().to_rfc3339(),
            },
            dir: dir.to_string_lossy().to_string(),
        };
        let out = rec.skill.clone();
        let persist_res: Result<(), AppError> = (|| {
            let _guard = self.registry_lock.lock().unwrap_or_else(|e| e.into_inner());
            let mut recs = self.read_registry()?;
            recs.push(rec);
            self.write_registry(&recs)
        })();
        if let Err(err) = persist_res {
            let _ = fs::remove_dir_all(&dir);
            return Err(err);
        }
        Ok(out)
    }

    #[allow(dead_code)]
    pub async fn import(
        &self,
        source: &str,
        path: Option<&str>,
        url: Option<&str>,
        subpath: Option<&str>,
    ) -> Result<Skill, AppError> {
        self.import_with_git(source, path, url, subpath, None).await
    }

    pub async fn import_with_git(
        &self,
        source: &str,
        path: Option<&str>,
        url: Option<&str>,
        subpath: Option<&str>,
        git_bin: Option<&Path>,
    ) -> Result<Skill, AppError> {
        if matches!(source, "builtin" | "custom") {
            return Err(collate_error(
                "INVALID_ARGUMENT",
                "skills.builtinOrCustomNoImport",
                &[],
            ));
        }
        let staging = self
            .skills_root
            .join(format!(".staging-{}", Uuid::new_v4()));
        fs::create_dir_all(&staging).map_err(|e| {
            AppError::i18n("STORAGE_ERROR", "generic.operationFailed", e.to_string())
        })?;

        let work: Result<Skill, AppError> = async {
            let mut located: Option<PathBuf> = None;
            let origin: Option<String>;
            let mut git_url = None;
            let mut git_ref = None;
            let mut git_subpath = None;
            let mut commit_sha = None;

            if source == "folder" {
                let folder = path.filter(|p| !p.is_empty()).ok_or_else(|| {
                    collate_error("INVALID_ARGUMENT", "skills.missingFolderPath", &[])
                })?;
                origin = Some(folder.to_string());
                if let Some(found) = find_skill_dir(Path::new(folder)) {
                    copy_dir_recursive(&found, &staging).map_err(|e| {
                        AppError::i18n("STORAGE_ERROR", "generic.operationFailed", e.to_string())
                    })?;
                    located = Some(staging.clone());
                }
            } else if source == "zip" {
                let zip_file = path.filter(|p| !p.is_empty()).ok_or_else(|| {
                    collate_error("INVALID_ARGUMENT", "skills.missingZipPath", &[])
                })?;
                origin = Some(zip_file.to_string());
                extract_zip_safe(
                    Path::new(zip_file),
                    &staging,
                    MAX_ZIP_ENTRIES,
                    MAX_ZIP_UNCOMPRESSED_BYTES,
                )?;
                located = find_skill_dir(&staging);
            } else if source == "git" {
                let raw_url = url.filter(|u| !u.trim().is_empty()).ok_or_else(|| {
                    collate_error("INVALID_ARGUMENT", "skills.missingGitUrl", &[])
                })?;
                let parsed = parse_git_skill_url(raw_url, subpath)?;
                origin = Some(parsed.display_url.clone());
                let clone_dir = staging.join("repo");
                git_clone(
                    git_bin,
                    &parsed.git_url,
                    &clone_dir,
                    parsed.git_ref.as_deref(),
                )
                .await?;
                commit_sha = git_head_short(git_bin, &clone_dir).await;
                let base = resolve_skill_subpath(&clone_dir, parsed.subpath.as_deref())?;
                if let Some(found) = find_skill_dir(&base) {
                    let dest = staging.join("skill");
                    copy_dir_recursive(&found, &dest).map_err(|e| {
                        AppError::i18n("STORAGE_ERROR", "generic.operationFailed", e.to_string())
                    })?;
                    located = Some(dest);
                }
                git_url = Some(parsed.git_url);
                git_ref = parsed.git_ref;
                git_subpath = parsed.subpath;
            } else {
                return Err(collate_error(
                    "INVALID_ARGUMENT",
                    "generic.invalidArgument",
                    &[],
                ));
            }

            let skill_src = located
                .ok_or_else(|| collate_error("INVALID_ARGUMENT", "skills.skillMdNotFound", &[]))?;
            let skill_md = skill_src.join("SKILL.md");
            if !is_regular_file_no_symlink(&skill_md) {
                return Err(collate_error(
                    "INVALID_ARGUMENT",
                    "skills.skillMdNotFound",
                    &[],
                ));
            }
            let md = fs::read_to_string(&skill_md).map_err(|e| {
                AppError::i18n("STORAGE_ERROR", "generic.operationFailed", e.to_string())
            })?;
            let fm = parse_frontmatter(&md);
            let fallback_path = if skill_src == staging {
                path.map(PathBuf::from)
                    .unwrap_or_else(|| PathBuf::from("skill"))
            } else {
                skill_src.clone()
            };
            let fallback_name = fallback_path
                .file_name()
                .map(|s| s.to_string_lossy().to_string())
                .unwrap_or_else(|| "skill".to_string());
            let cleaned_fallback = fallback_name
                .strip_suffix(".zip")
                .or_else(|| fallback_name.strip_suffix(".tar"))
                .or_else(|| fallback_name.strip_suffix(".tgz"))
                .unwrap_or(&fallback_name);
            let name = fm.name.filter(|s| !s.is_empty()).unwrap_or_else(|| {
                if cleaned_fallback.is_empty() {
                    "skill".to_string()
                } else {
                    cleaned_fallback.to_string()
                }
            });

            let id = Uuid::new_v4().to_string();
            let dir = self.skills_root.join(&id);
            let _ = fs::remove_dir_all(&dir);
            copy_dir_recursive(&skill_src, &dir).map_err(|e| {
                AppError::i18n("STORAGE_ERROR", "generic.operationFailed", e.to_string())
            })?;
            let dependencies = inspect_skill_dependencies(&dir, &md);
            let rec = SkillRecord {
                skill: Skill {
                    id,
                    name: name.clone(),
                    slug: Some(safe_name(&name)),
                    description: fm.description.unwrap_or_default(),
                    source: source.to_string(),
                    engine: "native".to_string(),
                    enabled: true,
                    caps: detect_caps(&md),
                    origin,
                    git_url,
                    git_ref,
                    subpath: git_subpath,
                    commit_sha,
                    custom_name: None,
                    custom_description: None,
                    dependencies: Some(dependencies),
                    updated_at: Utc::now().to_rfc3339(),
                },
                dir: dir.to_string_lossy().to_string(),
            };
            let out = rec.skill.clone();
            let persist_res: Result<(), AppError> = (|| {
                let _guard = self.registry_lock.lock().unwrap_or_else(|e| e.into_inner());
                let mut recs = self.read_registry()?;
                recs.push(rec);
                self.write_registry(&recs)
            })();
            if let Err(err) = persist_res {
                let _ = fs::remove_dir_all(&dir);
                return Err(err);
            }
            Ok(out)
        }
        .await;

        let _ = fs::remove_dir_all(&staging);
        work
    }

    pub fn update(
        &self,
        skill_id: &str,
        name: Option<&str>,
        description: Option<&str>,
        content: Option<&str>,
        reset_meta: bool,
    ) -> Result<Skill, AppError> {
        let _guard = self.registry_lock.lock().unwrap_or_else(|e| e.into_inner());
        let mut recs = self.read_registry()?;
        let rec = recs
            .iter_mut()
            .find(|r| r.skill.id == skill_id)
            .ok_or_else(|| collate_error("INVALID_ARGUMENT", "skills.notFound", &[]))?;
        let dir = self.validated_dir(rec)?;
        let mut md = fs::read_to_string(dir.join("SKILL.md")).unwrap_or_default();
        if let Some(new_content) = content {
            if new_content.len() > 65_536 {
                return Err(collate_error(
                    "INVALID_ARGUMENT",
                    "generic.invalidArgument",
                    &[],
                ));
            }
            md = new_content.to_string();
            fs::create_dir_all(&dir).map_err(|e| {
                AppError::i18n("STORAGE_ERROR", "generic.operationFailed", e.to_string())
            })?;
            fs::write(dir.join("SKILL.md"), &md).map_err(|e| {
                AppError::i18n("STORAGE_ERROR", "generic.operationFailed", e.to_string())
            })?;
            rec.skill.caps = if rec.skill.source == "custom" {
                vec!["readonly".to_string()]
            } else {
                detect_caps(&md)
            };
            rec.skill.dependencies = Some(inspect_skill_dependencies(&dir, &md));
        }
        if reset_meta {
            let fm = parse_frontmatter(&md);
            if let Some(n) = fm.name
                && !n.is_empty()
            {
                rec.skill.name = n;
            }
            rec.skill.description = fm.description.unwrap_or_default();
            rec.skill.custom_name = Some(false);
            rec.skill.custom_description = Some(false);
        } else {
            if let Some(n) = name {
                let t = n.trim();
                if t.is_empty() || t.len() > 100 {
                    return Err(collate_error(
                        "INVALID_ARGUMENT",
                        "generic.invalidArgument",
                        &[],
                    ));
                }
                if t != rec.skill.name {
                    rec.skill.name = t.to_string();
                    rec.skill.custom_name = Some(true);
                }
            }
            if let Some(d) = description {
                if d.len() > 500 {
                    return Err(collate_error(
                        "INVALID_ARGUMENT",
                        "generic.invalidArgument",
                        &[],
                    ));
                }
                let t = d.trim();
                if t != rec.skill.description {
                    rec.skill.description = t.to_string();
                    rec.skill.custom_description = Some(true);
                }
            }
        }
        rec.skill.updated_at = Utc::now().to_rfc3339();
        let out = rec.skill.clone();
        self.write_registry(&recs)?;
        Ok(out)
    }

    #[allow(dead_code)]
    pub async fn pull(&self, skill_id: &str) -> Result<Skill, AppError> {
        self.pull_with_git(skill_id, None).await
    }

    pub async fn pull_with_git(
        &self,
        skill_id: &str,
        git_bin: Option<&Path>,
    ) -> Result<Skill, AppError> {
        let resolved = {
            let _guard = self.registry_lock.lock().unwrap_or_else(|e| e.into_inner());
            let recs = self.read_registry()?;
            let rec = recs
                .iter()
                .find(|r| r.skill.id == skill_id)
                .ok_or_else(|| collate_error("INVALID_ARGUMENT", "skills.notFound", &[]))?;
            if rec.skill.source != "git" {
                return Err(collate_error("INVALID_ARGUMENT", "skills.pullGitOnly", &[]));
            }
            if let Some(git_url) = rec.skill.git_url.clone() {
                validate_git_clone_url(&git_url)?;
                ParsedGitSkillUrl {
                    display_url: rec.skill.origin.clone().unwrap_or_else(|| git_url.clone()),
                    git_url,
                    git_ref: rec.skill.git_ref.clone(),
                    subpath: rec.skill.subpath.clone(),
                }
            } else {
                parse_git_skill_url(
                    rec.skill.origin.as_deref().unwrap_or(""),
                    rec.skill.subpath.as_deref(),
                )?
            }
        };
        let staging = self
            .skills_root
            .join(format!(".staging-{}", Uuid::new_v4()));
        fs::create_dir_all(&staging).map_err(|e| {
            AppError::i18n("STORAGE_ERROR", "generic.operationFailed", e.to_string())
        })?;

        let work: Result<Skill, AppError> = async {
            let clone_dir = staging.join("repo");
            git_clone(
                git_bin,
                &resolved.git_url,
                &clone_dir,
                resolved.git_ref.as_deref(),
            )
            .await?;
            let commit_sha = git_head_short(git_bin, &clone_dir).await;
            let base = resolve_skill_subpath(&clone_dir, resolved.subpath.as_deref())?;
            let located = find_skill_dir(&base).ok_or_else(|| {
                collate_error("INVALID_ARGUMENT", "skills.upstreamSkillMdNotFound", &[])
            })?;
            let skill_md = located.join("SKILL.md");
            if !is_regular_file_no_symlink(&skill_md) {
                return Err(collate_error(
                    "INVALID_ARGUMENT",
                    "skills.upstreamSkillMdNotFound",
                    &[],
                ));
            }
            let md = fs::read_to_string(&skill_md).map_err(|e| {
                AppError::i18n("STORAGE_ERROR", "generic.operationFailed", e.to_string())
            })?;
            let fm = parse_frontmatter(&md);

            // 网络克隆完成后重新加锁读取最新注册表，避免覆盖并发变更或复活已删除技能。
            let _guard = self.registry_lock.lock().unwrap_or_else(|e| e.into_inner());
            let mut recs = self.read_registry()?;
            let rec = recs
                .iter_mut()
                .find(|r| r.skill.id == skill_id)
                .ok_or_else(|| collate_error("INVALID_ARGUMENT", "skills.notFound", &[]))?;
            let dir = self.validated_dir(rec)?;
            // 先拷到同级临时目录，再整体换名；拷贝失败不会破坏现有技能目录。
            let staged = sibling_path(&dir, "staging");
            copy_dir_recursive(&located, &staged).map_err(|e| {
                let _ = fs::remove_dir_all(&staged);
                storage_error(e)
            })?;
            replace_dir(&staged, &dir)?;
            if rec.skill.custom_name != Some(true)
                && let Some(n) = fm.name
                && !n.is_empty()
            {
                rec.skill.name = n;
            }
            if rec.skill.custom_description != Some(true)
                && let Some(d) = fm.description
            {
                rec.skill.description = d;
            }
            rec.skill.git_url = Some(resolved.git_url);
            rec.skill.git_ref = resolved.git_ref;
            rec.skill.subpath = resolved.subpath;
            rec.skill.commit_sha = commit_sha;
            rec.skill.origin = Some(resolved.display_url);
            rec.skill.caps = detect_caps(&md);
            rec.skill.dependencies = Some(inspect_skill_dependencies(&dir, &md));
            rec.skill.updated_at = Utc::now().to_rfc3339();
            let out = rec.skill.clone();
            self.write_registry(&recs)?;
            Ok(out)
        }
        .await;

        let _ = fs::remove_dir_all(&staging);
        work
    }

    pub fn remove(&self, skill_id: &str) -> Result<(), AppError> {
        let removed_dir = {
            let _guard = self.registry_lock.lock().unwrap_or_else(|e| e.into_inner());
            let recs = self.read_registry()?;
            let Some(rec) = recs.iter().find(|r| r.skill.id == skill_id) else {
                return Ok(());
            };
            let dir = self.validated_dir(rec)?;
            let remaining: Vec<SkillRecord> = recs
                .into_iter()
                .filter(|r| r.skill.id != skill_id)
                .collect();
            self.write_registry(&remaining)?;
            dir
        };
        let _ = fs::remove_dir_all(removed_dir);
        Ok(())
    }

    pub fn toggle(&self, skill_id: &str, enabled: bool) -> Result<Skill, AppError> {
        let _guard = self.registry_lock.lock().unwrap_or_else(|e| e.into_inner());
        let mut recs = self.read_registry()?;
        let rec = recs
            .iter_mut()
            .find(|r| r.skill.id == skill_id)
            .ok_or_else(|| collate_error("INVALID_ARGUMENT", "skills.notFound", &[]))?;
        rec.skill.enabled = enabled;
        rec.skill.updated_at = Utc::now().to_rfc3339();
        let out = rec.skill.clone();
        self.write_registry(&recs)?;
        Ok(out)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use tempfile::tempdir;

    #[test]
    fn parses_frontmatter_and_git_urls() {
        let md = "---\nname: \"Security Audit\"\ndescription: >\n  Deep audit\n  for auth\ncompatibility: requires rg and python3\n---\n\n# Body\nCheck auth.";
        let fm = parse_frontmatter(md);
        assert_eq!(fm.name.as_deref(), Some("Security Audit"));
        assert_eq!(fm.description.as_deref(), Some("Deep audit for auth"));
        assert_eq!(fm.compatibility.as_deref(), Some("requires rg and python3"));
        assert_eq!(strip_frontmatter(md), "# Body\nCheck auth.");

        let p1 = parse_git_skill_url("owner/repo/skills/sec", None).unwrap();
        assert_eq!(p1.git_url, "https://github.com/owner/repo");
        assert_eq!(p1.subpath.as_deref(), Some("skills/sec"));

        let p2 = parse_git_skill_url(
            "https://github.com/foo/bar/blob/main/skills/audit/SKILL.md",
            None,
        )
        .unwrap();
        assert_eq!(p2.git_url, "https://github.com/foo/bar");
        assert_eq!(p2.git_ref.as_deref(), Some("main"));
        assert_eq!(p2.subpath.as_deref(), Some("skills/audit"));

        assert!(parse_git_skill_url("http://insecure.example/repo", None).is_err());
        assert!(parse_git_skill_url("https://token@github.com/a/b", None).is_err());

        // 合法 SSH URL 放行，畸形或可能触发 ssh 选项解析的输入必须拒绝
        let p3 = parse_git_skill_url("git@github.com:org/repo.git", Some("skills/sec")).unwrap();
        assert_eq!(p3.git_url, "git@github.com:org/repo.git");
        assert_eq!(p3.subpath.as_deref(), Some("skills/sec"));
        let p4 = parse_git_skill_url("ssh://git@github.com:22/org/repo.git", None).unwrap();
        assert_eq!(p4.git_url, "ssh://git@github.com:22/org/repo.git");

        assert!(parse_git_skill_url("git@-oProxyCommand=evil:org/repo.git", None).is_err());
        assert!(parse_git_skill_url("ssh://-oProxyCommand=evil/org/repo.git", None).is_err());
        assert!(parse_git_skill_url("ssh://git:secret@github.com/org/repo.git", None).is_err());
        assert!(parse_git_skill_url("ssh://github.com/org/repo?x=1", None).is_err());
        assert!(parse_git_skill_url("git@github.com:org/repo.git --upload-pack=sh", None).is_err());
        assert!(parse_git_skill_url("git@github.com:-repo", None).is_err());
    }

    #[test]
    fn blocks_zip_traversal_and_supports_skill_crud() {
        let dir = tempdir().unwrap();
        let bad_zip = dir.path().join("evil.zip");
        {
            let f = fs::File::create(&bad_zip).unwrap();
            let mut w = zip::ZipWriter::new(f);
            let opts = zip::write::SimpleFileOptions::default();
            w.start_file("../escape.txt", opts).unwrap();
            w.write_all(b"evil").unwrap();
            w.finish().unwrap();
        }
        let target = dir.path().join("out");
        assert!(extract_zip_safe(&bad_zip, &target, 100, 1024 * 1024).is_err());

        let store = SkillStore::new(dir.path().join("data"));
        let created = store
            .create("Custom Review", "desc", "Always inspect auth boundaries.")
            .unwrap();
        assert_eq!(store.list().unwrap().len(), 1);
        assert_eq!(
            store.get_native_prompt(&created.id).unwrap(),
            Some((
                "Custom Review".to_string(),
                "Always inspect auth boundaries.".to_string()
            ))
        );
        let toggled = store.toggle(&created.id, false).unwrap();
        assert!(!toggled.enabled);
        assert_eq!(store.get_native_prompt(&created.id).unwrap(), None);
        store.remove(&created.id).unwrap();
        assert!(store.list().unwrap().is_empty());
    }

    #[test]
    fn refuses_to_overwrite_corrupt_registry() {
        let dir = tempdir().unwrap();
        let data_root = dir.path().join("data");
        let store = SkillStore::new(data_root.clone());
        fs::create_dir_all(&data_root).unwrap();
        let corrupt_content = "[{\"skill\": {\"id\": \"partial";
        fs::write(data_root.join("skills.json"), corrupt_content).unwrap();

        let list_err = store.list().unwrap_err();
        assert_eq!(list_err.code, "STORAGE_ERROR");
        assert_eq!(list_err.i18n_key.as_deref(), Some("skills.registryCorrupt"));

        let create_err = store
            .create("Another", "desc", "Inspect everything.")
            .unwrap_err();
        assert_eq!(create_err.code, "STORAGE_ERROR");
        assert_eq!(
            create_err.i18n_key.as_deref(),
            Some("skills.registryCorrupt")
        );

        // 原始损坏文件不得被覆盖清空，也不应残留孤儿技能目录
        assert_eq!(
            fs::read_to_string(data_root.join("skills.json")).unwrap(),
            corrupt_content
        );
        let skills_entries: Vec<_> = fs::read_dir(data_root.join("skills")).unwrap().collect();
        assert!(skills_entries.is_empty());
    }

    #[tokio::test]
    async fn pull_revalidates_persisted_git_url() {
        let dir = tempdir().unwrap();
        let data_root = dir.path().join("data");
        let store = SkillStore::new(data_root.clone());
        let skill_dir = data_root.join("skills").join("legacy-bad");
        fs::create_dir_all(&skill_dir).unwrap();
        fs::write(skill_dir.join("SKILL.md"), "# Legacy\n").unwrap();

        let rec = SkillRecord {
            skill: Skill {
                id: "legacy-bad".to_string(),
                name: "Legacy".to_string(),
                slug: Some("legacy".to_string()),
                description: "desc".to_string(),
                source: "git".to_string(),
                engine: "native".to_string(),
                enabled: true,
                caps: Vec::new(),
                origin: Some("git@-oProxyCommand=evil:org/repo".to_string()),
                git_url: Some("git@-oProxyCommand=evil:org/repo".to_string()),
                git_ref: None,
                subpath: None,
                commit_sha: None,
                custom_name: None,
                custom_description: None,
                dependencies: None,
                updated_at: Utc::now().to_rfc3339(),
            },
            dir: skill_dir.to_string_lossy().to_string(),
        };
        store.write_registry(&[rec]).unwrap();

        let err = store.pull("legacy-bad").await.unwrap_err();
        assert_eq!(err.code, "INVALID_ARGUMENT");
        assert_eq!(err.i18n_key.as_deref(), Some("skills.invalidGitUrl"));
    }

    #[test]
    fn skips_invalid_registry_records_and_quarantines_them() {
        let dir = tempdir().unwrap();
        let data_root = dir.path().join("data");
        let store = SkillStore::new(data_root.clone());
        let kept = store.create("Keep", "desc", "content").unwrap();

        let mut values: Vec<Value> =
            serde_json::from_str(&fs::read_to_string(data_root.join("skills.json")).unwrap())
                .unwrap();
        values.push(serde_json::json!({"skill": {"id": "broken"}}));
        fs::write(
            data_root.join("skills.json"),
            serde_json::to_string(&values).unwrap(),
        )
        .unwrap();

        let list = store.list().unwrap();
        assert_eq!(list.len(), 1);
        assert_eq!(list[0].id, kept.id);
        let quarantined = fs::read_to_string(data_root.join("skills.invalid.json")).unwrap();
        assert!(quarantined.contains("broken"));

        // 任意写回都不能把坏记录从 skills.json 里静默剔除。
        store.toggle(&kept.id, false).unwrap();
        let raw = fs::read_to_string(data_root.join("skills.json")).unwrap();
        assert!(raw.contains("broken"), "{raw}");
    }

    #[test]
    fn rejects_skill_dir_outside_skills_root() {
        let dir = tempdir().unwrap();
        let data_root = dir.path().join("data");
        let store = SkillStore::new(data_root.clone());
        let created = store.create("Outside", "desc", "content").unwrap();
        let mut values: Vec<Value> =
            serde_json::from_str(&fs::read_to_string(data_root.join("skills.json")).unwrap())
                .unwrap();
        values[0]["dir"] = serde_json::json!(dir.path().join("outside").to_string_lossy());
        fs::write(
            data_root.join("skills.json"),
            serde_json::to_string(&values).unwrap(),
        )
        .unwrap();

        let err = store.read(&created.id).unwrap_err();
        assert_eq!(err.code, "STORAGE_ERROR");
        assert_eq!(err.i18n_key.as_deref(), Some("skills.invalidDir"));

        // 词法前缀欺骗（含 .. 穿越）与指向 skills_root 自身必须被拒绝。
        let traversal = data_root
            .join("skills")
            .join("..")
            .join("..")
            .join("outside");
        values[0]["dir"] = serde_json::json!(traversal.to_string_lossy());
        fs::write(
            data_root.join("skills.json"),
            serde_json::to_string(&values).unwrap(),
        )
        .unwrap();
        assert_eq!(
            store.read(&created.id).unwrap_err().i18n_key.as_deref(),
            Some("skills.invalidDir")
        );

        values[0]["dir"] = serde_json::json!(data_root.join("skills").to_string_lossy());
        fs::write(
            data_root.join("skills.json"),
            serde_json::to_string(&values).unwrap(),
        )
        .unwrap();
        assert_eq!(
            store.remove(&created.id).unwrap_err().i18n_key.as_deref(),
            Some("skills.invalidDir")
        );

        #[cfg(unix)]
        {
            use std::os::unix::fs::symlink;
            let outside = dir.path().join("secret-outside");
            fs::create_dir_all(&outside).unwrap();
            fs::write(outside.join("SKILL.md"), "secret").unwrap();
            let link_dir = data_root.join("skills").join("escaped-link");
            symlink(&outside, &link_dir).unwrap();
            values[0]["dir"] = serde_json::json!(link_dir.to_string_lossy());
            fs::write(
                data_root.join("skills.json"),
                serde_json::to_string(&values).unwrap(),
            )
            .unwrap();
            assert_eq!(
                store.read(&created.id).unwrap_err().i18n_key.as_deref(),
                Some("skills.invalidDir")
            );
            // find_skill_dir 也不得跟随符号链接目录或符号链接 SKILL.md。
            let probe = dir.path().join("probe");
            fs::create_dir_all(&probe).unwrap();
            symlink(&outside, probe.join("linked-dir")).unwrap();
            assert!(find_skill_dir(&probe).is_none());
            symlink(outside.join("SKILL.md"), probe.join("SKILL.md")).unwrap();
            assert!(find_skill_dir(&probe).is_none());
        }
    }

    #[test]
    fn recovers_backup_and_cleans_staging_on_startup() {
        let dir = tempdir().unwrap();
        let data_root = dir.path().join("data");
        let skills_root = data_root.join("skills");
        fs::create_dir_all(skills_root.join(".lost.backup-1")).unwrap();
        fs::write(skills_root.join(".lost.backup-1/SKILL.md"), "old").unwrap();
        fs::create_dir_all(skills_root.join(".stale.staging-1")).unwrap();

        let _store = SkillStore::new(data_root.clone());
        assert_eq!(
            fs::read_to_string(skills_root.join("lost/SKILL.md")).unwrap(),
            "old"
        );
        assert!(!skills_root.join(".lost.backup-1").exists());
        assert!(!skills_root.join(".stale.staging-1").exists());
    }

    #[test]
    fn read_reports_missing_skill_file_instead_of_empty_content() {
        let dir = tempdir().unwrap();
        let data_root = dir.path().join("data");
        let store = SkillStore::new(data_root.clone());
        let created = store.create("Gone", "desc", "content").unwrap();
        let recs: Vec<Value> =
            serde_json::from_str(&fs::read_to_string(data_root.join("skills.json")).unwrap())
                .unwrap();
        let skill_dir = PathBuf::from(recs[0]["dir"].as_str().unwrap());
        fs::remove_file(skill_dir.join("SKILL.md")).unwrap();

        let err = store.read(&created.id).unwrap_err();
        assert_eq!(err.code, "STORAGE_ERROR");
        assert_eq!(err.i18n_key.as_deref(), Some("skills.readFailed"));
    }

    #[test]
    fn replace_dir_swaps_staged_content_into_place() {
        let dir = tempdir().unwrap();
        let target = dir.path().join("skill");
        fs::create_dir_all(&target).unwrap();
        fs::write(target.join("SKILL.md"), "old").unwrap();
        let staged = dir.path().join(".skill.staging");
        fs::create_dir_all(&staged).unwrap();
        fs::write(staged.join("SKILL.md"), "new").unwrap();

        replace_dir(&staged, &target).unwrap();
        assert_eq!(fs::read_to_string(target.join("SKILL.md")).unwrap(), "new");
        assert!(!staged.exists());

        let staged_new = dir.path().join(".fresh.staging");
        fs::create_dir_all(&staged_new).unwrap();
        fs::write(staged_new.join("SKILL.md"), "fresh").unwrap();
        let target_new = dir.path().join("fresh");
        replace_dir(&staged_new, &target_new).unwrap();
        assert_eq!(
            fs::read_to_string(target_new.join("SKILL.md")).unwrap(),
            "fresh"
        );
    }
}
