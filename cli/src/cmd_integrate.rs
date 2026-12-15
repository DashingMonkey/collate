use crate::{
    cmd_trust::is_repo_trusted,
    runtime::{CliRuntime, FastGitRepoInfo, probe_git_repo_fast, resolve_target_dir},
};
use clap::Args;
use collate_core::{
    data_dir::resolve_data_root, git::Git, store::SCHEMA_VERSION, util::text_contains_collate_hook,
};
use collate_engine::{
    config::{load_repo_config, load_user_config, resolve_effective_config},
    provider::{ProfileConfig, complete},
};
use serde::Serialize;
use serde_json::{Map, Value, json};
use std::{
    fs,
    io::Write,
    path::{Path, PathBuf},
};
use uuid::Uuid;

const GIT_HOOK_MANAGED_MARKER: &str = "# collate-managed-hook";
const CODEX_TOOL_TIMEOUT_SEC: i64 = 300;

#[derive(Debug, Args)]
pub struct IntegrateArgs {
    /// Target host: claude-code | cursor | codex | git-hooks
    pub target: String,

    /// Install into current project directory (default for git-hooks)
    #[arg(long, conflicts_with = "global")]
    pub project: bool,

    /// Install into user global config (default for claude-code, cursor, codex)
    #[arg(long)]
    pub global: bool,

    /// Overwrite or register even when a plugin or existing hook is detected
    #[arg(long)]
    pub force: bool,

    /// Git hook kind (when target is git-hooks): pre-commit | post-commit | both
    #[arg(long, default_value = "both")]
    pub git_hook: String,

    /// Make git pre-commit warn-only instead of blocking commit
    #[arg(long)]
    pub warn_only: bool,

    /// Repository path (defaults to current working directory)
    #[arg(long)]
    pub path: Option<PathBuf>,
}

#[derive(Debug, Args)]
pub struct UninstallArgs {
    /// Target host: claude-code | cursor | codex | git-hooks
    pub target: String,

    #[arg(long, conflicts_with = "global")]
    pub project: bool,

    #[arg(long)]
    pub global: bool,

    #[arg(long)]
    pub path: Option<PathBuf>,
}

#[derive(Debug, Args)]
pub struct DoctorArgs {
    /// Probe active model connectivity with a minimal request
    #[arg(long)]
    pub ping: bool,

    /// Output structured JSON report
    #[arg(long)]
    pub json: bool,

    /// Repository path to inspect (defaults to current working directory)
    #[arg(long)]
    pub path: Option<PathBuf>,
}

fn resolve_collate_abs_path() -> Result<String, String> {
    let exe = std::env::current_exe().map_err(|e| format!("failed to resolve binary path: {e}"))?;
    let canon = exe.canonicalize().unwrap_or(exe);
    // Windows `canonicalize()` 会带 `\\?\` verbatim 前缀，写入宿主配置或 Git Bash 脚本会直接失效，统一剥离。
    Ok(collate_core::util::display_path(&canon))
}

fn quote_posix_shell_arg(path: &str) -> String {
    let safe = !path.is_empty()
        && path.bytes().all(|b| {
            b.is_ascii_alphanumeric() || matches!(b, b'/' | b'.' | b'_' | b'-' | b':' | b'@' | b'+')
        });
    if safe {
        path.to_string()
    } else {
        format!("'{}'", path.replace('\'', "'\\''"))
    }
}

fn quote_shell_arg(path: &str) -> String {
    #[cfg(windows)]
    {
        let needs_quotes = path.is_empty()
            || path.chars().any(|c| {
                c.is_whitespace()
                    || matches!(
                        c,
                        '"' | '\''
                            | '&'
                            | '|'
                            | '<'
                            | '>'
                            | '^'
                            | '('
                            | ')'
                            | '%'
                            | '!'
                            | ';'
                            | ','
                            | '='
                    )
            });
        if needs_quotes {
            format!("\"{}\"", path.replace('"', "\\\""))
        } else {
            path.to_string()
        }
    }
    #[cfg(not(windows))]
    {
        quote_posix_shell_arg(path)
    }
}

fn home_dir() -> Result<PathBuf, String> {
    dirs::home_dir().ok_or_else(|| "cannot resolve user home directory".to_string())
}

pub async fn run_integrate(args: IntegrateArgs) -> i32 {
    run_integrate_with_data_root(args, None).await
}

async fn run_integrate_with_data_root(
    args: IntegrateArgs,
    data_root_override: Option<PathBuf>,
) -> i32 {
    let target = args.target.trim().to_ascii_lowercase();
    let collate_bin = match resolve_collate_abs_path() {
        Ok(b) => b,
        Err(e) => {
            eprintln!("collate integrate: {e}");
            return 2;
        }
    };
    let cwd = resolve_target_dir(args.path.as_deref());
    let is_project = args.project || (target == "git-hooks" && !args.global);

    let result = match target.as_str() {
        "claude-code" | "claude" => {
            integrate_claude_code(&collate_bin, &cwd, is_project, args.force)
        }
        "cursor" => integrate_cursor(&collate_bin, &cwd, is_project),
        "codex" => integrate_codex(&collate_bin, &cwd, is_project),
        "git-hooks" | "git" => integrate_git_hooks(
            &collate_bin,
            &cwd,
            &args.git_hook,
            args.warn_only,
            args.force,
        ),
        other => Err(format!(
            "unsupported target \"{other}\" (expected: claude-code, cursor, codex, git-hooks)"
        )),
    };

    match result {
        Ok(summary) => {
            // 仅在目标校验通过且接入实际落盘成功后，才将项目级仓库写入 trusted_repositories，避免失败退出时静默授信。
            if is_project {
                let runtime_res = match data_root_override {
                    Some(dir) => CliRuntime::open_at(dir),
                    None => CliRuntime::open(),
                };
                if let Ok(runtime) = runtime_res
                    && let Ok(info) = runtime.probe_git_repo(&cwd)
                {
                    let _ = runtime
                        .core
                        .call(
                            "trust.add",
                            json!({
                                "commonDirIdentity": info.common_dir_identity,
                                "displayPath": info.display_root,
                                "source": "project-integrate",
                            }),
                        )
                        .await;
                }
            }
            println!("{summary}");
            0
        }
        Err(msg) => {
            eprintln!("collate integrate {target} failed: {msg}");
            2
        }
    }
}

pub async fn run_uninstall(args: UninstallArgs) -> i32 {
    let target = args.target.trim().to_ascii_lowercase();
    let cwd = resolve_target_dir(args.path.as_deref());
    let is_project = args.project || (target == "git-hooks" && !args.global);
    let result = match target.as_str() {
        "claude-code" | "claude" => uninstall_claude_code(&cwd, is_project),
        "cursor" => uninstall_cursor(&cwd, is_project),
        "codex" => uninstall_codex(&cwd, is_project),
        "git-hooks" | "git" => uninstall_git_hooks(&cwd),
        other => Err(format!(
            "unsupported target \"{other}\" (expected: claude-code, cursor, codex, git-hooks)"
        )),
    };
    match result {
        Ok(summary) => {
            println!("{summary}");
            0
        }
        Err(msg) => {
            eprintln!("collate uninstall {target} failed: {msg}");
            2
        }
    }
}

fn claude_plugin_installed_in_file(path: &Path) -> bool {
    let Ok(raw) = fs::read_to_string(path) else {
        return false;
    };
    let Ok(val) = serde_json::from_str::<Value>(&raw) else {
        return false;
    };
    fn matches_plugin_name(name: &str) -> bool {
        let lower = name.trim().to_ascii_lowercase();
        lower == "collate"
            || lower.starts_with("collate@")
            || lower.ends_with("/collate")
            || lower.ends_with(":collate")
    }
    fn is_active_entry(v: &Value) -> bool {
        match v {
            Value::Null => false,
            Value::Bool(b) => *b,
            Value::Array(arr) => !arr.is_empty(),
            _ => true,
        }
    }
    if let Some(plugins) = val.get("plugins").and_then(Value::as_object) {
        return plugins
            .iter()
            .any(|(k, v)| matches_plugin_name(k) && is_active_entry(v));
    }
    if let Some(obj) = val.as_object() {
        return obj
            .iter()
            .any(|(k, v)| matches_plugin_name(k) && is_active_entry(v));
    }
    false
}

fn claude_plugin_installed() -> bool {
    let Ok(home) = home_dir() else {
        return false;
    };
    let installed = home.join(".claude/plugins/installed_plugins.json");
    claude_plugin_installed_in_file(&installed)
}

pub fn integrate_claude_code(
    collate_bin: &str,
    project_dir: &Path,
    project_scope: bool,
    force: bool,
) -> Result<String, String> {
    if !force && claude_plugin_installed() {
        return Err(
            "Collate Claude Code plugin is already installed; registering settings.json hooks as well would fire duplicate hooks. Uninstall the plugin first or pass --force."
                .to_string(),
        );
    }
    let settings_path = if project_scope {
        project_dir.join(".claude/settings.json")
    } else {
        home_dir()?.join(".claude/settings.json")
    };
    let mcp_path = if project_scope {
        project_dir.join(".mcp.json")
    } else {
        home_dir()?.join(".claude.json")
    };

    let clean_bin = collate_core::util::strip_windows_verbatim(collate_bin);
    let quoted_bin = quote_shell_arg(&clean_bin);
    let mut settings = read_json_object(&settings_path)?;
    let hooks_obj = ensure_object(&mut settings, "hooks");
    upsert_claude_hook_event(
        hooks_obj,
        "PreToolUse",
        json!({
            "matcher": "Bash",
            "hooks": [{
                "type": "command",
                "command": format!("{quoted_bin} hook claude-pre-tool"),
                "timeout": 5
            }]
        }),
    );
    upsert_claude_hook_event(
        hooks_obj,
        "PostToolUse",
        json!({
            "matcher": "Edit|Write|MultiEdit|NotebookEdit|Bash",
            "hooks": [{
                "type": "command",
                "command": format!("{quoted_bin} hook claude-post-tool"),
                "timeout": 5
            }]
        }),
    );
    // 不硬编码 `--mode` / `--fail-on`，交由分层配置（CLI > Env > ~/.config/collate/config.toml > Hook 默认 fast/high）统一决定。
    upsert_claude_hook_event(
        hooks_obj,
        "Stop",
        json!({
            "hooks": [{
                "type": "command",
                "command": format!("{quoted_bin} hook claude-stop"),
                "timeout": 120
            }]
        }),
    );
    write_json_pretty(&settings_path, &Value::Object(settings))?;

    let mut mcp_root = read_json_object(&mcp_path)?;
    let servers = ensure_object(&mut mcp_root, "mcpServers");
    servers.insert(
        "collate".to_string(),
        json!({
            "command": clean_bin,
            "args": ["mcp"]
        }),
    );
    write_json_pretty(&mcp_path, &Value::Object(mcp_root))?;

    Ok(format!(
        "Integrated Collate with Claude Code ({}):\n  Hooks: {}\n  MCP:   {}",
        if project_scope { "project" } else { "global" },
        settings_path.display(),
        mcp_path.display()
    ))
}

pub fn uninstall_claude_code(project_dir: &Path, project_scope: bool) -> Result<String, String> {
    let settings_path = if project_scope {
        project_dir.join(".claude/settings.json")
    } else {
        home_dir()?.join(".claude/settings.json")
    };
    let mcp_path = if project_scope {
        project_dir.join(".mcp.json")
    } else {
        home_dir()?.join(".claude.json")
    };
    if settings_path.exists() {
        let mut settings = read_json_object(&settings_path)?;
        if let Some(hooks) = settings.get_mut("hooks").and_then(Value::as_object_mut) {
            for event in ["PreToolUse", "PostToolUse", "Stop"] {
                remove_collate_claude_hooks(hooks, event);
            }
        }
        write_json_pretty(&settings_path, &Value::Object(settings))?;
    }
    if mcp_path.exists() {
        let mut mcp_root = read_json_object(&mcp_path)?;
        if let Some(servers) = mcp_root
            .get_mut("mcpServers")
            .and_then(Value::as_object_mut)
        {
            servers.remove("collate");
        }
        write_json_pretty(&mcp_path, &Value::Object(mcp_root))?;
    }
    Ok(format!(
        "Removed Collate Claude Code integration ({}).",
        if project_scope { "project" } else { "global" }
    ))
}

pub fn integrate_cursor(
    collate_bin: &str,
    project_dir: &Path,
    project_scope: bool,
) -> Result<String, String> {
    let base_dir = if project_scope {
        project_dir.join(".cursor")
    } else {
        home_dir()?.join(".cursor")
    };
    let hooks_path = base_dir.join("hooks.json");
    let mcp_path = base_dir.join("mcp.json");

    let clean_bin = collate_core::util::strip_windows_verbatim(collate_bin);
    let quoted_bin = quote_shell_arg(&clean_bin);
    let mut hooks_root = read_json_object(&hooks_path)?;
    hooks_root.insert("version".to_string(), json!(1));
    let hooks_map = ensure_object(&mut hooks_root, "hooks");
    upsert_cursor_hook(
        hooks_map,
        "afterFileEdit",
        json!({
            "command": format!("{quoted_bin} hook cursor-post-edit"),
            "timeout": 5,
            "failClosed": false
        }),
    );
    upsert_cursor_hook(
        hooks_map,
        "afterShellExecution",
        json!({
            "command": format!("{quoted_bin} hook cursor-post-edit"),
            "timeout": 5,
            "failClosed": false
        }),
    );
    upsert_cursor_hook(
        hooks_map,
        "stop",
        json!({
            "command": format!("{quoted_bin} hook cursor-stop"),
            "timeout": 120,
            "failClosed": false
        }),
    );
    write_json_pretty(&hooks_path, &Value::Object(hooks_root))?;

    let mut mcp_root = read_json_object(&mcp_path)?;
    let servers = ensure_object(&mut mcp_root, "mcpServers");
    servers.insert(
        "collate".to_string(),
        json!({
            "command": clean_bin,
            "args": ["mcp"]
        }),
    );
    write_json_pretty(&mcp_path, &Value::Object(mcp_root))?;

    Ok(format!(
        "Integrated Collate with Cursor ({}):\n  Hooks: {}\n  MCP:   {}",
        if project_scope { "project" } else { "global" },
        hooks_path.display(),
        mcp_path.display()
    ))
}

pub fn uninstall_cursor(project_dir: &Path, project_scope: bool) -> Result<String, String> {
    let base_dir = if project_scope {
        project_dir.join(".cursor")
    } else {
        home_dir()?.join(".cursor")
    };
    let hooks_path = base_dir.join("hooks.json");
    let mcp_path = base_dir.join("mcp.json");
    if hooks_path.exists() {
        let mut hooks_root = read_json_object(&hooks_path)?;
        if let Some(hooks_map) = hooks_root.get_mut("hooks").and_then(Value::as_object_mut) {
            for event in ["afterFileEdit", "afterShellExecution", "stop"] {
                if let Some(arr) = hooks_map.get_mut(event).and_then(Value::as_array_mut) {
                    arr.retain(|item| !json_contains_collate_hook(item));
                }
            }
        }
        write_json_pretty(&hooks_path, &Value::Object(hooks_root))?;
    }
    if mcp_path.exists() {
        let mut mcp_root = read_json_object(&mcp_path)?;
        if let Some(servers) = mcp_root
            .get_mut("mcpServers")
            .and_then(Value::as_object_mut)
        {
            servers.remove("collate");
        }
        write_json_pretty(&mcp_path, &Value::Object(mcp_root))?;
    }
    Ok(format!(
        "Removed Collate Cursor integration ({}).",
        if project_scope { "project" } else { "global" }
    ))
}

pub fn integrate_codex(
    collate_bin: &str,
    project_dir: &Path,
    project_scope: bool,
) -> Result<String, String> {
    let base_dir = if project_scope {
        project_dir.join(".codex")
    } else {
        home_dir()?.join(".codex")
    };
    let config_path = base_dir.join("config.toml");
    let skill_path = base_dir.join("skills/collate-review/SKILL.md");

    let mut doc: toml_edit::DocumentMut = if config_path.exists() {
        let raw = fs::read_to_string(&config_path)
            .map_err(|e| format!("failed to read {}: {e}", config_path.display()))?;
        raw.parse::<toml_edit::DocumentMut>()
            .map_err(|e| format!("invalid TOML in {}: {e}", config_path.display()))?
    } else {
        toml_edit::DocumentMut::new()
    };

    if !doc.contains_key("mcp_servers") {
        let mut t = toml_edit::Table::new();
        t.set_implicit(true);
        doc["mcp_servers"] = toml_edit::Item::Table(t);
    }
    let mcp_servers = doc["mcp_servers"]
        .as_table_like_mut()
        .ok_or_else(|| "mcp_servers in config.toml is not a table".to_string())?;
    let clean_bin = collate_core::util::strip_windows_verbatim(collate_bin);
    let mut collate_entry = toml_edit::Table::new();
    collate_entry["command"] = toml_edit::value(clean_bin);
    let mut args_arr = toml_edit::Array::new();
    args_arr.push("mcp");
    collate_entry["args"] = toml_edit::value(args_arr);
    collate_entry["tool_timeout_sec"] = toml_edit::value(CODEX_TOOL_TIMEOUT_SEC);
    mcp_servers.insert("collate", toml_edit::Item::Table(collate_entry));

    atomic_write_text(&config_path, &doc.to_string())?;
    atomic_write_text(&skill_path, UNIVERSAL_REVIEW_SKILL_MD)?;

    Ok(format!(
        "Integrated Collate with Codex CLI ({}):\n  MCP config: {} (tool_timeout_sec = {CODEX_TOOL_TIMEOUT_SEC})\n  Skill:      {}",
        if project_scope { "project" } else { "global" },
        config_path.display(),
        skill_path.display()
    ))
}

pub fn uninstall_codex(project_dir: &Path, project_scope: bool) -> Result<String, String> {
    let base_dir = if project_scope {
        project_dir.join(".codex")
    } else {
        home_dir()?.join(".codex")
    };
    let config_path = base_dir.join("config.toml");
    let skill_dir = base_dir.join("skills/collate-review");
    if config_path.exists() {
        let raw = fs::read_to_string(&config_path).map_err(|e| e.to_string())?;
        if let Ok(mut doc) = raw.parse::<toml_edit::DocumentMut>() {
            if let Some(servers) = doc
                .get_mut("mcp_servers")
                .and_then(toml_edit::Item::as_table_like_mut)
            {
                servers.remove("collate");
            }
            atomic_write_text(&config_path, &doc.to_string())?;
        }
    }
    if skill_dir.exists() {
        let _ = fs::remove_dir_all(&skill_dir);
    }
    Ok(format!(
        "Removed Collate Codex integration ({}).",
        if project_scope { "project" } else { "global" }
    ))
}

fn probe_git_repo_with_fallback(repo_dir: &Path) -> Result<FastGitRepoInfo, String> {
    if let Ok(info) = probe_git_repo_fast(repo_dir) {
        return Ok(info);
    }
    if let Ok(rt) = CliRuntime::open()
        && let Ok(info) = rt.probe_git_repo(repo_dir)
    {
        return Ok(info);
    }
    probe_git_repo_fast(repo_dir).map_err(|e| e.message)
}

pub fn integrate_git_hooks(
    collate_bin: &str,
    repo_dir: &Path,
    hook_kind: &str,
    warn_only: bool,
    force: bool,
) -> Result<String, String> {
    let info = probe_git_repo_with_fallback(repo_dir)?;
    let hooks_dir_str = info
        .git
        .text(&info.repo_root, &["rev-parse", "--git-path", "hooks"])
        .map_err(|e| e.message)?;
    let hooks_dir = {
        let p = PathBuf::from(&hooks_dir_str);
        if p.is_absolute() {
            p
        } else {
            info.repo_root.join(p)
        }
    };
    fs::create_dir_all(&hooks_dir).map_err(|e| e.to_string())?;

    // Git hooks 以 `#!/bin/sh` 执行（Windows 下由 Git Bash / POSIX sh 解析），使用 POSIX 单引号避免反斜杠被转义。
    let clean_bin = collate_core::util::strip_windows_verbatim(collate_bin);
    let quoted = quote_posix_shell_arg(&clean_bin);
    let targets: Vec<&str> = match hook_kind.trim().to_ascii_lowercase().as_str() {
        "pre-commit" => vec!["pre-commit"],
        "post-commit" => vec!["post-commit"],
        "both" => vec!["pre-commit", "post-commit"],
        other => {
            return Err(format!(
                "invalid --git-hook \"{other}\" (expected: pre-commit, post-commit, both)"
            ));
        }
    };

    let mut report = Vec::new();
    let mut installed_count = 0usize;
    for hook in targets {
        let hook_path = hooks_dir.join(hook);
        let cmd = if hook == "pre-commit" {
            if warn_only {
                format!("{quoted} hook git-pre-commit --warn-only")
            } else {
                format!("{quoted} hook git-pre-commit")
            }
        } else {
            format!("{quoted} hook git-post-commit")
        };
        let script = format!("#!/bin/sh\n{GIT_HOOK_MANAGED_MARKER}\nexec {cmd}\n");
        if hook_path.exists() && !force {
            let existing = fs::read_to_string(&hook_path).unwrap_or_default();
            if !existing.contains(GIT_HOOK_MANAGED_MARKER) {
                report.push(format!(
                    "Existing non-Collate hook detected at {} (e.g. Husky/Lefthook/custom); not overwritten.\n  Add this line to integrate:\n    {cmd}",
                    hook_path.display()
                ));
                continue;
            }
        }
        atomic_write_text(&hook_path, &script)?;
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            let _ = fs::set_permissions(&hook_path, fs::Permissions::from_mode(0o755));
        }
        installed_count += 1;
        report.push(format!("Installed {hook} hook at {}", hook_path.display()));
    }
    if installed_count == 0 {
        return Err(report.join("\n"));
    }
    Ok(report.join("\n"))
}

pub fn uninstall_git_hooks(repo_dir: &Path) -> Result<String, String> {
    let info = probe_git_repo_with_fallback(repo_dir)?;
    let hooks_dir_str = info
        .git
        .text(&info.repo_root, &["rev-parse", "--git-path", "hooks"])
        .map_err(|e| e.message)?;
    let hooks_dir = {
        let p = PathBuf::from(&hooks_dir_str);
        if p.is_absolute() {
            p
        } else {
            info.repo_root.join(p)
        }
    };
    let mut removed = Vec::new();
    for hook in ["pre-commit", "post-commit"] {
        let hook_path = hooks_dir.join(hook);
        if hook_path.exists()
            && let Ok(content) = fs::read_to_string(&hook_path)
            && content.contains(GIT_HOOK_MANAGED_MARKER)
        {
            let _ = fs::remove_file(&hook_path);
            removed.push(hook);
        }
    }
    if removed.is_empty() {
        Ok("No Collate-managed Git hooks found.".to_string())
    } else {
        Ok(format!("Removed Collate Git hooks: {}", removed.join(", ")))
    }
}

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct DoctorCheck {
    pub id: &'static str,
    pub status: &'static str, // "ok" | "warn" | "fail" | "skip"
    pub summary: String,
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub details: Vec<String>,
}

/// 8 项环境、权限、凭据与宿主集成自检（对齐 RFC §5.5）。
pub async fn run_doctor(args: DoctorArgs) -> i32 {
    let mut checks = Vec::with_capacity(8);
    let cwd = resolve_target_dir(args.path.as_deref());

    // 1. Binary & Version
    let bin_path = resolve_collate_abs_path().unwrap_or_else(|_| "unknown".into());
    checks.push(DoctorCheck {
        id: "binary_version",
        status: "ok",
        summary: format!("collate v{} ({bin_path})", env!("CARGO_PKG_VERSION")),
        details: Vec::new(),
    });

    // 2. Host PATH Reachability（模拟 macOS GUI 最小 PATH 校验全部已配置宿主 Hook 与 MCP 路径可达性）
    let (path_status, path_details) = match home_dir() {
        Ok(home) => audit_host_path_reachability(&home, &cwd),
        Err(_) => ("ok", Vec::new()),
    };
    checks.push(DoctorCheck {
        id: "host_path_reachability",
        status: path_status,
        summary: if path_details.is_empty() {
            "All configured host hook/MCP paths are reachable under minimal GUI PATH".into()
        } else {
            format!("{} path reachability issue(s) found", path_details.len())
        },
        details: path_details,
    });

    // 3. Data Directory
    let data_root = resolve_data_root();
    match &data_root {
        Ok(root) => {
            // 仅 unix 分支会改写这两个变量，Windows 上必须屏蔽 unused_mut。
            #[allow(unused_mut)]
            let mut details = Vec::new();
            #[allow(unused_mut)]
            let mut status = "ok";
            #[cfg(unix)]
            if root.exists()
                && let Ok(meta) = fs::metadata(root)
            {
                use std::os::unix::fs::PermissionsExt;
                let mode = meta.permissions().mode() & 0o777;
                if mode & 0o077 != 0 {
                    status = "warn";
                    details.push(format!(
                        "Data directory permissions are {mode:o}; recommended 0700"
                    ));
                }
            }
            checks.push(DoctorCheck {
                id: "data_directory",
                status,
                summary: format!("{} (exists={})", root.display(), root.exists()),
                details,
            });
        }
        Err(e) => {
            checks.push(DoctorCheck {
                id: "data_directory",
                status: "fail",
                summary: e.message.clone(),
                details: Vec::new(),
            });
        }
    }

    // 4. Database & Schema
    let runtime = CliRuntime::open().ok();
    if let Some(ref rt) = runtime {
        let hello = rt
            .core
            .call("core.hello", json!({ "protocolMajor": 1 }))
            .await;
        match hello {
            Ok(info) => {
                let db_ver = info["dbSchemaVersion"].as_i64().unwrap_or(-1);
                let ok = db_ver == SCHEMA_VERSION;
                checks.push(DoctorCheck {
                    id: "database_schema",
                    status: if ok { "ok" } else { "fail" },
                    summary: format!(
                        "SQLite WAL ready (schema v{db_ver}, expected v{SCHEMA_VERSION})"
                    ),
                    details: Vec::new(),
                });
            }
            Err(e) => {
                checks.push(DoctorCheck {
                    id: "database_schema",
                    status: "fail",
                    summary: format!("[{}] {}", e.code, e.message),
                    details: Vec::new(),
                });
            }
        }
    } else {
        checks.push(DoctorCheck {
            id: "database_schema",
            status: "fail",
            summary: "Failed to open Collate SQLite store (possible schema version mismatch)"
                .into(),
            details: Vec::new(),
        });
    }

    // 5. Git Environment（优先尊重桌面端写入 SQLite 的自定义 gitPath）
    let located_git = match &runtime {
        Some(rt) => rt.locate_git(),
        None => Git::locate(None),
    };
    match located_git {
        Ok(git) => checks.push(DoctorCheck {
            id: "git_environment",
            status: "ok",
            summary: format!("{} ({})", git.version, git.executable.display()),
            details: Vec::new(),
        }),
        Err(e) => checks.push(DoctorCheck {
            id: "git_environment",
            status: "fail",
            summary: e.message,
            details: Vec::new(),
        }),
    }

    // 6. Profiles, Credentials & .collate.toml safety audit
    let mut ping_target: Option<(ProfileConfig, String)> = None;
    if let Some(ref rt) = runtime {
        let mut details = Vec::new();
        let mut status = "ok";
        let repo_cfg = rt
            .probe_git_repo(&cwd)
            .ok()
            .map(|i| load_repo_config(&i.repo_root))
            .unwrap_or_default();
        if !repo_cfg.ignored_privileged_keys.is_empty() {
            status = "warn";
            details.push(format!(
                "Ignored privileged keys in repository .collate.toml (security isolation): {}",
                repo_cfg.ignored_privileged_keys.join(", ")
            ));
        }
        let user_cfg = load_user_config();
        let eff = resolve_effective_config(false, false, &Default::default(), &user_cfg, &repo_cfg);
        match rt
            .executor
            .resolve_profile_and_model(None, eff.profile.as_deref(), eff.model.as_deref())
            .await
        {
            Ok((pid, model)) => {
                match rt.credentials.resolve_key(&pid, None).await {
                    Ok(key) => {
                        if let Ok(list) = rt.core.call("profiles.list", json!({})).await
                            && let Some(p) = list.as_array().and_then(|a| {
                                a.iter().find(|item| item["id"].as_str() == Some(&pid))
                            })
                            && let Ok(mut cfg) =
                                serde_json::from_value::<ProfileConfig>(p["config"].clone())
                        {
                            cfg.apply_model_settings(Some(&model));
                            ping_target = Some((cfg, key));
                        }
                        checks.push(DoctorCheck {
                            id: "profiles_credentials",
                            status,
                            summary: format!("Default profile ready (profile={pid}, model={model}, credentials OK)"),
                            details,
                        });
                    }
                    Err(e) => {
                        details.push(format!(
                            "Credential resolution failed: [{}] {}",
                            e.code, e.message
                        ));
                        checks.push(DoctorCheck {
                            id: "profiles_credentials",
                            status: "fail",
                            summary: format!("Profile {pid} ({model}) credentials unavailable"),
                            details,
                        });
                    }
                }
            }
            Err(e) => {
                checks.push(DoctorCheck {
                    id: "profiles_credentials",
                    status: "warn",
                    summary: format!("No configured review profile: {}", e.message),
                    details,
                });
            }
        }
    } else {
        checks.push(DoctorCheck {
            id: "profiles_credentials",
            status: "skip",
            summary: "Skipped because database store failed to open".into(),
            details: Vec::new(),
        });
    }

    // 7. Trust & Host Integrations (duplicate hook audit)
    {
        let mut details = Vec::new();
        let mut status = "ok";
        let mut trust_summary = "Not inside a Git repository".to_string();
        if let Some(rt) = &runtime
            && let Ok(info) = rt.probe_git_repo(&cwd)
        {
            let trusted = is_repo_trusted(rt, &info.common_dir_identity).await;
            trust_summary = if trusted {
                format!("Current repo trusted: {}", info.display_root)
            } else {
                status = "warn";
                details.push("Run `collate trust` to allow automatic global Agent Hook reviews in this repo.".into());
                format!("Current repo NOT trusted: {}", info.display_root)
            };
        }
        // 审计 Claude Code 全局插件 + settings.json 重复 Hook 冲突。
        if let Ok(home) = home_dir() {
            let plugin = claude_plugin_installed();
            let global_settings = home.join(".claude/settings.json");
            let proj_settings = cwd.join(".claude/settings.json");
            let has_global_hook = file_has_collate_hook(&global_settings);
            let has_proj_hook = file_has_collate_hook(&proj_settings);
            let count =
                usize::from(plugin) + usize::from(has_global_hook) + usize::from(has_proj_hook);
            if count > 1 {
                status = "warn";
                details.push(format!(
                    "Duplicate Claude Code hooks detected (plugin={plugin}, global_settings={has_global_hook}, project_settings={has_proj_hook}); remove duplicates with `collate uninstall claude-code`."
                ));
            }
        }
        checks.push(DoctorCheck {
            id: "trust_and_integrations",
            status,
            summary: trust_summary,
            details,
        });
    }

    // 8. Model Connectivity (only with --ping)
    if args.ping {
        if let Some((cfg, key)) = ping_target {
            let cancel = tokio_util::sync::CancellationToken::new();
            let msgs = vec![collate_engine::provider::ChatMessage::user(
                "Reply with OK.",
            )];
            match complete(
                &cfg,
                &key,
                &msgs,
                &[],
                &cancel,
                |_| {},
                collate_engine::provider::CompleteOptions {
                    total_timeout_ms: Some(15_000),
                    rate_limit_max_retries: Some(0),
                    ..Default::default()
                },
            )
            .await
            {
                Ok(_) => checks.push(DoctorCheck {
                    id: "model_connectivity",
                    status: "ok",
                    summary: format!("Model connectivity OK ({})", cfg.model),
                    details: Vec::new(),
                }),
                Err(e) => checks.push(DoctorCheck {
                    id: "model_connectivity",
                    status: "fail",
                    summary: format!("Connectivity failed: [{}] {}", e.code, e.message),
                    details: Vec::new(),
                }),
            }
        } else {
            checks.push(DoctorCheck {
                id: "model_connectivity",
                status: "fail",
                summary: "No valid profile/credentials available for --ping".into(),
                details: Vec::new(),
            });
        }
    } else {
        checks.push(DoctorCheck {
            id: "model_connectivity",
            status: "skip",
            summary: "Skipped (pass --ping to test live model connectivity)".into(),
            details: Vec::new(),
        });
    }

    let has_fail = checks.iter().any(|c| c.status == "fail");
    if args.json {
        println!(
            "{}",
            serde_json::to_string_pretty(&json!({
                "ok": !has_fail,
                "checks": checks,
            }))
            .unwrap_or_else(|_| "{}".into())
        );
    } else {
        for c in &checks {
            let tag = match c.status {
                "ok" => "[OK]  ",
                "warn" => "[WARN]",
                "fail" => "[FAIL]",
                _ => "[SKIP]",
            };
            println!("{tag} {}: {}", c.id, c.summary);
            for d in &c.details {
                println!("       - {d}");
            }
        }
    }
    if has_fail { 1 } else { 0 }
}

fn read_json_object(path: &Path) -> Result<Map<String, Value>, String> {
    if !path.exists() {
        return Ok(Map::new());
    }
    let raw =
        fs::read_to_string(path).map_err(|e| format!("failed to read {}: {e}", path.display()))?;
    if raw.trim().is_empty() {
        return Ok(Map::new());
    }
    let val: Value = serde_json::from_str(&raw)
        .map_err(|e| format!("invalid JSON in {}: {e}", path.display()))?;
    val.as_object()
        .cloned()
        .ok_or_else(|| format!("expected top-level JSON object in {}", path.display()))
}

fn atomic_write_text(path: &Path, content: &str) -> Result<(), String> {
    let parent = path.parent().unwrap_or_else(|| Path::new("."));
    fs::create_dir_all(parent)
        .map_err(|e| format!("failed to create {}: {e}", parent.display()))?;
    let file_name = path
        .file_name()
        .and_then(|n| n.to_str())
        .unwrap_or("config");
    let tmp_path = parent.join(format!(
        ".{file_name}.collate-tmp-{}-{}",
        std::process::id(),
        Uuid::new_v4()
    ));

    let write_res = (|| -> std::io::Result<()> {
        let mut f = fs::File::create(&tmp_path)?;
        f.write_all(content.as_bytes())?;
        f.sync_all()?;
        Ok(())
    })();
    if let Err(e) = write_res {
        let _ = fs::remove_file(&tmp_path);
        return Err(format!("failed to write {}: {e}", path.display()));
    }

    #[cfg(unix)]
    if let Ok(meta) = fs::metadata(path) {
        let _ = fs::set_permissions(&tmp_path, meta.permissions());
    }

    if let Err(e) = fs::rename(&tmp_path, path) {
        let _ = fs::remove_file(&tmp_path);
        return Err(format!("failed to replace {}: {e}", path.display()));
    }
    Ok(())
}

fn write_json_pretty(path: &Path, val: &Value) -> Result<(), String> {
    let text = serde_json::to_string_pretty(val).map_err(|e| e.to_string())?;
    atomic_write_text(path, &format!("{text}\n"))
}

fn ensure_object<'a>(map: &'a mut Map<String, Value>, key: &str) -> &'a mut Map<String, Value> {
    let entry = map
        .entry(key.to_string())
        .or_insert_with(|| Value::Object(Map::new()));
    if !entry.is_object() {
        *entry = Value::Object(Map::new());
    }
    entry.as_object_mut().expect("object")
}

fn json_contains_collate_hook(val: &Value) -> bool {
    serde_json::to_string(val)
        .map(|s| text_contains_collate_hook(&s))
        .unwrap_or(false)
}

fn upsert_claude_hook_event(hooks: &mut Map<String, Value>, event: &str, entry: Value) {
    let arr = hooks
        .entry(event.to_string())
        .or_insert_with(|| Value::Array(Vec::new()));
    if !arr.is_array() {
        *arr = Value::Array(Vec::new());
    }
    let list = arr.as_array_mut().expect("array");
    list.retain(|item| !json_contains_collate_hook(item));
    list.push(entry);
}

fn remove_collate_claude_hooks(hooks: &mut Map<String, Value>, event: &str) {
    if let Some(arr) = hooks.get_mut(event).and_then(Value::as_array_mut) {
        arr.retain(|item| !json_contains_collate_hook(item));
    }
}

fn upsert_cursor_hook(hooks: &mut Map<String, Value>, event: &str, entry: Value) {
    let arr = hooks
        .entry(event.to_string())
        .or_insert_with(|| Value::Array(Vec::new()));
    if !arr.is_array() {
        *arr = Value::Array(Vec::new());
    }
    let list = arr.as_array_mut().expect("array");
    list.retain(|item| !json_contains_collate_hook(item));
    list.push(entry);
}

fn file_has_collate_hook(path: &Path) -> bool {
    fs::read_to_string(path)
        .map(|s| text_contains_collate_hook(&s))
        .unwrap_or(false)
}

fn audit_host_path_reachability(home: &Path, cwd: &Path) -> (&'static str, Vec<String>) {
    let mut path_details = Vec::new();
    let mut path_status = "ok";

    let mut check_executable = |cfg_file: &Path, executable: &str| {
        if executable.is_empty() {
            return;
        }
        if !Path::new(executable).is_absolute() && !is_reachable_in_minimal_gui_path(executable) {
            if path_status == "ok" {
                path_status = "warn";
            }
            path_details.push(format!(
                "{}: relative command \"{executable}\" may fail in macOS GUI hosts (Cursor); re-run `collate integrate` to write absolute paths",
                cfg_file.display()
            ));
        } else if Path::new(executable).is_absolute() && !Path::new(executable).is_file() {
            path_status = "fail";
            path_details.push(format!(
                "{}: configured binary does not exist: {executable}",
                cfg_file.display()
            ));
        }
    };

    let json_files = [
        home.join(".claude/settings.json"),
        cwd.join(".claude/settings.json"),
        home.join(".claude.json"),
        cwd.join(".mcp.json"),
        home.join(".cursor/hooks.json"),
        cwd.join(".cursor/hooks.json"),
        home.join(".cursor/mcp.json"),
        cwd.join(".cursor/mcp.json"),
    ];
    for cfg_file in json_files {
        if let Ok(raw) = fs::read_to_string(&cfg_file)
            && let Ok(val) = serde_json::from_str::<Value>(&raw)
        {
            for exec_path in extract_host_config_executables(&val) {
                check_executable(&cfg_file, &exec_path);
            }
        }
    }

    let toml_files = [
        home.join(".codex/config.toml"),
        cwd.join(".codex/config.toml"),
    ];
    for cfg_file in toml_files {
        if let Ok(raw) = fs::read_to_string(&cfg_file)
            && let Ok(doc) = raw.parse::<toml_edit::DocumentMut>()
            && let Some(cmd) = doc
                .get("mcp_servers")
                .and_then(toml_edit::Item::as_table_like)
                .and_then(|servers| servers.get("collate"))
                .and_then(toml_edit::Item::as_table_like)
                .and_then(|entry| entry.get("command"))
                .and_then(toml_edit::Item::as_str)
        {
            check_executable(&cfg_file, cmd.trim());
        }
    }

    (path_status, path_details)
}

/// 提取 JSON 宿主配置中与 Collate 相关的可执行文件路径：
/// - `mcpServers.collate.command` 为非 shell 直接执行的完整路径（允许含空格，不按空白拆分）；
/// - `hooks` 树中的 `command` 为 shell 命令行，提取首 token。
fn extract_host_config_executables(val: &Value) -> Vec<String> {
    let mut out = Vec::new();
    if let Some(cmd) = val
        .get("mcpServers")
        .and_then(Value::as_object)
        .and_then(|m| m.get("collate"))
        .and_then(Value::as_object)
        .and_then(|c| c.get("command"))
        .and_then(Value::as_str)
    {
        let trimmed = cmd.trim();
        if !trimmed.is_empty() {
            out.push(trimmed.to_string());
        }
    }
    if let Some(hooks) = val.get("hooks") {
        for cmd in extract_collate_commands(hooks) {
            let first = extract_command_executable(&cmd);
            if !first.is_empty() {
                out.push(first);
            }
        }
    }
    out
}

fn is_collate_hook_command(cmd: &str) -> bool {
    if text_contains_collate_hook(cmd) {
        return true;
    }
    let first = extract_command_executable(cmd);
    let exe_name = first
        .rsplit(['/', '\\'])
        .next()
        .unwrap_or(&first)
        .to_ascii_lowercase();
    matches!(exe_name.as_str(), "collate" | "collate.exe" | "collate.cmd")
}

fn extract_collate_commands(val: &Value) -> Vec<String> {
    let mut cmds = Vec::new();
    fn walk(v: &Value, out: &mut Vec<String>) {
        match v {
            Value::Object(map) => {
                if let Some(cmd) = map.get("command").and_then(Value::as_str)
                    && is_collate_hook_command(cmd)
                {
                    out.push(cmd.to_string());
                }
                for child in map.values() {
                    walk(child, out);
                }
            }
            Value::Array(arr) => {
                for child in arr {
                    walk(child, out);
                }
            }
            _ => {}
        }
    }
    walk(val, &mut cmds);
    cmds
}

fn extract_command_executable(cmd: &str) -> String {
    let trimmed = cmd.trim();
    if let Some(rest) = trimmed.strip_prefix('\'') {
        // 解析 POSIX 单引号（含 '\'' 转义）直到未转义的闭合单引号。
        let mut out = String::new();
        let mut chars = rest.chars().peekable();
        while let Some(c) = chars.next() {
            if c == '\'' {
                if chars.peek() == Some(&'\\') {
                    let mut look = chars.clone();
                    if look.next() == Some('\\')
                        && look.next() == Some('\'')
                        && look.next() == Some('\'')
                    {
                        chars.next();
                        chars.next();
                        chars.next();
                        out.push('\'');
                        continue;
                    }
                }
                return out;
            }
            out.push(c);
        }
        return out;
    }
    if let Some(rest) = trimmed.strip_prefix('"')
        && let Some(end) = rest.find('"')
    {
        return rest[..end].to_string();
    }
    trimmed.split_whitespace().next().unwrap_or("").to_string()
}

fn is_reachable_in_minimal_gui_path(bin: &str) -> bool {
    if bin.is_empty() {
        return false;
    }
    #[cfg(unix)]
    let minimal_dirs = ["/usr/bin", "/bin", "/usr/sbin", "/sbin"];
    #[cfg(windows)]
    let minimal_dirs: [&str; 0] = [];
    minimal_dirs
        .iter()
        .any(|dir| Path::new(dir).join(bin).is_file())
}

const UNIVERSAL_REVIEW_SKILL_MD: &str = include_str!("../../skills/collate-review/SKILL.md");

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn integrates_and_uninstalls_claude_cursor_and_codex_losslessly() {
        let dir = tempfile::tempdir().unwrap();
        let proj = dir.path();
        let fake_bin = "/Applications/Collate.app/Contents/MacOS/collate";

        // 预先写入用户自定义 Hook，验证无损合并与无残留卸载。
        fs::create_dir_all(proj.join(".claude")).unwrap();
        fs::write(
            proj.join(".claude/settings.json"),
            r#"{"hooks":{"Stop":[{"hooks":[{"type":"command","command":"echo custom"}]}]}}"#,
        )
        .unwrap();

        integrate_claude_code(fake_bin, proj, true, true).unwrap();
        let settings: Value =
            serde_json::from_str(&fs::read_to_string(proj.join(".claude/settings.json")).unwrap())
                .unwrap();
        assert_eq!(settings["hooks"]["Stop"].as_array().unwrap().len(), 2);
        let mcp: Value =
            serde_json::from_str(&fs::read_to_string(proj.join(".mcp.json")).unwrap()).unwrap();
        assert_eq!(mcp["mcpServers"]["collate"]["command"], fake_bin);

        uninstall_claude_code(proj, true).unwrap();
        let after_settings: Value =
            serde_json::from_str(&fs::read_to_string(proj.join(".claude/settings.json")).unwrap())
                .unwrap();
        assert_eq!(after_settings["hooks"]["Stop"].as_array().unwrap().len(), 1);

        // Cursor project integration & uninstall.
        integrate_cursor(fake_bin, proj, true).unwrap();
        let cursor_hooks: Value =
            serde_json::from_str(&fs::read_to_string(proj.join(".cursor/hooks.json")).unwrap())
                .unwrap();
        assert_eq!(cursor_hooks["version"], 1);
        assert_eq!(cursor_hooks["hooks"]["stop"][0]["failClosed"], false);
        uninstall_cursor(proj, true).unwrap();
        let cursor_after: Value =
            serde_json::from_str(&fs::read_to_string(proj.join(".cursor/hooks.json")).unwrap())
                .unwrap();
        assert!(cursor_after["hooks"]["stop"].as_array().unwrap().is_empty());

        // Codex integration sets tool_timeout_sec = 300 and installs SKILL.md.
        integrate_codex(fake_bin, proj, true).unwrap();
        let codex_toml: toml::Table = fs::read_to_string(proj.join(".codex/config.toml"))
            .unwrap()
            .parse()
            .unwrap();
        assert_eq!(
            codex_toml["mcp_servers"]["collate"]["tool_timeout_sec"].as_integer(),
            Some(300)
        );
        assert_eq!(
            fs::read_to_string(proj.join(".codex/skills/collate-review/SKILL.md")).unwrap(),
            UNIVERSAL_REVIEW_SKILL_MD
        );
        uninstall_codex(proj, true).unwrap();
        assert!(!proj.join(".codex/skills/collate-review").exists());
    }

    #[test]
    fn windows_exe_and_quoted_paths_deduplicate_and_uninstall_cleanly() {
        let dir = tempfile::tempdir().unwrap();
        let proj = dir.path();

        for bin in [
            r"C:\Program Files\Collate\collate.exe",
            "/Applications/My Collate $HOME/collate",
        ] {
            // 连续安装两次不得叠加重复条目，且 Stop 命令不得硬编码 --fail-on 盖掉用户配置。
            integrate_claude_code(bin, proj, true, true).unwrap();
            integrate_claude_code(bin, proj, true, true).unwrap();
            let settings: Value = serde_json::from_str(
                &fs::read_to_string(proj.join(".claude/settings.json")).unwrap(),
            )
            .unwrap();
            assert_eq!(settings["hooks"]["PreToolUse"].as_array().unwrap().len(), 1);
            assert_eq!(
                settings["hooks"]["PostToolUse"].as_array().unwrap().len(),
                1
            );
            assert_eq!(settings["hooks"]["Stop"].as_array().unwrap().len(), 1);
            let stop_cmd = settings["hooks"]["Stop"][0]["hooks"][0]["command"]
                .as_str()
                .unwrap();
            assert!(!stop_cmd.contains("--fail-on"));
            assert!(file_has_collate_hook(&proj.join(".claude/settings.json")));

            uninstall_claude_code(proj, true).unwrap();
            let after_claude: Value = serde_json::from_str(
                &fs::read_to_string(proj.join(".claude/settings.json")).unwrap(),
            )
            .unwrap();
            assert!(
                after_claude["hooks"]["PreToolUse"]
                    .as_array()
                    .unwrap()
                    .is_empty()
            );
            assert!(
                after_claude["hooks"]["PostToolUse"]
                    .as_array()
                    .unwrap()
                    .is_empty()
            );
            assert!(after_claude["hooks"]["Stop"].as_array().unwrap().is_empty());

            // Cursor 同理：重复安装不叠加、卸载无残留。
            integrate_cursor(bin, proj, true).unwrap();
            integrate_cursor(bin, proj, true).unwrap();
            let cursor_hooks: Value =
                serde_json::from_str(&fs::read_to_string(proj.join(".cursor/hooks.json")).unwrap())
                    .unwrap();
            assert_eq!(cursor_hooks["hooks"]["stop"].as_array().unwrap().len(), 1);
            assert!(
                !cursor_hooks["hooks"]["stop"][0]["command"]
                    .as_str()
                    .unwrap()
                    .contains("--fail-on")
            );
            uninstall_cursor(proj, true).unwrap();
            let cursor_after: Value =
                serde_json::from_str(&fs::read_to_string(proj.join(".cursor/hooks.json")).unwrap())
                    .unwrap();
            assert!(cursor_after["hooks"]["stop"].as_array().unwrap().is_empty());
            assert!(
                cursor_after["hooks"]["afterFileEdit"]
                    .as_array()
                    .unwrap()
                    .is_empty()
            );
            assert!(
                cursor_after["hooks"]["afterShellExecution"]
                    .as_array()
                    .unwrap()
                    .is_empty()
            );
        }

        // Unix 单引号转义与命令解析往返校验。
        #[cfg(not(windows))]
        {
            let tricky = "/tmp/a'b $HOME;rm/collate";
            let quoted = quote_shell_arg(tricky);
            assert!(quoted.starts_with('\''));
            let full_cmd = format!("{quoted} hook claude-stop");
            assert_eq!(extract_command_executable(&full_cmd), tricky);
        }
    }

    #[tokio::test]
    async fn project_integrate_only_trusts_repository_after_success() {
        let dir = tempfile::tempdir().unwrap();
        let data_dir = dir.path().join("data");
        let repo = dir.path().join("repo");
        fs::create_dir_all(&repo).unwrap();
        assert!(
            std::process::Command::new("git")
                .current_dir(&repo)
                .args(["init", "-q"])
                .status()
                .unwrap()
                .success()
        );
        let info = probe_git_repo_fast(&repo).unwrap();

        // 1. 传入无效 target 报错退出：绝不能提前把仓库写入 trusted_repositories！
        let rc_bad_target = run_integrate_with_data_root(
            IntegrateArgs {
                target: "invalid-host".to_string(),
                project: true,
                global: false,
                git_hook: "pre-commit".to_string(),
                warn_only: false,
                force: false,
                path: Some(repo.clone()),
            },
            Some(data_dir.clone()),
        )
        .await;
        assert_eq!(rc_bad_target, 2);

        // 2. 存在非 Collate pre-commit 且未传 --force 报错退出：同样不得写入信任白名单！
        let hook_path = info.git_dir.join("hooks").join("pre-commit");
        fs::create_dir_all(hook_path.parent().unwrap()).unwrap();
        fs::write(&hook_path, "#!/bin/sh\necho custom\n").unwrap();
        let rc_conflict = run_integrate_with_data_root(
            IntegrateArgs {
                target: "git-hooks".to_string(),
                project: true,
                global: false,
                git_hook: "pre-commit".to_string(),
                warn_only: false,
                force: false,
                path: Some(repo.clone()),
            },
            Some(data_dir.clone()),
        )
        .await;
        assert_eq!(rc_conflict, 2);

        let rt = CliRuntime::open_at(data_dir.clone()).unwrap();
        assert!(
            !crate::cmd_trust::is_repo_trusted(&rt, &info.common_dir_identity).await,
            "failed project integrate must never trust repository"
        );
        drop(rt);

        // 3. 真正成功接入项目级 Cursor 后，仓库才被写入信任白名单。
        let rc_ok = run_integrate_with_data_root(
            IntegrateArgs {
                target: "cursor".to_string(),
                project: true,
                global: false,
                git_hook: "pre-commit".to_string(),
                warn_only: false,
                force: false,
                path: Some(repo.clone()),
            },
            Some(data_dir.clone()),
        )
        .await;
        assert_eq!(rc_ok, 0);
        let rt2 = CliRuntime::open_at(data_dir).unwrap();
        assert!(
            crate::cmd_trust::is_repo_trusted(&rt2, &info.common_dir_identity).await,
            "successful project integrate should trust repository"
        );
    }

    #[test]
    fn claude_plugin_detection_uses_structured_json_keys() {
        let dir = tempfile::tempdir().unwrap();
        let file = dir.path().join("installed_plugins.json");

        // 其他插件的安装路径或描述包含 "collate" 时绝不能误报冲突！
        fs::write(
            &file,
            r#"{"version":2,"plugins":{"unrelated@marketplace":[{"installPath":"/Users/dev/work/collate/plugin","description":"helper for collate repo"}],"collate@official":[]}}"#,
        )
        .unwrap();
        assert!(!claude_plugin_installed_in_file(&file));

        // 真正安装了 Collate 插件时必须命中。
        for payload in [
            r#"{"version":2,"plugins":{"collate@official":[{"scope":"user"}]}}"#,
            r#"{"plugins":{"my-org/collate":{"version":"1.4.0"}}}"#,
            r#"{"collate":{"enabled":true}}"#,
        ] {
            fs::write(&file, payload).unwrap();
            assert!(
                claude_plugin_installed_in_file(&file),
                "expected match for payload: {payload}"
            );
        }
    }

    #[test]
    fn windows_verbatim_binary_path_is_stripped_across_all_host_configs() {
        let dir = tempfile::tempdir().unwrap();
        let repo = dir.path().join("repo");
        fs::create_dir_all(&repo).unwrap();
        assert!(
            std::process::Command::new("git")
                .current_dir(&repo)
                .args(["init", "-q"])
                .status()
                .unwrap()
                .success()
        );

        let verbatim_bin = r"\\?\C:\Users\Alice Smith\Collate\collate.exe";
        let clean_bin = r"C:\Users\Alice Smith\Collate\collate.exe";

        integrate_claude_code(verbatim_bin, &repo, true, true).unwrap();
        let claude_settings = fs::read_to_string(repo.join(".claude/settings.json")).unwrap();
        let claude_mcp: Value =
            serde_json::from_str(&fs::read_to_string(repo.join(".mcp.json")).unwrap()).unwrap();
        assert!(!claude_settings.contains(r"\\?\"));
        assert_eq!(claude_mcp["mcpServers"]["collate"]["command"], clean_bin);

        integrate_cursor(verbatim_bin, &repo, true).unwrap();
        let cursor_hooks = fs::read_to_string(repo.join(".cursor/hooks.json")).unwrap();
        let cursor_mcp: Value =
            serde_json::from_str(&fs::read_to_string(repo.join(".cursor/mcp.json")).unwrap())
                .unwrap();
        assert!(!cursor_hooks.contains(r"\\?\"));
        assert_eq!(cursor_mcp["mcpServers"]["collate"]["command"], clean_bin);

        integrate_codex(verbatim_bin, &repo, true).unwrap();
        let codex_toml: toml::Table = fs::read_to_string(repo.join(".codex/config.toml"))
            .unwrap()
            .parse()
            .unwrap();
        assert_eq!(
            codex_toml["mcp_servers"]["collate"]["command"].as_str(),
            Some(clean_bin)
        );

        integrate_git_hooks(verbatim_bin, &repo, "pre-commit", false, true).unwrap();
        let git_hook = fs::read_to_string(repo.join(".git/hooks/pre-commit")).unwrap();
        assert!(!git_hook.contains(r"\\?\"));
        assert!(
            git_hook.contains(&format!("exec '{clean_bin}' hook git-pre-commit")),
            "expected POSIX single-quoted clean path in git hook, got:\n{git_hook}"
        );
    }

    #[test]
    fn codex_integrate_and_uninstall_preserve_toml_comments_and_doctor_audits_mcp_configs() {
        let dir = tempfile::tempdir().unwrap();
        let home = dir.path().join("home");
        let proj = dir.path().join("proj");
        fs::create_dir_all(proj.join(".codex")).unwrap();
        fs::create_dir_all(&home).unwrap();

        let existing_bin = dir.path().join("My Apps").join("collate");
        fs::create_dir_all(existing_bin.parent().unwrap()).unwrap();
        fs::write(&existing_bin, "#!/bin/sh\nexit 0\n").unwrap();

        // 1. Codex config.toml 中的用户手写注释必须在 integrate 与 uninstall 后完整保留。
        let cfg_path = proj.join(".codex/config.toml");
        fs::write(
            &cfg_path,
            "# Keep my global model choice\nmodel = \"o3\"\n\n[mcp_servers.other]\n# keep other server note\ncommand = \"/usr/bin/env\"\n",
        )
        .unwrap();
        integrate_codex(&existing_bin.to_string_lossy(), &proj, true).unwrap();
        let after_add = fs::read_to_string(&cfg_path).unwrap();
        assert!(after_add.contains("# Keep my global model choice"));
        assert!(after_add.contains("# keep other server note"));
        assert!(after_add.contains("tool_timeout_sec = 300"));

        // 2. doctor 路径审计必须覆盖 ~/.claude.json、.mcp.json 与 .codex/config.toml，
        //    且对含空格的真实 MCP command 路径不得误报不存在，而对缺失路径必须报错。
        let (ok_status, ok_details) = audit_host_path_reachability(&home, &proj);
        assert_eq!(ok_status, "ok", "unexpected issues: {ok_details:?}");

        let missing_bin = dir.path().join("missing-dir").join("collate");
        fs::write(
            home.join(".claude.json"),
            json!({
                "mcpServers": {
                    "collate": {
                        "command": missing_bin.to_string_lossy(),
                        "args": ["mcp"]
                    }
                }
            })
            .to_string(),
        )
        .unwrap();
        fs::write(
            proj.join(".mcp.json"),
            json!({
                "mcpServers": {
                    "collate": {
                        "command": existing_bin.to_string_lossy(),
                        "args": ["mcp"]
                    }
                }
            })
            .to_string(),
        )
        .unwrap();
        let (fail_status, fail_details) = audit_host_path_reachability(&home, &proj);
        assert_eq!(fail_status, "fail");
        assert!(
            fail_details
                .iter()
                .any(|d| d.contains(".claude.json") && d.contains("does not exist")),
            "expected ~/.claude.json missing binary failure, got: {fail_details:?}"
        );
        assert!(
            !fail_details.iter().any(|d| d.contains(".mcp.json")),
            "valid path with spaces in .mcp.json must not fail: {fail_details:?}"
        );

        uninstall_codex(&proj, true).unwrap();
        let after_rm = fs::read_to_string(&cfg_path).unwrap();
        assert!(after_rm.contains("# Keep my global model choice"));
        assert!(after_rm.contains("# keep other server note"));
        assert!(!after_rm.contains("tool_timeout_sec"));
    }

    #[test]
    fn mixed_case_single_exe_hooks_are_detected_by_integrate_and_doctor() {
        let dir = tempfile::tempdir().unwrap();
        let home = dir.path().join("home");
        let proj = dir.path().join("proj");
        fs::create_dir_all(home.join(".claude")).unwrap();
        fs::create_dir_all(proj.join(".claude")).unwrap();

        let existing_exe = dir.path().join("Portable Tools").join("Collate.exe");
        fs::create_dir_all(existing_exe.parent().unwrap()).unwrap();
        fs::write(&existing_exe, "exe").unwrap();

        let missing_exe = dir.path().join("Missing Tools").join("Collate.exe");

        assert!(text_contains_collate_hook(
            "\"D:\\Tools\\Collate.exe\" hook claude-stop"
        ));
        assert!(text_contains_collate_hook("Collate.exe hook custom"));

        fs::write(
            home.join(".claude/settings.json"),
            json!({
                "hooks": {
                    "Stop": [{
                        "hooks": [{
                            "type": "command",
                            "command": format!("\"{}\" hook claude-stop", missing_exe.display())
                        }]
                    }]
                }
            })
            .to_string(),
        )
        .unwrap();
        fs::write(
            proj.join(".claude/settings.json"),
            json!({
                "hooks": {
                    "Stop": [{
                        "hooks": [{
                            "type": "command",
                            "command": format!("\"{}\" hook claude-stop", existing_exe.display())
                        }]
                    }]
                }
            })
            .to_string(),
        )
        .unwrap();

        let (status, details) = audit_host_path_reachability(&home, &proj);
        assert_eq!(status, "fail");
        assert!(
            details
                .iter()
                .any(|d| d.contains("Missing Tools") && d.contains("does not exist")),
            "expected mixed-case Collate.exe missing hook binary failure, got: {details:?}"
        );
        assert!(
            !details.iter().any(|d| d.contains("Portable Tools")),
            "existing mixed-case Collate.exe hook must pass reachability audit: {details:?}"
        );

        // 恰好位于名为 `collate` 的仓库或目录中的第三方自定义脚本，不得被误纳入 doctor 可达性审计。
        let unrelated_dir = dir.path().join("work").join("collate").join("scripts");
        let unrelated_script = unrelated_dir.join("missing-lint.sh");
        fs::write(
            home.join(".claude/settings.json"),
            json!({
                "hooks": {
                    "Stop": [{
                        "hooks": [{
                            "type": "command",
                            "command": unrelated_script.to_string_lossy()
                        }]
                    }]
                }
            })
            .to_string(),
        )
        .unwrap();
        let (clean_status, clean_details) = audit_host_path_reachability(&home, &proj);
        assert_eq!(
            clean_status, "ok",
            "unrelated script under a `collate` directory must not trigger reachability failure: {clean_details:?}"
        );
    }
}
