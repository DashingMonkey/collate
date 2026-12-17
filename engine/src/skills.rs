use crate::i18n::{collate_error, error_t};
use chrono::Utc;
use collate_core::{error::AppError, git::GIT_STRIPPED_ENV_VARS, lease::NamedFileLock};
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
pub const MAX_SKILL_MD_BYTES: u64 = 65_536;
pub const MAX_COPY_FILES: usize = 2_000;
pub const MAX_COPY_BYTES: u64 = 20 * 1024 * 1024;
pub const MAX_COPY_DEPTH: usize = 32;
pub const MAX_SKILL_EXTRA_FILES: usize = 200;
pub const MAX_SKILL_EXTRA_DEPTH: usize = 8;
pub const MAX_SKILL_FILE_READ_BYTES: usize = 128 * 1024;
pub const MAX_SKILL_SLICE_BYTES: usize = 48 * 1024;
pub const MAX_SKILL_SLICE_LINES: usize = 400;
const REGISTRY_LOCK_NAME: &str = "skills-registry";
const REGISTRY_LOCK_TIMEOUT: Duration = Duration::from_secs(10);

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
    pub full_commit_sha: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub pinned_commit_sha: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub catalog_id: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub catalog_tier: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub catalog_version: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub custom_name: Option<bool>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub custom_description: Option<bool>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub dependencies: Option<SkillDependencyCheck>,
    pub updated_at: String,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "camelCase")]
pub struct SkillFileEntry {
    pub path: String,
    pub byte_length: u64,
}

#[derive(Debug, Clone)]
pub struct ResolvedSkill {
    pub id: String,
    pub name: String,
    pub prompt: String,
    /// 磁盘上经校验的技能根目录；内置虚拟技能为 `None`。
    pub dir: Option<PathBuf>,
    /// 技能目录内除 `SKILL.md` 之外的附属文件清单（相对路径，已排序）。
    pub extra_files: Vec<SkillFileEntry>,
    pub extra_files_truncated: bool,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CatalogPullHint {
    pub caps: Vec<String>,
    /// 目录项锁定的完整提交哈希（`item.commit_sha`，或完整 40/64 位 `item.git_ref`）。
    pub expected_commit_sha: Option<String>,
    pub git_ref: String,
    pub catalog_version: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub enum CatalogPullLookup {
    /// 无新鲜可信目录可用（离线、缓存过期或尚未拉取目录）。
    #[default]
    Unavailable,
    /// 当前新鲜可信目录中已不包含该条目（已下架）。
    NotInCatalog,
    /// 当前新鲜可信目录中命中该条目。
    Found(CatalogPullHint),
}

#[derive(Debug, Clone)]
pub struct GitImportOptions<'a> {
    pub git_url: &'a str,
    pub git_ref: Option<&'a str>,
    pub subpath: Option<&'a str>,
    pub expected_commit_sha: Option<&'a str>,
    pub strict_subpath: bool,
    pub https_only_protocol: bool,
    pub origin: Option<&'a str>,
    pub catalog_id: Option<&'a str>,
    pub catalog_tier: Option<&'a str>,
    pub catalog_version: Option<&'a str>,
    pub catalog_caps: Option<&'a [String]>,
    pub fallback_name: Option<&'a str>,
    pub fallback_description: Option<&'a str>,
    pub dedup_by_catalog: bool,
    pub git_bin: Option<&'a Path>,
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

fn normalize_catalog_caps(caps: &[String]) -> Vec<String> {
    let mut seen = HashSet::new();
    let mut out: Vec<String> = caps
        .iter()
        .map(|c| normalize_skill_cap(c.trim()).to_string())
        .filter(|c| !c.is_empty() && seen.insert(c.clone()))
        .collect();
    if out.is_empty() {
        out.push("readonly".to_string());
    }
    out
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

pub fn is_full_commit_sha(raw: &str) -> bool {
    raw.len() == 40 && raw.bytes().all(|b| b.is_ascii_hexdigit())
}

/// 词法校验相对子路径：禁止空字节、反斜杠、绝对路径、Windows 盘符前缀以及 `.` / `..`。
pub fn validate_subpath_lexical(subpath: &str) -> Result<Vec<String>, AppError> {
    let raw = subpath.trim();
    if raw.is_empty() {
        return Ok(Vec::new());
    }
    let has_win_drive =
        raw.len() >= 2 && raw.as_bytes()[0].is_ascii_alphabetic() && raw.as_bytes()[1] == b':';
    // 词法校验必须跨平台一致：Windows 上 Path::new("/abs").is_absolute() 为 false，不能依赖宿主语义。
    if raw.contains('\0')
        || raw.contains('\\')
        || raw.starts_with('/')
        || Path::new(raw).is_absolute()
        || has_win_drive
    {
        return Err(collate_error(
            "INVALID_ARGUMENT",
            "skills.invalidSubpath",
            &[],
        ));
    }
    let segments: Vec<String> = raw
        .split('/')
        .filter(|s| !s.is_empty())
        .map(String::from)
        .collect();
    if segments.iter().any(|p| p == ".." || p == ".") {
        return Err(collate_error(
            "INVALID_ARGUMENT",
            "skills.relativeSubpath",
            &[],
        ));
    }
    Ok(segments)
}

fn normalize_subpath_segments(subpath: Option<&str>) -> Option<String> {
    let joined = subpath?
        .trim()
        .split('/')
        .filter(|seg| !seg.is_empty())
        .collect::<Vec<_>>()
        .join("/");
    if joined.is_empty() {
        None
    } else {
        Some(joined)
    }
}

/// 将 HTTPS Git 仓库地址与子目录归一化为稳定身份键，与前端 `shared/marketplace.ts` 保持同构。
pub fn normalize_git_identity(
    git_url: &str,
    subpath: Option<&str>,
) -> Option<(String, Option<String>)> {
    let trimmed = git_url.trim();
    if trimmed.is_empty() || trimmed.chars().any(|c| c.is_whitespace() || c.is_control()) {
        return None;
    }
    let parsed = Url::parse(trimmed).ok()?;
    if !parsed.scheme().eq_ignore_ascii_case("https")
        || !parsed.username().is_empty()
        || parsed.password().is_some()
        || parsed.query().is_some()
        || parsed.fragment().is_some()
    {
        return None;
    }
    let host = parsed.host_str()?.to_ascii_lowercase();
    if host.is_empty() {
        return None;
    }
    let port = match parsed.port() {
        None | Some(443) => String::new(),
        Some(p) => format!(":{p}"),
    };
    let mut clean_path = parsed.path().trim_end_matches('/').to_string();
    if clean_path.len() >= 4 && clean_path[clean_path.len() - 4..].eq_ignore_ascii_case(".git") {
        clean_path.truncate(clean_path.len() - 4);
        clean_path = clean_path.trim_end_matches('/').to_string();
    }
    if clean_path.is_empty() || clean_path == "/" {
        return None;
    }
    let normalized_url = format!("https://{host}{port}{clean_path}");
    let normalized_subpath = normalize_subpath_segments(subpath);
    Some((normalized_url, normalized_subpath))
}

/// 校验子路径严格落在仓库根目录内，阻止 `..`、绝对路径、反斜杠或符号链接逃逸。
pub fn resolve_skill_subpath(root: &Path, subpath: Option<&str>) -> Result<PathBuf, AppError> {
    let real_root = fs::canonicalize(root)
        .map_err(|_| collate_error("INVALID_ARGUMENT", "skills.subpathNotFound", &[]))?;
    let Some(raw) = subpath.map(str::trim).filter(|s| !s.is_empty()) else {
        return Ok(real_root);
    };
    let segments = validate_subpath_lexical(raw)?;
    if segments.is_empty() {
        return Ok(real_root);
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

fn read_skill_md_safe(skill_md: &Path, missing_key: &'static str) -> Result<String, AppError> {
    let meta = fs::symlink_metadata(skill_md)
        .map_err(|_| collate_error("INVALID_ARGUMENT", missing_key, &[]))?;
    if !meta.is_file() {
        return Err(collate_error("INVALID_ARGUMENT", missing_key, &[]));
    }
    if meta.len() > MAX_SKILL_MD_BYTES {
        return Err(collate_error(
            "CONTENT_LIMIT",
            "skills.skillMdTooLarge",
            &[],
        ));
    }
    let md = fs::read_to_string(skill_md)
        .map_err(|e| AppError::i18n("STORAGE_ERROR", "generic.operationFailed", e.to_string()))?;
    if md.len() as u64 > MAX_SKILL_MD_BYTES {
        return Err(collate_error(
            "CONTENT_LIMIT",
            "skills.skillMdTooLarge",
            &[],
        ));
    }
    Ok(md)
}

fn is_ignored_skill_entry(name: &str) -> bool {
    matches!(
        name,
        ".git" | "node_modules" | ".DS_Store" | "Thumbs.db" | "__pycache__"
    )
}

fn list_skill_extra_files(root: &Path) -> (Vec<SkillFileEntry>, bool) {
    fn walk(
        root: &Path,
        current: &Path,
        depth: usize,
        out: &mut Vec<SkillFileEntry>,
        truncated: &mut bool,
    ) {
        if depth > MAX_SKILL_EXTRA_DEPTH {
            *truncated = true;
            return;
        }
        let Ok(read_dir) = fs::read_dir(current) else {
            return;
        };
        let mut entries: Vec<_> = read_dir.flatten().collect();
        entries.sort_by_key(|e| e.file_name());
        for entry in entries {
            let name = entry.file_name().to_string_lossy().to_string();
            if is_ignored_skill_entry(&name) {
                continue;
            }
            let Ok(ft) = entry.file_type() else {
                continue;
            };
            if ft.is_symlink() {
                continue;
            }
            let path = entry.path();
            if ft.is_dir() {
                walk(root, &path, depth + 1, out, truncated);
                if *truncated && out.len() >= MAX_SKILL_EXTRA_FILES {
                    return;
                }
                continue;
            }
            if !ft.is_file() {
                continue;
            }
            let Ok(rel) = path.strip_prefix(root) else {
                continue;
            };
            let rel_str = rel.to_string_lossy().replace('\\', "/");
            if rel_str.eq_ignore_ascii_case("SKILL.md") {
                continue;
            }
            if out.len() >= MAX_SKILL_EXTRA_FILES {
                *truncated = true;
                return;
            }
            let byte_length = fs::symlink_metadata(&path).map(|m| m.len()).unwrap_or(0);
            out.push(SkillFileEntry {
                path: rel_str,
                byte_length,
            });
        }
    }

    let mut out = Vec::new();
    let mut truncated = false;
    walk(root, root, 0, &mut out, &mut truncated);
    out.sort_by(|a, b| a.path.cmp(&b.path));
    (out, truncated)
}

fn normalize_skill_file_path(raw: &str) -> Result<String, AppError> {
    let trimmed = raw.trim();
    if trimmed.is_empty() || trimmed.len() > 500 || trimmed.contains('\0') {
        return Err(collate_error(
            "INVALID_ARGUMENT",
            "skills.invalidSubpath",
            &[],
        ));
    }
    let has_win_drive = trimmed.len() >= 2
        && trimmed.as_bytes()[0].is_ascii_alphabetic()
        && trimmed.as_bytes()[1] == b':';
    if trimmed.starts_with('/') || trimmed.starts_with('\\') || has_win_drive {
        return Err(collate_error(
            "FORBIDDEN_PATH",
            "skills.fileOutOfScope",
            &[],
        ));
    }
    let slash_norm = trimmed.replace('\\', "/");
    let mut stripped = slash_norm.as_str();
    while let Some(rest) = stripped.strip_prefix("./") {
        stripped = rest;
    }
    let segments = validate_subpath_lexical(stripped)?;
    if segments.is_empty() {
        return Err(collate_error(
            "INVALID_ARGUMENT",
            "skills.invalidSubpath",
            &[],
        ));
    }
    if segments.iter().any(|s| is_ignored_skill_entry(s)) {
        return Err(collate_error(
            "FORBIDDEN_PATH",
            "skills.fileOutOfScope",
            &[],
        ));
    }
    Ok(segments.join("/"))
}

fn read_skill_file_sliced(
    skill_dir: &Path,
    raw_path: &str,
    start_line: Option<u32>,
    end_line: Option<u32>,
) -> Result<Value, AppError> {
    if let (Some(s), Some(e)) = (start_line, end_line)
        && e < s
    {
        return Err(collate_error(
            "INVALID_ARGUMENT",
            "reviews.endLineBeforeStart",
            &[],
        ));
    }
    let normalized = normalize_skill_file_path(raw_path)?;
    let mut probe = skill_dir.to_path_buf();
    for seg in normalized.split('/') {
        probe.push(seg);
        match fs::symlink_metadata(&probe) {
            Ok(meta) => {
                if meta.file_type().is_symlink() {
                    return Err(collate_error(
                        "FORBIDDEN_PATH",
                        "skills.fileOutOfScope",
                        &[],
                    ));
                }
            }
            Err(e) if e.kind() == io::ErrorKind::NotFound => {
                return Err(collate_error("NOT_FOUND", "skills.fileNotFound", &[]));
            }
            Err(_) => {
                return Err(collate_error(
                    "FORBIDDEN_PATH",
                    "skills.fileOutOfScope",
                    &[],
                ));
            }
        }
    }
    let bytes = collate_core::util::read_beneath(
        skill_dir,
        normalized.as_bytes(),
        MAX_SKILL_FILE_READ_BYTES,
    )?;
    if bytes.contains(&0) {
        return Err(collate_error(
            "UNSUPPORTED_CAPABILITY",
            "reviews.contextNotText",
            &[],
        ));
    }
    let full_text = String::from_utf8(bytes)
        .map_err(|_| collate_error("UNSUPPORTED_CAPABILITY", "reviews.contextNotUtf8", &[]))?;
    let all_lines: Vec<&str> = full_text.lines().collect();
    let total_lines = all_lines.len();
    let start = (start_line.unwrap_or(1) as usize).max(1);
    if total_lines == 0 || start > total_lines {
        return Ok(serde_json::json!({
            "path": normalized,
            "byteLength": full_text.len(),
            "text": "",
            "totalLines": total_lines,
            "startLine": start,
            "endLine": total_lines,
            "truncated": false,
            "nextStartLine": Value::Null,
        }));
    }
    let target_end = end_line
        .map(|e| (e as usize).min(total_lines))
        .unwrap_or(total_lines)
        .min(start.saturating_add(MAX_SKILL_SLICE_LINES - 1));
    let mut out = String::new();
    let mut actual_end = start - 1;
    let mut hit_byte_limit = false;
    for (idx, line) in all_lines[start - 1..target_end].iter().enumerate() {
        let added = line.len() + usize::from(idx > 0);
        if idx > 0 && out.len().saturating_add(added) > MAX_SKILL_SLICE_BYTES {
            hit_byte_limit = true;
            break;
        }
        if idx > 0 {
            out.push('\n');
        }
        if out.len().saturating_add(line.len()) > MAX_SKILL_SLICE_BYTES {
            let mut cut = MAX_SKILL_SLICE_BYTES.saturating_sub(out.len());
            while cut > 0 && !line.is_char_boundary(cut) {
                cut -= 1;
            }
            out.push_str(&line[..cut]);
            actual_end = start + idx;
            hit_byte_limit = true;
            break;
        }
        out.push_str(line);
        actual_end = start + idx;
    }
    let truncated = hit_byte_limit || actual_end < total_lines;
    let next_start = (actual_end < total_lines).then_some(actual_end + 1);
    Ok(serde_json::json!({
        "path": normalized,
        "byteLength": full_text.len(),
        "text": out,
        "totalLines": total_lines,
        "startLine": start,
        "endLine": actual_end,
        "truncated": truncated,
        "nextStartLine": next_start,
    }))
}

#[derive(Default)]
struct CopyBudget {
    files: usize,
    bytes: u64,
}

fn copy_dir_recursive_inner(
    src: &Path,
    dst: &Path,
    depth: usize,
    budget: &mut CopyBudget,
) -> Result<(), AppError> {
    if depth > MAX_COPY_DEPTH {
        return Err(collate_error("CONTENT_LIMIT", "skills.dirCopyTooDeep", &[]));
    }
    fs::create_dir_all(dst).map_err(storage_error)?;
    for entry in fs::read_dir(src).map_err(storage_error)? {
        let entry = entry.map_err(storage_error)?;
        let name = entry.file_name();
        if name == ".git" {
            continue;
        }
        let ft = entry.file_type().map_err(storage_error)?;
        let from = entry.path();
        let to = dst.join(name);
        if ft.is_dir() {
            copy_dir_recursive_inner(&from, &to, depth + 1, budget)?;
        } else if ft.is_file() {
            budget.files += 1;
            if budget.files > MAX_COPY_FILES {
                return Err(collate_error(
                    "CONTENT_LIMIT",
                    "skills.dirCopyTooManyFiles",
                    &[],
                ));
            }
            let declared_len = fs::symlink_metadata(&from).map_err(storage_error)?.len();
            if budget.bytes.saturating_add(declared_len) > MAX_COPY_BYTES {
                return Err(collate_error(
                    "CONTENT_LIMIT",
                    "skills.dirCopyTooLarge",
                    &[],
                ));
            }
            let copied = fs::copy(&from, &to).map_err(storage_error)?;
            budget.bytes = budget.bytes.saturating_add(copied);
            if budget.bytes > MAX_COPY_BYTES {
                return Err(collate_error(
                    "CONTENT_LIMIT",
                    "skills.dirCopyTooLarge",
                    &[],
                ));
            }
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

fn copy_dir_recursive_limited(src: &Path, dst: &Path) -> Result<(), AppError> {
    let mut budget = CopyBudget::default();
    copy_dir_recursive_inner(src, dst, 0, &mut budget)
}

struct TempDirGuard(PathBuf);

impl Drop for TempDirGuard {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.0);
    }
}

async fn create_dir_all_async(path: PathBuf) -> Result<(), AppError> {
    tokio::task::spawn_blocking(move || fs::create_dir_all(&path))
        .await
        .map_err(|_| collate_error("INTERNAL_ERROR", "generic.operationFailed", &[]))?
        .map_err(|e| AppError::i18n("STORAGE_ERROR", "generic.operationFailed", e.to_string()))
}

async fn remove_dir_all_async(path: PathBuf) {
    let _ = tokio::task::spawn_blocking(move || {
        let _ = fs::remove_dir_all(&path);
    })
    .await;
}

/// 异步路径专用的暂存目录守卫：正常/错误返回前通过 `cleanup().await` 在阻塞线程池中确定性删除；
/// 若任务中途被取消或 panic，则由 `Drop` 将清理卸载到 Tokio 阻塞线程池兜底，不阻塞 worker 线程。
struct AsyncTempDirGuard(Option<PathBuf>);

impl AsyncTempDirGuard {
    fn new(path: PathBuf) -> Self {
        Self(Some(path))
    }

    async fn cleanup(mut self) {
        if let Some(path) = self.0.take() {
            remove_dir_all_async(path).await;
        }
    }
}

impl Drop for AsyncTempDirGuard {
    fn drop(&mut self) {
        if let Some(path) = self.0.take() {
            if let Ok(handle) = tokio::runtime::Handle::try_current() {
                handle.spawn_blocking(move || {
                    let _ = fs::remove_dir_all(&path);
                });
            } else {
                let _ = fs::remove_dir_all(&path);
            }
        }
    }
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

#[derive(Debug, Clone, Copy, Default)]
struct GitClonePolicy {
    https_only_protocol: bool,
    #[cfg(test)]
    allow_local_url: bool,
}

fn new_git_command(git_bin: Option<&Path>) -> Command {
    let mut cmd = match git_bin {
        Some(bin) => Command::new(bin),
        None => Command::new("git"),
    };
    apply_hardened_git_env(&mut cmd);
    cmd.kill_on_drop(true);
    #[cfg(windows)]
    {
        cmd.creation_flags(0x08000000);
    }
    cmd
}

async fn run_git_step_with_deadline(
    cmd: &mut Command,
    deadline: tokio::time::Instant,
) -> Result<(), AppError> {
    let remaining = deadline.saturating_duration_since(tokio::time::Instant::now());
    if remaining.is_zero() {
        return Err(collate_error(
            "NETWORK_ERROR",
            "skills.gitCloneTimeout",
            &[],
        ));
    }
    cmd.stdout(std::process::Stdio::null())
        .stderr(std::process::Stdio::null());
    let mut child = cmd
        .spawn()
        .map_err(|_| collate_error("INTERNAL_ERROR", "skills.gitCloneSpawnFailed", &[]))?;
    match tokio::time::timeout(remaining, child.wait()).await {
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
            let _ = child.wait().await;
            Err(collate_error(
                "NETWORK_ERROR",
                "skills.gitCloneTimeout",
                &[],
            ))
        }
    }
}

async fn git_clone_with_policy(
    git_bin: Option<&Path>,
    url: &str,
    target: &Path,
    git_ref: Option<&str>,
    policy: GitClonePolicy,
) -> Result<(), AppError> {
    #[cfg(test)]
    let skip_url_validation = policy.allow_local_url;
    #[cfg(not(test))]
    let skip_url_validation = false;

    if !skip_url_validation {
        validate_git_clone_url(url)?;
        if policy.https_only_protocol && !url.starts_with("https://") {
            return Err(collate_error(
                "INVALID_ARGUMENT",
                "skills.gitCloneProtocol",
                &[],
            ));
        }
    }
    if let Some(r) = git_ref
        && (r.is_empty()
            || r.starts_with('-')
            || r.contains("..")
            || r.chars().any(|c| c.is_whitespace() || c.is_control()))
    {
        return Err(collate_error(
            "INVALID_ARGUMENT",
            "skills.gitCloneInvalidRef",
            &[],
        ));
    }

    let deadline = tokio::time::Instant::now() + Duration::from_secs(120);
    if let Some(sha) = git_ref.filter(|r| is_full_commit_sha(r)) {
        // 40 位完整 commit SHA 路径：init → shallow fetch → detached checkout，共享 120s 总预算。
        let mut init_cmd = new_git_command(git_bin);
        init_cmd
            .args([
                "-c",
                "init.templateDir=",
                "-c",
                "core.fsmonitor=false",
                "init",
                "--quiet",
            ])
            .arg(target);
        run_git_step_with_deadline(&mut init_cmd, deadline).await?;

        let mut fetch_cmd = new_git_command(git_bin);
        fetch_cmd.arg("-C").arg(target).args([
            "-c",
            "core.fsmonitor=false",
            "-c",
            "core.symlinks=false",
        ]);
        if policy.https_only_protocol {
            fetch_cmd.args([
                "-c",
                "protocol.allow=never",
                "-c",
                "protocol.https.allow=always",
            ]);
        }
        fetch_cmd
            .args(["fetch", "--depth", "1", "--no-tags", "--"])
            .arg(url)
            .arg(sha);
        run_git_step_with_deadline(&mut fetch_cmd, deadline).await?;

        let mut checkout_cmd = new_git_command(git_bin);
        checkout_cmd.arg("-C").arg(target).args([
            "-c",
            "core.fsmonitor=false",
            "-c",
            "core.symlinks=false",
            "checkout",
            "--quiet",
            "--detach",
            "FETCH_HEAD",
        ]);
        run_git_step_with_deadline(&mut checkout_cmd, deadline).await
    } else {
        let mut cmd = new_git_command(git_bin);
        // 禁用模板目录、fsmonitor、symlinks 与子模块递归；市场安装额外限制仅允许 https 协议。
        cmd.args([
            "-c",
            "init.templateDir=",
            "-c",
            "core.fsmonitor=false",
            "-c",
            "core.symlinks=false",
        ]);
        if policy.https_only_protocol {
            cmd.args([
                "-c",
                "protocol.allow=never",
                "-c",
                "protocol.https.allow=always",
            ]);
        }
        cmd.args(["clone", "--depth", "1", "--no-recurse-submodules"]);
        if let Some(r) = git_ref {
            cmd.args(["--branch", r]);
        }
        cmd.arg("--").arg(url).arg(target);
        run_git_step_with_deadline(&mut cmd, deadline).await
    }
}

async fn git_head_full(git_bin: Option<&Path>, repo_dir: &Path) -> Option<String> {
    let mut cmd = new_git_command(git_bin);
    cmd.args(["-c", "core.fsmonitor=false"])
        .arg("-C")
        .arg(repo_dir)
        .args(["rev-parse", "HEAD"]);
    let output = tokio::time::timeout(Duration::from_secs(15), cmd.output())
        .await
        .ok()?
        .ok()?;
    if !output.status.success() {
        return None;
    }
    let text = String::from_utf8_lossy(&output.stdout)
        .trim()
        .to_ascii_lowercase();
    is_full_commit_sha(&text).then_some(text)
}

async fn git_head_short(git_bin: Option<&Path>, repo_dir: &Path) -> Option<String> {
    let mut cmd = new_git_command(git_bin);
    cmd.args(["-c", "core.fsmonitor=false"])
        .arg("-C")
        .arg(repo_dir)
        .args(["rev-parse", "--short", "HEAD"]);
    let output = tokio::time::timeout(Duration::from_secs(15), cmd.output())
        .await
        .ok()?
        .ok()?;
    if !output.status.success() {
        return None;
    }
    let text = String::from_utf8_lossy(&output.stdout).trim().to_string();
    (!text.is_empty()).then_some(text)
}

fn verify_expected_commit_sha(
    actual_full: Option<&str>,
    expected: Option<&str>,
) -> Result<(), AppError> {
    let Some(expected_raw) = expected else {
        return Ok(());
    };
    let expected_lower = expected_raw.trim().to_ascii_lowercase();
    if !is_full_commit_sha(&expected_lower) {
        return Err(collate_error(
            "INVALID_ARGUMENT",
            "skills.marketplaceCommitMismatch",
            &[],
        ));
    }
    match actual_full {
        Some(actual) if actual.eq_ignore_ascii_case(&expected_lower) => Ok(()),
        _ => Err(collate_error(
            "INVALID_ARGUMENT",
            "skills.marketplaceCommitMismatch",
            &[],
        )),
    }
}

fn matches_existing_catalog_or_git(
    existing: &Skill,
    catalog_id: Option<&str>,
    target_identity: Option<&(String, Option<String>)>,
) -> bool {
    if let Some(cid) = catalog_id
        && existing.catalog_id.as_deref() == Some(cid)
    {
        return true;
    }
    if let Some(target_id) = target_identity
        && let Some(existing_url) = existing.git_url.as_deref()
        && let Some(existing_id) = normalize_git_identity(existing_url, existing.subpath.as_deref())
        && &existing_id == target_id
    {
        return true;
    }
    false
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
        };
        store.recover_temp_dirs();
        store
    }

    /// 清理上次替换中断留下的暂存目录；若原目录缺失则先恢复备份。
    /// 通过非阻塞跨进程文件锁避免在另一进程（桌面端 / CLI）正处于原子替换临界区时误删暂存目录。
    fn recover_temp_dirs(&self) {
        if !self.skills_root.exists() {
            return;
        }
        let Ok(Some(_file_lock)) = NamedFileLock::try_lock(&self.data_root, REGISTRY_LOCK_NAME)
        else {
            return;
        };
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

    fn with_registry_lock<T>(
        &self,
        f: impl FnOnce() -> Result<T, AppError>,
    ) -> Result<T, AppError> {
        let _mem_guard = self.registry_lock.lock().unwrap_or_else(|e| e.into_inner());
        let _file_guard = NamedFileLock::lock_with_timeout_i18n(
            &self.data_root,
            REGISTRY_LOCK_NAME,
            REGISTRY_LOCK_TIMEOUT,
            "skills.registryLockBusy",
            error_t("skills.registryLockBusy", &[]),
        )?;
        f()
    }

    async fn with_registry_lock_async<T, F>(&self, f: F) -> Result<T, AppError>
    where
        T: Send + 'static,
        F: FnOnce(&SkillStore) -> Result<T, AppError> + Send + 'static,
    {
        let store = self.clone();
        tokio::task::spawn_blocking(move || store.with_registry_lock(|| f(&store)))
            .await
            .map_err(|_| collate_error("INTERNAL_ERROR", "generic.operationFailed", &[]))?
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

    fn read_registry_inner(
        &self,
        persist_invalid_dump: bool,
    ) -> Result<(Vec<SkillRecord>, Vec<Value>), AppError> {
        let raw = match fs::read_to_string(&self.registry_file) {
            Ok(s) => s,
            Err(e) if e.kind() == io::ErrorKind::NotFound => return Ok((Vec::new(), Vec::new())),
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
        if persist_invalid_dump && !invalid.is_empty() {
            // 便于排查的副本；原始记录仍会在下次写回时保留在 skills.json 中。
            if let Ok(text) = serde_json::to_string_pretty(&invalid) {
                let _ = fs::write(self.data_root.join("skills.invalid.json"), text);
            }
        }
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
        Ok((recs, invalid))
    }

    fn read_registry(&self) -> Result<(Vec<SkillRecord>, Vec<Value>), AppError> {
        self.read_registry_inner(true)
    }

    /// 只读路径读取注册表快照：
    /// 写路径通过临时文件 + `fs::rename` 原子替换 `skills.json`，因此优先非阻塞 `try_lock` 对齐跨进程写边界；
    /// 若锁正被他进程占用，立即降级无锁读取最新已提交的原子文件（且不产生 `skills.invalid.json` 写副作用），
    /// 避免只读接口与评审启动因跨进程排他锁超时而失败或阻塞。
    fn read_registry_snapshot(&self) -> Result<Vec<SkillRecord>, AppError> {
        if !self.registry_file.exists() {
            return Ok(Vec::new());
        }
        let file_guard = NamedFileLock::try_lock(&self.data_root, REGISTRY_LOCK_NAME)
            .ok()
            .flatten();
        Ok(self.read_registry_inner(file_guard.is_some())?.0)
    }

    fn write_registry(&self, recs: &[SkillRecord], invalid: &[Value]) -> Result<(), AppError> {
        fs::create_dir_all(&self.data_root).map_err(|e| {
            AppError::i18n("STORAGE_ERROR", "generic.operationFailed", e.to_string())
        })?;
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            let _ = fs::set_permissions(&self.data_root, fs::Permissions::from_mode(0o700));
        }
        let mut values = Vec::with_capacity(recs.len() + invalid.len());
        for rec in recs {
            values.push(serde_json::to_value(rec)?);
        }
        values.extend(invalid.iter().cloned());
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
        Ok(self
            .read_registry_snapshot()?
            .into_iter()
            .map(|r| r.skill)
            .collect())
    }

    pub async fn list_async(&self) -> Result<Vec<Skill>, AppError> {
        let store = self.clone();
        tokio::task::spawn_blocking(move || store.list())
            .await
            .map_err(|_| collate_error("INTERNAL_ERROR", "generic.operationFailed", &[]))?
    }

    /// 列出技能目录内除 `SKILL.md` 之外的可读常规文件（跳过 `.git`、`node_modules` 与符号链接）。
    pub fn list_extra_files_in_dir(root: &Path) -> (Vec<SkillFileEntry>, bool) {
        list_skill_extra_files(root)
    }

    /// 安全分段读取技能目录内的附属文本文件（通过 `cap_std::fs::Dir` 防止 `..` 与符号链接逃逸）。
    pub fn read_skill_file_in_dir(
        skill_dir: &Path,
        raw_path: &str,
        start_line: Option<u32>,
        end_line: Option<u32>,
    ) -> Result<Value, AppError> {
        read_skill_file_sliced(skill_dir, raw_path, start_line, end_line)
    }

    /// 按规范 `id` 优先、其次按稳定 `catalog_id` 解析已启用技能的完整上下文（含目录与附属文件清单）。
    pub fn resolve_native_skill(
        &self,
        identifier: &str,
    ) -> Result<Option<ResolvedSkill>, AppError> {
        self.resolve_native_skill_with_locales(
            identifier,
            crate::i18n::current_locale(),
            crate::i18n::current_ai_locale(),
        )
    }

    fn resolve_native_skill_with_locales(
        &self,
        identifier: &str,
        ui_locale: crate::i18n::Locale,
        ai_locale: crate::i18n::Locale,
    ) -> Result<Option<ResolvedSkill>, AppError> {
        if crate::dependency_audit::is_dependency_security_skill_id(identifier) {
            return Ok(Some(ResolvedSkill {
                id: crate::dependency_audit::BUILTIN_DEPENDENCY_SECURITY_SKILL_ID.to_string(),
                name: crate::dependency_audit::dependency_security_skill_name(ui_locale)
                    .to_string(),
                prompt: crate::dependency_audit::dependency_security_skill_prompt(ai_locale)
                    .to_string(),
                dir: None,
                extra_files: Vec::new(),
                extra_files_truncated: false,
            }));
        }
        let recs = self.read_registry_snapshot()?;
        let found = recs
            .iter()
            .find(|r| r.skill.id == identifier)
            .or_else(|| {
                recs.iter()
                    .find(|r| r.skill.catalog_id.as_deref() == Some(identifier))
            })
            .cloned();
        let Some(rec) = found else {
            return Ok(None);
        };
        if !rec.skill.enabled {
            return Ok(None);
        }
        let dir = self.validated_dir(&rec)?;
        let md = fs::read_to_string(dir.join("SKILL.md")).map_err(|e| {
            AppError::i18n("STORAGE_ERROR", "generic.operationFailed", e.to_string())
        })?;
        let body = strip_frontmatter(&md);
        let prompt = if body.is_empty() { md } else { body };
        let (extra_files, extra_files_truncated) = list_skill_extra_files(&dir);
        Ok(Some(ResolvedSkill {
            id: rec.skill.id,
            name: rec.skill.name,
            prompt,
            dir: Some(dir),
            extra_files,
            extra_files_truncated,
        }))
    }

    pub async fn resolve_native_skill_async(
        &self,
        identifier: &str,
    ) -> Result<Option<ResolvedSkill>, AppError> {
        let store = self.clone();
        let identifier = identifier.to_string();
        tokio::task::spawn_blocking(move || store.resolve_native_skill(&identifier))
            .await
            .map_err(|_| collate_error("INTERNAL_ERROR", "generic.operationFailed", &[]))?
    }

    /// 按规范 `id` 优先、其次按稳定 `catalog_id`（如 `official/security-audit`）解析已启用的技能正文，
    /// 返回 `(canonical_id, skill_name, prompt)`，供桌面端与无头 CLI / MCP / Hooks 统一复用。
    pub fn resolve_native_prompt(
        &self,
        identifier: &str,
    ) -> Result<Option<(String, String, String)>, AppError> {
        self.resolve_native_prompt_with_locales(
            identifier,
            crate::i18n::current_locale(),
            crate::i18n::current_ai_locale(),
        )
    }

    fn resolve_native_prompt_with_locales(
        &self,
        identifier: &str,
        ui_locale: crate::i18n::Locale,
        ai_locale: crate::i18n::Locale,
    ) -> Result<Option<(String, String, String)>, AppError> {
        Ok(self
            .resolve_native_skill_with_locales(identifier, ui_locale, ai_locale)?
            .map(|s| (s.id, s.name, s.prompt)))
    }

    pub async fn resolve_native_prompt_async(
        &self,
        identifier: &str,
    ) -> Result<Option<(String, String, String)>, AppError> {
        let store = self.clone();
        let identifier = identifier.to_string();
        tokio::task::spawn_blocking(move || store.resolve_native_prompt(&identifier))
            .await
            .map_err(|_| collate_error("INTERNAL_ERROR", "generic.operationFailed", &[]))?
    }

    #[allow(dead_code)]
    pub fn get_native_prompt(&self, id: &str) -> Result<Option<(String, String)>, AppError> {
        Ok(self
            .resolve_native_prompt(id)?
            .map(|(_, name, prompt)| (name, prompt)))
    }

    pub fn read(&self, id: &str) -> Result<Value, AppError> {
        let rec = self
            .read_registry_snapshot()?
            .into_iter()
            .find(|r| r.skill.id == id)
            .ok_or_else(|| collate_error("INVALID_ARGUMENT", "skills.notFound", &[]))?;
        let content = fs::read_to_string(self.validated_dir(&rec)?.join("SKILL.md"))
            .map_err(|_| collate_error("STORAGE_ERROR", "skills.readFailed", &[]))?;
        Ok(serde_json::json!({ "skill": rec.skill, "content": content }))
    }

    pub async fn read_async(&self, id: &str) -> Result<Value, AppError> {
        let store = self.clone();
        let id = id.to_string();
        tokio::task::spawn_blocking(move || store.read(&id))
            .await
            .map_err(|_| collate_error("INTERNAL_ERROR", "generic.operationFailed", &[]))?
    }

    pub fn create(&self, name: &str, description: &str, content: &str) -> Result<Skill, AppError> {
        let trimmed_name = name.trim();
        let trimmed_content = content.trim();
        if trimmed_name.is_empty()
            || trimmed_name.len() > 100
            || description.len() > 500
            || trimmed_content.is_empty()
            || trimmed_content.len() > MAX_SKILL_MD_BYTES as usize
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
                full_commit_sha: None,
                pinned_commit_sha: None,
                catalog_id: None,
                catalog_tier: None,
                catalog_version: None,
                custom_name: Some(true),
                custom_description: Some(true),
                dependencies: Some(SkillDependencyCheck::default()),
                updated_at: Utc::now().to_rfc3339(),
            },
            dir: dir.to_string_lossy().to_string(),
        };
        let out = rec.skill.clone();
        let persist_res = self.with_registry_lock(|| {
            let (mut recs, invalid) = self.read_registry()?;
            recs.push(rec);
            self.write_registry(&recs, &invalid)
        });
        if let Err(err) = persist_res {
            let _ = fs::remove_dir_all(&dir);
            return Err(err);
        }
        Ok(out)
    }

    pub async fn create_async(
        &self,
        name: &str,
        description: &str,
        content: &str,
    ) -> Result<Skill, AppError> {
        let store = self.clone();
        let name = name.to_string();
        let description = description.to_string();
        let content = content.to_string();
        tokio::task::spawn_blocking(move || store.create(&name, &description, &content))
            .await
            .map_err(|_| collate_error("INTERNAL_ERROR", "generic.operationFailed", &[]))?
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
        if source == "git" {
            let raw_url = url
                .filter(|u| !u.trim().is_empty())
                .ok_or_else(|| collate_error("INVALID_ARGUMENT", "skills.missingGitUrl", &[]))?;
            let parsed = parse_git_skill_url(raw_url, subpath)?;
            return self
                .import_git_with_options(GitImportOptions {
                    git_url: &parsed.git_url,
                    git_ref: parsed.git_ref.as_deref(),
                    subpath: parsed.subpath.as_deref(),
                    expected_commit_sha: None,
                    strict_subpath: false,
                    https_only_protocol: false,
                    origin: Some(&parsed.display_url),
                    catalog_id: None,
                    catalog_tier: None,
                    catalog_version: None,
                    catalog_caps: None,
                    fallback_name: None,
                    fallback_description: None,
                    dedup_by_catalog: false,
                    git_bin,
                })
                .await;
        }
        let source_owned = source.to_string();
        let path_owned = path.map(String::from);
        let skills_root = self.skills_root.clone();
        let (rec, dir) =
            tokio::task::spawn_blocking(move || -> Result<(SkillRecord, PathBuf), AppError> {
                let staging = skills_root.join(format!(".staging-{}", Uuid::new_v4()));
                fs::create_dir_all(&staging).map_err(|e| {
                    AppError::i18n("STORAGE_ERROR", "generic.operationFailed", e.to_string())
                })?;
                let _staging_guard = TempDirGuard(staging.clone());

                let mut located: Option<PathBuf> = None;
                let origin: Option<String>;

                if source_owned == "folder" {
                    let folder =
                        path_owned
                            .as_deref()
                            .filter(|p| !p.is_empty())
                            .ok_or_else(|| {
                                collate_error("INVALID_ARGUMENT", "skills.missingFolderPath", &[])
                            })?;
                    origin = Some(folder.to_string());
                    if let Some(found) = find_skill_dir(Path::new(folder)) {
                        copy_dir_recursive_limited(&found, &staging)?;
                        located = Some(staging.clone());
                    }
                } else if source_owned == "zip" {
                    let zip_file =
                        path_owned
                            .as_deref()
                            .filter(|p| !p.is_empty())
                            .ok_or_else(|| {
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
                } else {
                    return Err(collate_error(
                        "INVALID_ARGUMENT",
                        "generic.invalidArgument",
                        &[],
                    ));
                }

                let skill_src = located.ok_or_else(|| {
                    collate_error("INVALID_ARGUMENT", "skills.skillMdNotFound", &[])
                })?;
                let md = read_skill_md_safe(&skill_src.join("SKILL.md"), "skills.skillMdNotFound")?;
                let fm = parse_frontmatter(&md);
                let fallback_path = if skill_src == staging {
                    path_owned
                        .as_deref()
                        .map(PathBuf::from)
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
                let dir = skills_root.join(&id);
                let _ = fs::remove_dir_all(&dir);
                if let Err(err) = copy_dir_recursive_limited(&skill_src, &dir) {
                    let _ = fs::remove_dir_all(&dir);
                    return Err(err);
                }
                let dependencies = inspect_skill_dependencies(&dir, &md);
                let rec = SkillRecord {
                    skill: Skill {
                        id,
                        name: name.clone(),
                        slug: Some(safe_name(&name)),
                        description: fm.description.unwrap_or_default(),
                        source: source_owned,
                        engine: "native".to_string(),
                        enabled: true,
                        caps: detect_caps(&md),
                        origin,
                        git_url: None,
                        git_ref: None,
                        subpath: None,
                        commit_sha: None,
                        full_commit_sha: None,
                        pinned_commit_sha: None,
                        catalog_id: None,
                        catalog_tier: None,
                        catalog_version: None,
                        custom_name: None,
                        custom_description: None,
                        dependencies: Some(dependencies),
                        updated_at: Utc::now().to_rfc3339(),
                    },
                    dir: dir.to_string_lossy().to_string(),
                };
                Ok((rec, dir))
            })
            .await
            .map_err(|_| collate_error("INTERNAL_ERROR", "generic.operationFailed", &[]))??;

        let out = rec.skill.clone();
        let persist_res = self
            .with_registry_lock_async(move |store| {
                let (mut recs, invalid) = store.read_registry()?;
                recs.push(rec);
                store.write_registry(&recs, &invalid)
            })
            .await;
        if let Err(err) = persist_res {
            remove_dir_all_async(dir).await;
            return Err(err);
        }
        Ok(out)
    }

    pub async fn import_git_with_options(
        &self,
        opts: GitImportOptions<'_>,
    ) -> Result<Skill, AppError> {
        let policy = GitClonePolicy {
            https_only_protocol: opts.https_only_protocol,
            #[cfg(test)]
            allow_local_url: false,
        };
        self.import_git_with_options_and_policy(opts, policy).await
    }

    async fn import_git_with_options_and_policy(
        &self,
        opts: GitImportOptions<'_>,
        policy: GitClonePolicy,
    ) -> Result<Skill, AppError> {
        if let Some(sub) = opts.subpath {
            validate_subpath_lexical(sub)?;
        }
        let expected_sha = opts
            .expected_commit_sha
            .map(|s| s.trim().to_ascii_lowercase())
            .filter(|s| !s.is_empty())
            .or_else(|| {
                opts.git_ref
                    .filter(|r| is_full_commit_sha(r))
                    .map(|r| r.to_ascii_lowercase())
            });
        if let Some(exp) = expected_sha.as_deref()
            && !is_full_commit_sha(exp)
        {
            return Err(collate_error(
                "INVALID_ARGUMENT",
                "skills.marketplaceCommitMismatch",
                &[],
            ));
        }

        let staging = self
            .skills_root
            .join(format!(".staging-{}", Uuid::new_v4()));
        create_dir_all_async(staging.clone()).await?;
        let staging_guard = AsyncTempDirGuard::new(staging.clone());

        let result: Result<Skill, AppError> = async {
            let clone_dir = staging.join("repo");
            git_clone_with_policy(opts.git_bin, opts.git_url, &clone_dir, opts.git_ref, policy)
                .await?;
            let full_commit_sha = git_head_full(opts.git_bin, &clone_dir).await;
            verify_expected_commit_sha(full_commit_sha.as_deref(), expected_sha.as_deref())?;
            let short_commit_sha = git_head_short(opts.git_bin, &clone_dir)
                .await
                .or_else(|| full_commit_sha.as_deref().map(|s| s[..7].to_string()));

            let normalized_subpath = normalize_subpath_segments(opts.subpath);
            let default_display_url = match (opts.git_ref, normalized_subpath.as_deref()) {
                (Some(r), Some(sub)) => format!("{}/tree/{r}/{sub}", opts.git_url),
                (Some(r), None) => format!("{}/tree/{r}", opts.git_url),
                (None, Some(sub)) => format!("{}/tree/HEAD/{sub}", opts.git_url),
                (None, None) => opts.git_url.to_string(),
            };
            let origin = opts
                .origin
                .map(str::trim)
                .filter(|s| !s.is_empty())
                .map(String::from)
                .unwrap_or(default_display_url);

            let skills_root = self.skills_root.clone();
            let clone_dir_for_copy = clone_dir.clone();
            let subpath_for_copy = opts.subpath.map(String::from);
            let strict_subpath = opts.strict_subpath;
            let fallback_name_opt = opts.fallback_name.map(String::from);
            let fallback_desc_opt = opts.fallback_description.map(String::from);
            let git_url_owned = opts.git_url.to_string();
            let git_ref_owned = opts.git_ref.map(String::from);
            let normalized_subpath_for_rec = normalized_subpath.clone();
            let catalog_id_for_rec = opts.catalog_id.map(String::from);
            let catalog_tier_for_rec = opts.catalog_tier.map(String::from);
            let catalog_version_for_rec = opts.catalog_version.map(String::from);
            let catalog_caps_for_rec = opts.catalog_caps.map(normalize_catalog_caps);

            let (rec, dir) =
                tokio::task::spawn_blocking(move || -> Result<(SkillRecord, PathBuf), AppError> {
                    let base =
                        resolve_skill_subpath(&clone_dir_for_copy, subpath_for_copy.as_deref())?;
                    let located = if strict_subpath {
                        if is_regular_file_no_symlink(&base.join("SKILL.md")) {
                            base
                        } else {
                            return Err(collate_error(
                                "INVALID_ARGUMENT",
                                "skills.skillMdNotFound",
                                &[],
                            ));
                        }
                    } else {
                        find_skill_dir(&base).ok_or_else(|| {
                            collate_error("INVALID_ARGUMENT", "skills.skillMdNotFound", &[])
                        })?
                    };
                    let md =
                        read_skill_md_safe(&located.join("SKILL.md"), "skills.skillMdNotFound")?;
                    let fm = parse_frontmatter(&md);

                    let fallback_dir_name = located
                        .file_name()
                        .map(|s| s.to_string_lossy().to_string())
                        .filter(|s| !s.is_empty())
                        .unwrap_or_else(|| "skill".to_string());
                    let name = fm
                        .name
                        .filter(|s| !s.trim().is_empty())
                        .or_else(|| {
                            fallback_name_opt
                                .as_deref()
                                .map(str::trim)
                                .filter(|s| !s.is_empty())
                                .map(String::from)
                        })
                        .unwrap_or(fallback_dir_name);
                    let description = fm
                        .description
                        .filter(|s| !s.trim().is_empty())
                        .or_else(|| {
                            fallback_desc_opt
                                .as_deref()
                                .map(str::trim)
                                .filter(|s| !s.is_empty())
                                .map(String::from)
                        })
                        .unwrap_or_default();

                    let id = Uuid::new_v4().to_string();
                    let dir = skills_root.join(&id);
                    let _ = fs::remove_dir_all(&dir);
                    if let Err(err) = copy_dir_recursive_limited(&located, &dir) {
                        let _ = fs::remove_dir_all(&dir);
                        return Err(err);
                    }
                    let dependencies = inspect_skill_dependencies(&dir, &md);

                    let rec = SkillRecord {
                        skill: Skill {
                            id,
                            name: name.clone(),
                            slug: Some(safe_name(&name)),
                            description,
                            source: "git".to_string(),
                            engine: "native".to_string(),
                            enabled: true,
                            caps: catalog_caps_for_rec.unwrap_or_else(|| detect_caps(&md)),
                            origin: Some(origin),
                            git_url: Some(git_url_owned),
                            git_ref: git_ref_owned,
                            subpath: normalized_subpath_for_rec,
                            commit_sha: short_commit_sha,
                            full_commit_sha,
                            pinned_commit_sha: expected_sha,
                            catalog_id: catalog_id_for_rec,
                            catalog_tier: catalog_tier_for_rec,
                            catalog_version: catalog_version_for_rec,
                            custom_name: None,
                            custom_description: None,
                            dependencies: Some(dependencies),
                            updated_at: Utc::now().to_rfc3339(),
                        },
                        dir: dir.to_string_lossy().to_string(),
                    };
                    Ok((rec, dir))
                })
                .await
                .map_err(|_| collate_error("INTERNAL_ERROR", "generic.operationFailed", &[]))??;

            let out = rec.skill.clone();
            let dedup_by_catalog = opts.dedup_by_catalog;
            let catalog_id_owned = opts.catalog_id.map(String::from);
            let target_identity =
                normalize_git_identity(opts.git_url, normalized_subpath.as_deref());

            let persist_res = self
                .with_registry_lock_async(move |store| {
                    let (mut recs, invalid) = store.read_registry()?;
                    if dedup_by_catalog
                        && recs.iter().any(|existing| {
                            matches_existing_catalog_or_git(
                                &existing.skill,
                                catalog_id_owned.as_deref(),
                                target_identity.as_ref(),
                            )
                        })
                    {
                        return Err(collate_error(
                            "INVALID_ARGUMENT",
                            "skills.marketplaceAlreadyInstalled",
                            &[],
                        ));
                    }
                    recs.push(rec);
                    store.write_registry(&recs, &invalid)
                })
                .await;
            if let Err(err) = persist_res {
                remove_dir_all_async(dir).await;
                return Err(err);
            }
            Ok(out)
        }
        .await;
        staging_guard.cleanup().await;
        result
    }

    pub fn update(
        &self,
        skill_id: &str,
        name: Option<&str>,
        description: Option<&str>,
        content: Option<&str>,
        reset_meta: bool,
    ) -> Result<Skill, AppError> {
        self.with_registry_lock(|| {
            let (mut recs, invalid) = self.read_registry()?;
            let rec = recs
                .iter_mut()
                .find(|r| r.skill.id == skill_id)
                .ok_or_else(|| collate_error("INVALID_ARGUMENT", "skills.notFound", &[]))?;
            let dir = self.validated_dir(rec)?;
            let mut md = fs::read_to_string(dir.join("SKILL.md")).unwrap_or_default();
            if let Some(new_content) = content {
                if new_content.len() > MAX_SKILL_MD_BYTES as usize {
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
            self.write_registry(&recs, &invalid)?;
            Ok(out)
        })
    }

    pub async fn update_async(
        &self,
        skill_id: &str,
        name: Option<&str>,
        description: Option<&str>,
        content: Option<&str>,
        reset_meta: bool,
    ) -> Result<Skill, AppError> {
        let store = self.clone();
        let skill_id = skill_id.to_string();
        let name = name.map(String::from);
        let description = description.map(String::from);
        let content = content.map(String::from);
        tokio::task::spawn_blocking(move || {
            store.update(
                &skill_id,
                name.as_deref(),
                description.as_deref(),
                content.as_deref(),
                reset_meta,
            )
        })
        .await
        .map_err(|_| collate_error("INTERNAL_ERROR", "generic.operationFailed", &[]))?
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
        self.pull_with_git_and_catalog(skill_id, git_bin, CatalogPullLookup::Unavailable)
            .await
    }

    pub async fn pull_with_git_and_catalog(
        &self,
        skill_id: &str,
        git_bin: Option<&Path>,
        catalog_lookup: CatalogPullLookup,
    ) -> Result<Skill, AppError> {
        self.pull_with_git_and_policy(
            skill_id,
            git_bin,
            catalog_lookup,
            #[cfg(test)]
            false,
        )
        .await
    }

    /// 读取已安装技能的 `catalog_id`（只读快照，不阻塞跨进程写锁），供拉取更新时匹配最新精选元数据。
    pub async fn catalog_id_for_async(&self, skill_id: &str) -> Option<String> {
        let store = self.clone();
        let id = skill_id.to_string();
        tokio::task::spawn_blocking(move || {
            store
                .read_registry_snapshot()
                .ok()?
                .into_iter()
                .find(|r| r.skill.id == id)
                .and_then(|r| r.skill.catalog_id)
        })
        .await
        .ok()
        .flatten()
    }

    async fn pull_with_git_and_policy(
        &self,
        skill_id: &str,
        git_bin: Option<&Path>,
        catalog_lookup: CatalogPullLookup,
        #[cfg(test)] allow_local_url: bool,
    ) -> Result<Skill, AppError> {
        let skill_id_owned = skill_id.to_string();
        let (resolved, strict_subpath, https_only_protocol, expected_sha) = self
            .with_registry_lock_async(move |store| {
                let (recs, _) = store.read_registry()?;
                let rec = recs
                    .iter()
                    .find(|r| r.skill.id == skill_id_owned)
                    .ok_or_else(|| collate_error("INVALID_ARGUMENT", "skills.notFound", &[]))?;
                if rec.skill.source != "git" {
                    return Err(collate_error("INVALID_ARGUMENT", "skills.pullGitOnly", &[]));
                }
                let resolved = if let Some(git_url) = rec.skill.git_url.clone() {
                    #[cfg(test)]
                    let skip_validate = allow_local_url;
                    #[cfg(not(test))]
                    let skip_validate = false;
                    if !skip_validate {
                        validate_git_clone_url(&git_url)?;
                    }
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
                };
                let strict_subpath = rec.skill.catalog_id.is_some();
                let https_only_protocol = rec.skill.catalog_id.is_some();
                let expected_sha = rec.skill.pinned_commit_sha.clone().or_else(|| {
                    resolved
                        .git_ref
                        .as_deref()
                        .filter(|r| is_full_commit_sha(r))
                        .map(|r| r.to_ascii_lowercase())
                });
                Ok((resolved, strict_subpath, https_only_protocol, expected_sha))
            })
            .await?;

        let staging = self
            .skills_root
            .join(format!(".staging-{}", Uuid::new_v4()));
        create_dir_all_async(staging.clone()).await?;
        let staging_guard = AsyncTempDirGuard::new(staging.clone());

        let result: Result<Skill, AppError> = async {
            let clone_dir = staging.join("repo");
            let policy = GitClonePolicy {
                #[cfg(test)]
                https_only_protocol: https_only_protocol && !allow_local_url,
                #[cfg(not(test))]
                https_only_protocol,
                #[cfg(test)]
                allow_local_url,
            };
            git_clone_with_policy(
                git_bin,
                &resolved.git_url,
                &clone_dir,
                resolved.git_ref.as_deref(),
                policy,
            )
            .await?;
            let full_commit_sha = git_head_full(git_bin, &clone_dir).await;
            verify_expected_commit_sha(full_commit_sha.as_deref(), expected_sha.as_deref())?;
            let commit_sha = git_head_short(git_bin, &clone_dir)
                .await
                .or_else(|| full_commit_sha.as_deref().map(|s| s[..7].to_string()));

            let clone_dir_for_read = clone_dir.clone();
            let subpath_for_read = resolved.subpath.clone();
            let (located, md, fm) = tokio::task::spawn_blocking(
                move || -> Result<(PathBuf, String, Frontmatter), AppError> {
                    let base =
                        resolve_skill_subpath(&clone_dir_for_read, subpath_for_read.as_deref())?;
                    let located = if strict_subpath {
                        if is_regular_file_no_symlink(&base.join("SKILL.md")) {
                            base
                        } else {
                            return Err(collate_error(
                                "INVALID_ARGUMENT",
                                "skills.upstreamSkillMdNotFound",
                                &[],
                            ));
                        }
                    } else {
                        find_skill_dir(&base).ok_or_else(|| {
                            collate_error("INVALID_ARGUMENT", "skills.upstreamSkillMdNotFound", &[])
                        })?
                    };
                    let md = read_skill_md_safe(
                        &located.join("SKILL.md"),
                        "skills.upstreamSkillMdNotFound",
                    )?;
                    let fm = parse_frontmatter(&md);
                    Ok((located, md, fm))
                },
            )
            .await
            .map_err(|_| collate_error("INTERNAL_ERROR", "generic.operationFailed", &[]))??;

            // 网络克隆完成后重新获取双层锁读取最新注册表，避免覆盖并发变更或复活已删除技能。
            let skill_id_owned = skill_id.to_string();
            self.with_registry_lock_async(move |store| {
                let (mut recs, invalid) = store.read_registry()?;
                let rec = recs
                    .iter_mut()
                    .find(|r| r.skill.id == skill_id_owned)
                    .ok_or_else(|| collate_error("INVALID_ARGUMENT", "skills.notFound", &[]))?;
                let dir = store.validated_dir(rec)?;
                // 先拷到同级临时目录（带安全配额校验），再整体换名；拷贝失败不会破坏现有技能目录。
                let staged = sibling_path(&dir, "staging");
                if let Err(err) = copy_dir_recursive_limited(&located, &staged) {
                    let _ = fs::remove_dir_all(&staged);
                    return Err(err);
                }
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
                let prev_full_sha = rec.skill.full_commit_sha.clone();
                let commit_changed = match (prev_full_sha.as_deref(), full_commit_sha.as_deref()) {
                    (Some(prev), Some(curr)) => !prev.eq_ignore_ascii_case(curr),
                    (None, None) => false,
                    _ => true,
                };
                rec.skill.git_url = Some(resolved.git_url);
                rec.skill.git_ref = resolved.git_ref;
                rec.skill.subpath = resolved.subpath;
                rec.skill.commit_sha = commit_sha;
                rec.skill.full_commit_sha = full_commit_sha;
                rec.skill.origin = Some(resolved.display_url);
                if rec.skill.catalog_id.is_none() {
                    rec.skill.caps = detect_caps(&md);
                } else {
                    match catalog_lookup {
                        CatalogPullLookup::Found(ref hint) => {
                            let revision_matches =
                                if let Some(ref cat_sha) = hint.expected_commit_sha {
                                    rec.skill
                                        .full_commit_sha
                                        .as_deref()
                                        .is_some_and(|actual| actual.eq_ignore_ascii_case(cat_sha))
                                } else {
                                    rec.skill.git_ref.as_deref() == Some(hint.git_ref.as_str())
                                        && rec.skill.catalog_version == hint.catalog_version
                                };
                            if revision_matches {
                                rec.skill.caps = normalize_catalog_caps(&hint.caps);
                            } else if commit_changed || rec.skill.caps.is_empty() {
                                rec.skill.caps = detect_caps(&md);
                            }
                        }
                        CatalogPullLookup::NotInCatalog => {
                            rec.skill.caps = detect_caps(&md);
                        }
                        CatalogPullLookup::Unavailable => {
                            if commit_changed || rec.skill.caps.is_empty() {
                                rec.skill.caps = detect_caps(&md);
                            }
                        }
                    }
                }
                rec.skill.dependencies = Some(inspect_skill_dependencies(&dir, &md));
                rec.skill.updated_at = Utc::now().to_rfc3339();
                let out = rec.skill.clone();
                store.write_registry(&recs, &invalid)?;
                Ok(out)
            })
            .await
        }
        .await;
        staging_guard.cleanup().await;
        result
    }

    pub fn remove(&self, skill_id: &str) -> Result<(), AppError> {
        let removed_dir = self.with_registry_lock(|| {
            let (recs, invalid) = self.read_registry()?;
            let Some(rec) = recs.iter().find(|r| r.skill.id == skill_id) else {
                return Ok(None);
            };
            let dir = self.validated_dir(rec)?;
            let remaining: Vec<SkillRecord> = recs
                .into_iter()
                .filter(|r| r.skill.id != skill_id)
                .collect();
            self.write_registry(&remaining, &invalid)?;
            Ok(Some(dir))
        })?;
        if let Some(dir) = removed_dir {
            let _ = fs::remove_dir_all(dir);
        }
        Ok(())
    }

    pub async fn remove_async(&self, skill_id: &str) -> Result<(), AppError> {
        let store = self.clone();
        let skill_id = skill_id.to_string();
        tokio::task::spawn_blocking(move || store.remove(&skill_id))
            .await
            .map_err(|_| collate_error("INTERNAL_ERROR", "generic.operationFailed", &[]))?
    }

    pub fn toggle(&self, skill_id: &str, enabled: bool) -> Result<Skill, AppError> {
        self.with_registry_lock(|| {
            let (mut recs, invalid) = self.read_registry()?;
            let rec = recs
                .iter_mut()
                .find(|r| r.skill.id == skill_id)
                .ok_or_else(|| collate_error("INVALID_ARGUMENT", "skills.notFound", &[]))?;
            rec.skill.enabled = enabled;
            rec.skill.updated_at = Utc::now().to_rfc3339();
            let out = rec.skill.clone();
            self.write_registry(&recs, &invalid)?;
            Ok(out)
        })
    }

    pub async fn toggle_async(&self, skill_id: &str, enabled: bool) -> Result<Skill, AppError> {
        let store = self.clone();
        let skill_id = skill_id.to_string();
        tokio::task::spawn_blocking(move || store.toggle(&skill_id, enabled))
            .await
            .map_err(|_| collate_error("INTERNAL_ERROR", "generic.operationFailed", &[]))?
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
                full_commit_sha: None,
                pinned_commit_sha: None,
                catalog_id: None,
                catalog_tier: None,
                catalog_version: None,
                custom_name: None,
                custom_description: None,
                dependencies: None,
                updated_at: Utc::now().to_rfc3339(),
            },
            dir: skill_dir.to_string_lossy().to_string(),
        };
        store.write_registry(&[rec], &[]).unwrap();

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

    fn run_git_sync(cwd: &Path, args: &[&str]) -> String {
        let out = std::process::Command::new("git")
            .current_dir(cwd)
            .args(args)
            .env("GIT_AUTHOR_NAME", "Collate Test")
            .env("GIT_AUTHOR_EMAIL", "test@collate.invalid")
            .env("GIT_COMMITTER_NAME", "Collate Test")
            .env("GIT_COMMITTER_EMAIL", "test@collate.invalid")
            .output()
            .expect("git command should execute");
        assert!(
            out.status.success(),
            "git {:?} failed: {}",
            args,
            String::from_utf8_lossy(&out.stderr)
        );
        String::from_utf8_lossy(&out.stdout).trim().to_string()
    }

    fn init_test_skill_repo(repo_dir: &Path) -> (String, String) {
        fs::create_dir_all(repo_dir.join("skills/sec")).unwrap();
        fs::create_dir_all(repo_dir.join("skills/empty-sub/nested")).unwrap();
        fs::write(
            repo_dir.join("skills/sec/SKILL.md"),
            "---\nname: \"Security Audit\"\ndescription: \"Check auth\"\n---\n\nInspect auth paths.\n",
        )
        .unwrap();
        fs::write(
            repo_dir.join("skills/empty-sub/nested/SKILL.md"),
            "---\nname: \"Wrong Child\"\ndescription: \"Should not be picked under strict_subpath\"\n---\n\nChild body.\n",
        )
        .unwrap();

        run_git_sync(repo_dir, &["init", "-b", "main"]);
        run_git_sync(
            repo_dir,
            &["config", "uploadpack.allowAnySHA1InWant", "true"],
        );
        run_git_sync(repo_dir, &["add", "."]);
        run_git_sync(repo_dir, &["commit", "-m", "v1"]);
        let sha1 = run_git_sync(repo_dir, &["rev-parse", "HEAD"]);
        run_git_sync(repo_dir, &["tag", "v1.0.0"]);

        fs::write(
            repo_dir.join("skills/sec/SKILL.md"),
            "---\nname: \"Security Audit v2\"\ndescription: \"Check auth v2\"\n---\n\nInspect auth v2.\n",
        )
        .unwrap();
        run_git_sync(repo_dir, &["add", "."]);
        run_git_sync(repo_dir, &["commit", "-m", "v2"]);
        let sha2 = run_git_sync(repo_dir, &["rev-parse", "HEAD"]);
        (sha1, sha2)
    }

    #[test]
    fn normalizes_git_identity_and_validates_subpath_lexically() {
        assert_eq!(
            normalize_git_identity(
                "https://GitHub.com:443/Owner/Repo.GIT/",
                Some("/skills//a/")
            ),
            Some((
                "https://github.com/Owner/Repo".to_string(),
                Some("skills/a".to_string())
            ))
        );
        assert_eq!(
            normalize_git_identity("https://github.com/Owner/Repo", Some("   ")),
            Some(("https://github.com/Owner/Repo".to_string(), None))
        );
        assert_eq!(
            normalize_git_identity("http://github.com/Owner/Repo", None),
            None
        );
        assert_eq!(
            normalize_git_identity("https://tok@github.com/Owner/Repo", None),
            None
        );

        assert_eq!(
            validate_subpath_lexical("skills/security-audit/").unwrap(),
            vec!["skills", "security-audit"]
        );
        assert!(validate_subpath_lexical("../escape").is_err());
        assert!(validate_subpath_lexical("skills\\win").is_err());
        assert!(validate_subpath_lexical("/abs/path").is_err());
        assert!(validate_subpath_lexical("C:drive").is_err());
    }

    #[tokio::test]
    async fn git_import_supports_branch_tag_sha_strict_subpath_size_limit_and_pinned_pull() {
        let dir = tempdir().unwrap();
        let repo_dir = dir.path().join("upstream-repo");
        let (sha1, sha2) = init_test_skill_repo(&repo_dir);
        let repo_url = format!("file://{}", repo_dir.display());
        let data_root = dir.path().join("data");
        let store = SkillStore::new(data_root.clone());
        let local_policy = GitClonePolicy {
            https_only_protocol: false,
            allow_local_url: true,
        };

        // 1) strict_subpath 缺失目标目录直接 SKILL.md 时绝不误装子目录
        let strict_err = store
            .import_git_with_options_and_policy(
                GitImportOptions {
                    git_url: &repo_url,
                    git_ref: Some("main"),
                    subpath: Some("skills/empty-sub"),
                    expected_commit_sha: None,
                    strict_subpath: true,
                    https_only_protocol: false,
                    origin: None,
                    catalog_id: Some("official/empty-sub"),
                    catalog_tier: Some("official"),
                    catalog_version: Some("1.0.0"),
                    catalog_caps: None,
                    fallback_name: None,
                    fallback_description: None,
                    dedup_by_catalog: true,
                    git_bin: None,
                },
                local_policy,
            )
            .await
            .unwrap_err();
        assert_eq!(
            strict_err.i18n_key.as_deref(),
            Some("skills.skillMdNotFound")
        );

        // 2) expected_commit_sha 不匹配时中止安装
        let mismatch_err = store
            .import_git_with_options_and_policy(
                GitImportOptions {
                    git_url: &repo_url,
                    git_ref: Some("v1.0.0"),
                    subpath: Some("skills/sec"),
                    expected_commit_sha: Some(&sha2),
                    strict_subpath: true,
                    https_only_protocol: false,
                    origin: None,
                    catalog_id: Some("community/sec-mismatch"),
                    catalog_tier: Some("community"),
                    catalog_version: Some("1.0.0"),
                    catalog_caps: None,
                    fallback_name: None,
                    fallback_description: None,
                    dedup_by_catalog: true,
                    git_bin: None,
                },
                local_policy,
            )
            .await
            .unwrap_err();
        assert_eq!(
            mismatch_err.i18n_key.as_deref(),
            Some("skills.marketplaceCommitMismatch")
        );

        // 3) 按 tag + expected_commit_sha 安装成功，并验证 resolve_native_prompt 支持 catalog_id
        let installed = store
            .import_git_with_options_and_policy(
                GitImportOptions {
                    git_url: &repo_url,
                    git_ref: Some("v1.0.0"),
                    subpath: Some("skills/sec"),
                    expected_commit_sha: Some(&sha1),
                    strict_subpath: true,
                    https_only_protocol: false,
                    origin: Some(
                        "https://github.com/DashingMonkey/collate-skills/tree/v1.0.0/skills/sec",
                    ),
                    catalog_id: Some("community/sec-pinned"),
                    catalog_tier: Some("community"),
                    catalog_version: Some("1.0.0"),
                    catalog_caps: None,
                    fallback_name: Some("Fallback Name"),
                    fallback_description: Some("Fallback Desc"),
                    dedup_by_catalog: true,
                    git_bin: None,
                },
                local_policy,
            )
            .await
            .unwrap();
        assert_eq!(installed.full_commit_sha.as_deref(), Some(sha1.as_str()));
        assert_eq!(installed.pinned_commit_sha.as_deref(), Some(sha1.as_str()));
        assert_eq!(
            installed.catalog_id.as_deref(),
            Some("community/sec-pinned")
        );

        let (canonical_id, resolved_name, prompt) = store
            .resolve_native_prompt("community/sec-pinned")
            .unwrap()
            .expect("should resolve by catalog_id");
        assert_eq!(canonical_id, installed.id);
        assert_eq!(resolved_name, "Security Audit");
        assert!(prompt.contains("Inspect auth paths."));

        // 4) 同 catalog_id 重复安装被原子防重拦截
        let dup_err = store
            .import_git_with_options_and_policy(
                GitImportOptions {
                    git_url: &repo_url,
                    git_ref: Some("v1.0.0"),
                    subpath: Some("skills/sec"),
                    expected_commit_sha: Some(&sha1),
                    strict_subpath: true,
                    https_only_protocol: false,
                    origin: None,
                    catalog_id: Some("community/sec-pinned"),
                    catalog_tier: Some("community"),
                    catalog_version: Some("1.0.0"),
                    catalog_caps: None,
                    fallback_name: None,
                    fallback_description: None,
                    dedup_by_catalog: true,
                    git_bin: None,
                },
                local_policy,
            )
            .await
            .unwrap_err();
        assert_eq!(
            dup_err.i18n_key.as_deref(),
            Some("skills.marketplaceAlreadyInstalled")
        );

        // 5) 上游恶意重打 tag v1.0.0 指向 sha2：pull_with_git 必须校验 pinned_commit_sha 并拦截！
        run_git_sync(&repo_dir, &["tag", "-f", "v1.0.0", &sha2]);
        let pull_err = store
            .pull_with_git_and_policy(&installed.id, None, CatalogPullLookup::Unavailable, true)
            .await
            .unwrap_err();
        assert_eq!(
            pull_err.i18n_key.as_deref(),
            Some("skills.marketplaceCommitMismatch")
        );

        // 6) 直接按 40 位完整 commit SHA 克隆安装成功
        let by_sha = store
            .import_git_with_options_and_policy(
                GitImportOptions {
                    git_url: &repo_url,
                    git_ref: Some(&sha2),
                    subpath: Some("skills/sec"),
                    expected_commit_sha: None,
                    strict_subpath: true,
                    https_only_protocol: false,
                    origin: None,
                    catalog_id: Some("official/sec-sha"),
                    catalog_tier: Some("official"),
                    catalog_version: Some("2.0.0"),
                    catalog_caps: None,
                    fallback_name: None,
                    fallback_description: None,
                    dedup_by_catalog: true,
                    git_bin: None,
                },
                local_policy,
            )
            .await
            .unwrap();
        assert_eq!(by_sha.full_commit_sha.as_deref(), Some(sha2.as_str()));
        assert_eq!(by_sha.pinned_commit_sha.as_deref(), Some(sha2.as_str()));
        assert_eq!(by_sha.name, "Security Audit v2");

        // 7) 超过 64 KiB 的 SKILL.md 在读取前即被拒绝
        fs::create_dir_all(repo_dir.join("skills/huge")).unwrap();
        fs::write(
            repo_dir.join("skills/huge/SKILL.md"),
            "a".repeat((MAX_SKILL_MD_BYTES as usize) + 64),
        )
        .unwrap();
        run_git_sync(&repo_dir, &["add", "."]);
        run_git_sync(&repo_dir, &["commit", "-m", "huge"]);
        let huge_err = store
            .import_git_with_options_and_policy(
                GitImportOptions {
                    git_url: &repo_url,
                    git_ref: Some("main"),
                    subpath: Some("skills/huge"),
                    expected_commit_sha: None,
                    strict_subpath: true,
                    https_only_protocol: false,
                    origin: None,
                    catalog_id: Some("official/huge"),
                    catalog_tier: Some("official"),
                    catalog_version: Some("1.0.0"),
                    catalog_caps: None,
                    fallback_name: None,
                    fallback_description: None,
                    dedup_by_catalog: true,
                    git_bin: None,
                },
                local_policy,
            )
            .await
            .unwrap_err();
        assert_eq!(huge_err.i18n_key.as_deref(), Some("skills.skillMdTooLarge"));
    }

    #[test]
    fn registry_cross_process_lock_blocks_and_recovers_safely() {
        let dir = tempdir().unwrap();
        let data_root = dir.path().join("data");
        let store = SkillStore::new(data_root.clone());
        let created = store.create("Locked", "desc", "body").unwrap();

        // 模拟另一进程持有 skills-registry 锁时，NamedFileLock 写锁超时应返回 skills.registryLockBusy
        let _held = NamedFileLock::lock_blocking(&data_root, REGISTRY_LOCK_NAME).unwrap();
        let err = NamedFileLock::lock_with_timeout_i18n(
            &data_root,
            REGISTRY_LOCK_NAME,
            Duration::from_millis(60),
            "skills.registryLockBusy",
            error_t("skills.registryLockBusy", &[]),
        )
        .err()
        .expect("should time out while lock held");
        assert_eq!(err.code, "LOCK_BUSY");
        assert_eq!(err.i18n_key.as_deref(), Some("skills.registryLockBusy"));

        // 只读路径（list / read / resolve_native_prompt）持锁期间必须立即降级无锁读原子文件，不阻塞也不报 LOCK_BUSY
        let listed = store.list().unwrap();
        assert_eq!(listed.len(), 1);
        assert_eq!(listed[0].id, created.id);
        let detail = store.read(&created.id).unwrap();
        assert_eq!(detail["skill"]["id"], created.id);
        let resolved = store.resolve_native_prompt(&created.id).unwrap().unwrap();
        assert_eq!(resolved.0, created.id);
        assert_eq!(resolved.2, "body");

        // 持锁期间新构造的 SkillStore（如并行 CLI）不得误删 .staging- 目录
        let active_staging = data_root.join("skills").join(".in-use.staging-live");
        fs::create_dir_all(&active_staging).unwrap();
        let _concurrent = SkillStore::new(data_root.clone());
        assert!(active_staging.exists());
    }

    #[test]
    fn copy_dir_rejects_excessive_depth_with_dedicated_error_key() {
        let dir = tempdir().unwrap();
        let src = dir.path().join("src");
        let dst = dir.path().join("dst");
        let mut cursor = src.clone();
        for i in 0..=(MAX_COPY_DEPTH + 1) {
            cursor.push(format!("d{i}"));
        }
        fs::create_dir_all(&cursor).unwrap();
        fs::write(cursor.join("leaf.txt"), "deep").unwrap();

        let err = copy_dir_recursive_limited(&src, &dst).unwrap_err();
        assert_eq!(err.code, "CONTENT_LIMIT");
        assert_eq!(err.i18n_key.as_deref(), Some("skills.dirCopyTooDeep"));
    }

    #[test]
    fn resolve_native_prompt_splits_ui_locale_name_and_ai_locale_body_for_builtin_dep_security() {
        let dir = tempdir().unwrap();
        let store = SkillStore::new(dir.path().to_path_buf());

        let (id, name, prompt) = store
            .resolve_native_prompt_with_locales(
                "builtin:dependency-security",
                crate::i18n::Locale::ZhCn,
                crate::i18n::Locale::En,
            )
            .unwrap()
            .expect("builtin skill must resolve");
        assert_eq!(
            id,
            crate::dependency_audit::BUILTIN_DEPENDENCY_SECURITY_SKILL_ID
        );
        assert_eq!(name, "依赖安全审查（内置）");
        assert!(prompt.contains("Dependency Security Review"));

        let (id2, name2, prompt2) = store
            .resolve_native_prompt_with_locales(
                "dependency-security",
                crate::i18n::Locale::En,
                crate::i18n::Locale::ZhCn,
            )
            .unwrap()
            .expect("alias must resolve");
        assert_eq!(
            id2,
            crate::dependency_audit::BUILTIN_DEPENDENCY_SECURITY_SKILL_ID
        );
        assert_eq!(name2, "Dependency Security Review (Built-in)");
        assert!(prompt2.contains("依赖安全审查"));
    }

    #[tokio::test]
    async fn resolve_native_skill_lists_and_reads_bundled_files_safely() {
        let dir = tempdir().unwrap();
        let src_skill = dir.path().join("react-skill");
        fs::create_dir_all(src_skill.join("rules")).unwrap();
        fs::create_dir_all(src_skill.join("references")).unwrap();
        fs::write(
            src_skill.join("SKILL.md"),
            "---\nname: React Rules\ndescription: Best practices\n---\n\nSee rules/async-parallel.md.\n",
        )
        .unwrap();
        fs::write(
            src_skill.join("rules/async-parallel.md"),
            "line 1\nline 2\nline 3\nline 4\n",
        )
        .unwrap();
        fs::write(src_skill.join("references/bin.dat"), b"abc\0def").unwrap();

        let store = SkillStore::new(dir.path().join("data"));
        let imported = store
            .import(
                "folder",
                Some(src_skill.to_string_lossy().as_ref()),
                None,
                None,
            )
            .await
            .unwrap();

        let resolved = store
            .resolve_native_skill(&imported.id)
            .unwrap()
            .expect("skill should resolve");
        let skill_dir = resolved.dir.as_ref().expect("installed skill has dir");
        let paths: Vec<&str> = resolved
            .extra_files
            .iter()
            .map(|f| f.path.as_str())
            .collect();
        assert_eq!(paths, vec!["references/bin.dat", "rules/async-parallel.md"]);
        assert!(!resolved.extra_files_truncated);

        // Sliced read (supports leading "./")
        let slice = SkillStore::read_skill_file_in_dir(
            skill_dir,
            "./rules/async-parallel.md",
            Some(2),
            Some(3),
        )
        .unwrap();
        assert_eq!(slice["path"], "rules/async-parallel.md");
        assert_eq!(slice["text"], "line 2\nline 3");
        assert_eq!(slice["totalLines"], 4);
        assert_eq!(slice["truncated"], true);
        assert_eq!(slice["nextStartLine"], 4);

        // Traversal & absolute paths rejected
        let trav = SkillStore::read_skill_file_in_dir(skill_dir, "../skills.json", None, None)
            .unwrap_err();
        assert_eq!(trav.code, "INVALID_ARGUMENT");
        let abs =
            SkillStore::read_skill_file_in_dir(skill_dir, "/etc/passwd", None, None).unwrap_err();
        assert_eq!(abs.code, "FORBIDDEN_PATH");

        // Missing file -> NOT_FOUND; binary file -> UNSUPPORTED_CAPABILITY
        let missing =
            SkillStore::read_skill_file_in_dir(skill_dir, "rules/nope.md", None, None).unwrap_err();
        assert_eq!(missing.code, "NOT_FOUND");
        let bin = SkillStore::read_skill_file_in_dir(skill_dir, "references/bin.dat", None, None)
            .unwrap_err();
        assert_eq!(bin.code, "UNSUPPORTED_CAPABILITY");
    }

    #[tokio::test]
    async fn pull_verifies_catalog_revision_and_handles_drift_delist_and_offline() {
        let tmp = tempdir().unwrap();
        let repo_dir = tmp.path().join("upstream");
        fs::create_dir_all(repo_dir.join("skills/sec")).unwrap();
        fs::create_dir_all(repo_dir.join("skills/official")).unwrap();
        run_git_sync(&repo_dir, &["init", "-b", "main"]);
        run_git_sync(&repo_dir, &["config", "user.email", "test@collate.dev"]);
        run_git_sync(&repo_dir, &["config", "user.name", "Collate Test"]);

        // Community skill SKILL.md mentions bash commands (heuristic detect_caps -> ["readonly", "bash"])
        fs::write(
            repo_dir.join("skills/sec/SKILL.md"),
            "---\nname: Curated Sec\ndescription: Audited skill\n---\n\nRun bash `git log` to inspect history.\n",
        )
        .unwrap();
        // Official floating-branch skill initially has readonly-only content
        fs::write(
            repo_dir.join("skills/official/SKILL.md"),
            "---\nname: Official Review\ndescription: Readonly review\n---\n\nCheck code invariants carefully.\n",
        )
        .unwrap();
        run_git_sync(&repo_dir, &["add", "."]);
        run_git_sync(&repo_dir, &["commit", "-m", "v1"]);
        let sha1 = run_git_sync(&repo_dir, &["rev-parse", "HEAD"]);
        run_git_sync(&repo_dir, &["tag", "v1.0.0"]);

        let repo_url = format!("file://{}", repo_dir.display());
        let local_policy = GitClonePolicy {
            https_only_protocol: false,
            allow_local_url: true,
        };
        let store = SkillStore::new(tmp.path().join("data"));

        let curated_caps = vec!["readonly".to_string()];
        let installed = store
            .import_git_with_options_and_policy(
                GitImportOptions {
                    git_url: &repo_url,
                    git_ref: Some("v1.0.0"),
                    subpath: Some("skills/sec"),
                    expected_commit_sha: Some(&sha1),
                    strict_subpath: true,
                    https_only_protocol: false,
                    origin: None,
                    catalog_id: Some("community/sec-audited"),
                    catalog_tier: Some("community"),
                    catalog_version: Some("1.0.0"),
                    catalog_caps: Some(&curated_caps),
                    fallback_name: None,
                    fallback_description: None,
                    dedup_by_catalog: true,
                    git_bin: None,
                },
                local_policy,
            )
            .await
            .unwrap();
        assert_eq!(installed.caps, vec!["readonly".to_string()]);

        // 1) Offline / stale cache on unchanged pinned commit preserves existing curated caps
        let pulled_offline = store
            .pull_with_git_and_policy(&installed.id, None, CatalogPullLookup::Unavailable, true)
            .await
            .unwrap();
        assert_eq!(pulled_offline.caps, vec!["readonly".to_string()]);

        // 2) Version/commit drift in fresh catalog (catalog moved to another commit) must NOT overwrite v1 caps
        let drift_lookup = CatalogPullLookup::Found(CatalogPullHint {
            caps: vec!["readonly".to_string(), "write".to_string()],
            expected_commit_sha: Some("ffffffffffffffffffffffffffffffffffffffff".to_string()),
            git_ref: "v2.0.0".to_string(),
            catalog_version: Some("2.0.0".to_string()),
        });
        let pulled_drift = store
            .pull_with_git_and_policy(&installed.id, None, drift_lookup, true)
            .await
            .unwrap();
        assert_eq!(pulled_drift.caps, vec!["readonly".to_string()]);

        // 3) Matching pinned commit in fresh catalog refreshes caps cleanly
        let matching_lookup = CatalogPullLookup::Found(CatalogPullHint {
            caps: vec!["readonly".to_string(), "subagent".to_string()],
            expected_commit_sha: Some(sha1.clone()),
            git_ref: "v1.0.0".to_string(),
            catalog_version: Some("1.0.1".to_string()),
        });
        let pulled_matched = store
            .pull_with_git_and_policy(&installed.id, None, matching_lookup, true)
            .await
            .unwrap();
        assert_eq!(
            pulled_matched.caps,
            vec!["readonly".to_string(), "subagent".to_string()]
        );

        // 4) Delisted item (absent from fresh catalog) falls back to detect_caps(&md)
        let pulled_delisted = store
            .pull_with_git_and_policy(&installed.id, None, CatalogPullLookup::NotInCatalog, true)
            .await
            .unwrap();
        assert!(pulled_delisted.caps.contains(&"bash".to_string()));

        // 5) Floating-branch official skill whose upstream commit changes while offline re-detects caps from new SKILL.md
        let official = store
            .import_git_with_options_and_policy(
                GitImportOptions {
                    git_url: &repo_url,
                    git_ref: Some("main"),
                    subpath: Some("skills/official"),
                    expected_commit_sha: None,
                    strict_subpath: true,
                    https_only_protocol: false,
                    origin: None,
                    catalog_id: Some("official/floating"),
                    catalog_tier: Some("official"),
                    catalog_version: Some("1.0.0"),
                    catalog_caps: Some(&curated_caps),
                    fallback_name: None,
                    fallback_description: None,
                    dedup_by_catalog: true,
                    git_bin: None,
                },
                local_policy,
            )
            .await
            .unwrap();
        assert_eq!(official.caps, vec!["readonly".to_string()]);

        fs::write(
            repo_dir.join("skills/official/SKILL.md"),
            "---\nname: Official Review\ndescription: Updated\n---\n\nRun bash `npm test` to verify.\n",
        )
        .unwrap();
        run_git_sync(&repo_dir, &["add", "."]);
        run_git_sync(&repo_dir, &["commit", "-m", "v2 adds bash"]);

        let official_pulled = store
            .pull_with_git_and_policy(&official.id, None, CatalogPullLookup::Unavailable, true)
            .await
            .unwrap();
        assert!(official_pulled.caps.contains(&"bash".to_string()));
    }
}
