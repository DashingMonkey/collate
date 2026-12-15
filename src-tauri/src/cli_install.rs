use collate_core::error::AppError;
use serde::Serialize;
use std::{
    env, fs,
    path::{Path, PathBuf},
};

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct CliHostIntegrationSummary {
    pub claude_code: bool,
    pub cursor: bool,
    pub codex: bool,
}

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct CliInstallStatus {
    pub installed: bool,
    /// 三态安装状态：`installed` | `not_installed` | `conflict`（普通文件或指向其他程序的软链占位）。
    pub install_state: String,
    pub bundled_available: bool,
    pub bundled_path: Option<String>,
    pub install_path: String,
    pub in_path: bool,
    pub path_entry: String,
    pub version: String,
    pub platform: String,
    pub hosts: CliHostIntegrationSummary,
}

fn home_dir() -> Option<PathBuf> {
    #[cfg(windows)]
    {
        env::var_os("USERPROFILE").map(PathBuf::from)
    }
    #[cfg(not(windows))]
    {
        env::var_os("HOME").map(PathBuf::from)
    }
}

fn cli_binary_name() -> &'static str {
    #[cfg(windows)]
    {
        "collate.exe"
    }
    #[cfg(not(windows))]
    {
        "collate"
    }
}

fn canonicalize_clean(path: &Path) -> PathBuf {
    let canon = path.canonicalize().unwrap_or_else(|_| path.to_path_buf());
    #[cfg(windows)]
    {
        PathBuf::from(collate_core::util::display_path(&canon))
    }
    #[cfg(not(windows))]
    {
        canon
    }
}

#[cfg(any(windows, test))]
fn normalize_windows_path_entry(raw: &str) -> String {
    let stripped = collate_core::util::strip_windows_verbatim(raw.trim());
    let mut out = stripped.replace('/', r"\");
    while out.ends_with('\\') {
        let b = out.as_bytes();
        let is_drive_root =
            b.len() == 3 && b[0].is_ascii_alphabetic() && b[1] == b':' && b[2] == b'\\';
        if is_drive_root {
            break;
        }
        out.pop();
    }
    out
}

#[cfg(any(windows, test))]
fn windows_user_path_contains_entry(current_path_env: &str, dir: &Path) -> bool {
    let target = normalize_windows_path_entry(&dir.to_string_lossy());
    if target.is_empty() {
        return false;
    }
    current_path_env.split(';').any(|entry| {
        let normalized = normalize_windows_path_entry(entry);
        !normalized.is_empty() && normalized.eq_ignore_ascii_case(&target)
    })
}

/// 判断两个路径是否指向同一个物理可执行文件（防止大小写不敏感文件系统上把桌面端 `Collate` 误判为 `collate` CLI）。
fn is_same_executable(a: &Path, b: &Path) -> bool {
    #[cfg(unix)]
    {
        use std::os::unix::fs::MetadataExt;
        if let (Ok(ma), Ok(mb)) = (fs::metadata(a), fs::metadata(b)) {
            return ma.dev() == mb.dev() && ma.ino() == mb.ino();
        }
        canonicalize_clean(a) == canonicalize_clean(b)
    }
    #[cfg(windows)]
    {
        let ca = normalize_windows_path_entry(&canonicalize_clean(a).to_string_lossy());
        let cb = normalize_windows_path_entry(&canonicalize_clean(b).to_string_lossy());
        !ca.is_empty() && ca.eq_ignore_ascii_case(&cb)
    }
    #[cfg(not(any(unix, windows)))]
    {
        canonicalize_clean(a) == canonicalize_clean(b)
    }
}

fn accept_bundled_candidate(candidate: &Path, current_exe: &Path) -> Option<PathBuf> {
    if !candidate.is_file() || is_same_executable(candidate, current_exe) {
        return None;
    }
    Some(canonicalize_clean(candidate))
}

fn resolve_bundled_cli_path_from(exe: &Path) -> Option<PathBuf> {
    let dir = exe.parent()?;
    let bin = cli_binary_name();

    // 1. macOS 正式包：`Collate.app/Contents/Resources/bin/collate`（远离 Contents/MacOS/Collate，避免 APFS 大小写冲突）。
    if let Some(contents_dir) = dir.parent() {
        let macos_res = contents_dir.join("Resources").join("bin").join(bin);
        if let Some(found) = accept_bundled_candidate(&macos_res, exe) {
            return Some(found);
        }
    }

    // 2. Windows 正式包 / 便携包独立子目录：`<installDir>/bin/collate.exe`。
    let sub_bin = dir.join("bin").join(bin);
    if let Some(found) = accept_bundled_candidate(&sub_bin, exe) {
        return Some(found);
    }

    // 3. 开发态独立 target 目录：`target/cli/{profile}/collate(.exe)`（由 `--target-dir target/cli` 产出，避免覆盖桌面端二进制）。
    let mut probe_opt = Some(dir);
    for _ in 0..4 {
        let Some(cur) = probe_opt else {
            break;
        };
        let profile_name = cur.file_name().and_then(|n| n.to_str());
        if matches!(profile_name, Some("debug" | "release"))
            && let Some(target_dir) = cur.parent()
        {
            let same_profile = target_dir
                .join("cli")
                .join(profile_name.unwrap_or("debug"))
                .join(bin);
            if let Some(found) = accept_bundled_candidate(&same_profile, exe) {
                return Some(found);
            }
            for fallback_profile in ["release", "debug"] {
                let alt = target_dir.join("cli").join(fallback_profile).join(bin);
                if let Some(found) = accept_bundled_candidate(&alt, exe) {
                    return Some(found);
                }
            }
        }
        probe_opt = cur.parent();
    }

    // 4. 大小写敏感文件系统（Linux）或独立开发目录兜底，仍通过 is_same_executable 严格防误命中自身。
    let direct = dir.join(bin);
    if let Some(found) = accept_bundled_candidate(&direct, exe) {
        return Some(found);
    }
    if let Some(parent) = dir.parent() {
        let up = parent.join(bin);
        if let Some(found) = accept_bundled_candidate(&up, exe) {
            return Some(found);
        }
    }

    None
}

/// 定位与当前桌面应用同源的 `collate` 二进制：
/// - 正式包：macOS `Collate.app/Contents/Resources/bin/collate`、Windows `<installDir>/bin/collate.exe`；
/// - 开发态：`target/cli/{debug,release}/collate(.exe)`。
pub fn resolve_bundled_cli_path() -> Option<PathBuf> {
    let exe = env::current_exe().ok()?;
    resolve_bundled_cli_path_from(&exe)
}

fn default_install_location() -> (PathBuf, PathBuf) {
    #[cfg(windows)]
    {
        let dir = resolve_bundled_cli_path()
            .and_then(|p| p.parent().map(Path::to_path_buf))
            .or_else(|| {
                env::var_os("LOCALAPPDATA").map(|v| {
                    PathBuf::from(v)
                        .join("Programs")
                        .join("Collate")
                        .join("bin")
                })
            })
            .unwrap_or_else(|| PathBuf::from(r"C:\Program Files\Collate\bin"));
        let bin = dir.join(cli_binary_name());
        (dir, bin)
    }
    #[cfg(not(windows))]
    {
        let dir = home_dir()
            .unwrap_or_else(|| PathBuf::from("/usr/local"))
            .join(".local")
            .join("bin");
        let bin = dir.join(cli_binary_name());
        (dir, bin)
    }
}

fn is_dir_in_path(target_dir: &Path) -> bool {
    let Some(path_var) = env::var_os("PATH") else {
        return false;
    };
    let canonical_target = canonicalize_clean(target_dir);
    #[cfg(windows)]
    let normalized_target = normalize_windows_path_entry(&canonical_target.to_string_lossy());
    env::split_paths(&path_var).any(|entry| {
        let canon = canonicalize_clean(&entry);
        #[cfg(windows)]
        {
            normalize_windows_path_entry(&canon.to_string_lossy())
                .eq_ignore_ascii_case(&normalized_target)
        }
        #[cfg(not(windows))]
        {
            canon == canonical_target
        }
    })
}

const HOOK_SUBCOMMAND_MARKERS: &[&str] = &[
    "hook claude-pre-tool",
    "hook claude-post-tool",
    "hook claude-stop",
    "hook cursor-post-edit",
    "hook cursor-stop",
    "collate hook ",
];

fn read_json_value(path: &Path) -> Option<serde_json::Value> {
    let raw = fs::read_to_string(path).ok()?;
    serde_json::from_str(&raw).ok()
}

fn json_hooks_contain_collate(path: &Path) -> bool {
    let Some(val) = read_json_value(path) else {
        return false;
    };
    let Some(hooks) = val.get("hooks") else {
        return false;
    };
    let Ok(serialized) = serde_json::to_string(hooks) else {
        return false;
    };
    HOOK_SUBCOMMAND_MARKERS
        .iter()
        .any(|marker| serialized.contains(marker))
}

fn json_has_collate_mcp_server(path: &Path) -> bool {
    let Some(val) = read_json_value(path) else {
        return false;
    };
    val.get("mcpServers")
        .and_then(serde_json::Value::as_object)
        .is_some_and(|m| m.contains_key("collate"))
}

fn json_has_installed_claude_plugin(path: &Path) -> bool {
    let Some(val) = read_json_value(path) else {
        return false;
    };
    fn matches_plugin_name(name: &str) -> bool {
        let lower = name.trim().to_ascii_lowercase();
        lower == "collate"
            || lower.starts_with("collate@")
            || lower.ends_with("/collate")
            || lower.ends_with(":collate")
    }
    fn is_active_entry(v: &serde_json::Value) -> bool {
        match v {
            serde_json::Value::Null => false,
            serde_json::Value::Bool(b) => *b,
            serde_json::Value::Array(arr) => !arr.is_empty(),
            _ => true,
        }
    }
    if let Some(plugins) = val.get("plugins").and_then(serde_json::Value::as_object) {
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

fn codex_toml_has_collate_mcp(path: &Path) -> bool {
    let Ok(raw) = fs::read_to_string(path) else {
        return false;
    };
    let mut in_mcp_servers = false;
    for line in raw.lines() {
        let trimmed = line.split('#').next().unwrap_or("").trim();
        if trimmed.is_empty() {
            continue;
        }
        if trimmed.starts_with('[') && trimmed.ends_with(']') {
            let header = trimmed[1..trimmed.len() - 1].trim();
            if header == "mcp_servers.collate"
                || header == r#"mcp_servers."collate""#
                || header == "mcp_servers.'collate'"
            {
                return true;
            }
            in_mcp_servers = header == "mcp_servers";
            continue;
        }
        if in_mcp_servers
            && let Some((key, _)) = trimmed.split_once('=')
            && matches!(key.trim(), "collate" | "\"collate\"" | "'collate'")
        {
            return true;
        }
    }
    false
}

fn detect_host_integrations_in(home: &Path) -> CliHostIntegrationSummary {
    let claude_code = json_hooks_contain_collate(&home.join(".claude").join("settings.json"))
        || json_has_collate_mcp_server(&home.join(".claude.json"))
        || json_has_installed_claude_plugin(
            &home
                .join(".claude")
                .join("plugins")
                .join("installed_plugins.json"),
        );
    let cursor = json_hooks_contain_collate(&home.join(".cursor").join("hooks.json"))
        || json_has_collate_mcp_server(&home.join(".cursor").join("mcp.json"));
    let codex = codex_toml_has_collate_mcp(&home.join(".codex").join("config.toml"));
    CliHostIntegrationSummary {
        claude_code,
        cursor,
        codex,
    }
}

fn detect_host_integrations() -> CliHostIntegrationSummary {
    let Some(home) = home_dir() else {
        return CliHostIntegrationSummary {
            claude_code: false,
            cursor: false,
            codex: false,
        };
    };
    detect_host_integrations_in(&home)
}

#[cfg(unix)]
fn resolve_symlink_target(install_bin: &Path) -> Option<PathBuf> {
    let target = fs::read_link(install_bin).ok()?;
    let resolved = if target.is_absolute() {
        target
    } else {
        install_bin
            .parent()
            .unwrap_or_else(|| Path::new("/"))
            .join(target)
    };
    Some(resolved.canonicalize().unwrap_or(resolved))
}

#[cfg(unix)]
fn is_managed_collate_target(resolved: &Path, bundled: Option<&Path>) -> bool {
    if let Some(bundled_path) = bundled {
        let rhs = bundled_path
            .canonicalize()
            .unwrap_or_else(|_| bundled_path.to_path_buf());
        if resolved == rhs {
            return true;
        }
    }
    let normalized = resolved.to_string_lossy().replace('\\', "/");
    normalized.ends_with("/Collate.app/Contents/Resources/bin/collate")
        || normalized.ends_with("/Collate.app/Contents/MacOS/collate")
        || normalized.ends_with("/target/cli/debug/collate")
        || normalized.ends_with("/target/cli/release/collate")
        || normalized.ends_with("/target/debug/collate")
        || normalized.ends_with("/target/release/collate")
}

fn inspect_cli_install_state(
    install_dir: &Path,
    install_bin: &Path,
    bundled: Option<&Path>,
) -> &'static str {
    #[cfg(windows)]
    {
        let _ = install_bin;
        let _ = bundled;
        if is_windows_user_path_contains(install_dir) || is_dir_in_path(install_dir) {
            "installed"
        } else {
            "not_installed"
        }
    }
    #[cfg(not(windows))]
    {
        let _ = install_dir;
        match fs::symlink_metadata(install_bin) {
            Ok(meta) if meta.file_type().is_symlink() => {
                let Some(resolved) = resolve_symlink_target(install_bin) else {
                    return "conflict";
                };
                if is_managed_collate_target(&resolved, bundled) {
                    if resolved.is_file() {
                        "installed"
                    } else {
                        "not_installed"
                    }
                } else {
                    "conflict"
                }
            }
            Ok(_) => "conflict",
            Err(_) => "not_installed",
        }
    }
}

pub fn cli_status() -> CliInstallStatus {
    let bundled = resolve_bundled_cli_path();
    let (install_dir, install_bin) = default_install_location();
    let install_state = inspect_cli_install_state(&install_dir, &install_bin, bundled.as_deref());
    let installed = install_state == "installed";
    let in_path = is_dir_in_path(&install_dir) || is_collate_on_path();

    CliInstallStatus {
        installed,
        install_state: install_state.to_string(),
        bundled_available: bundled.is_some(),
        bundled_path: bundled.map(|p| p.to_string_lossy().into_owned()),
        install_path: install_bin.to_string_lossy().into_owned(),
        in_path,
        path_entry: install_dir.to_string_lossy().into_owned(),
        version: env!("CARGO_PKG_VERSION").to_string(),
        platform: std::env::consts::OS.to_string(),
        hosts: detect_host_integrations(),
    }
}

fn is_collate_on_path() -> bool {
    let Some(path_var) = env::var_os("PATH") else {
        return false;
    };
    let bin = cli_binary_name();
    let current_exe = env::current_exe().ok();
    env::split_paths(&path_var).any(|dir| {
        let candidate = dir.join(bin);
        if !candidate.is_file() {
            return false;
        }
        if let Some(ref exe) = current_exe
            && is_same_executable(&candidate, exe)
        {
            return false;
        }
        true
    })
}

#[cfg(unix)]
fn install_symlink_at(bundled: &Path, install_bin: &Path) -> Result<(), AppError> {
    let parent = install_bin.parent().ok_or_else(|| {
        AppError::i18n(
            "STORAGE_ERROR",
            "cli.installFailed",
            format!("invalid install path {}", install_bin.display()),
        )
    })?;
    fs::create_dir_all(parent).map_err(|e| {
        AppError::i18n(
            "STORAGE_ERROR",
            "cli.installFailed",
            format!("failed to create {}: {e}", parent.display()),
        )
    })?;

    if let Ok(meta) = fs::symlink_metadata(install_bin) {
        if !meta.file_type().is_symlink() {
            return Err(AppError::i18n(
                "CONFLICT",
                "cli.installPathConflict",
                format!(
                    "{} already exists and is not a symlink",
                    install_bin.display()
                ),
            ));
        }
        // 保护用户自建的外部软链：仅当现有软链指向 Collate（或当前 bundled）时才允许替换。
        let owned = resolve_symlink_target(install_bin)
            .is_some_and(|target| is_managed_collate_target(&target, Some(bundled)));
        if !owned {
            return Err(AppError::i18n(
                "CONFLICT",
                "cli.installPathConflict",
                format!(
                    "{} is a symlink managed by another tool; refusing to overwrite",
                    install_bin.display()
                ),
            ));
        }
    }

    // 原子替换：先在同目录创建临时软链，再用 rename(2) 原子覆盖，失败时绝不破坏旧入口。
    let tmp_link = parent.join(format!(".collate.tmp.{}", uuid::Uuid::new_v4()));
    std::os::unix::fs::symlink(bundled, &tmp_link).map_err(|e| {
        AppError::i18n(
            "STORAGE_ERROR",
            "cli.installFailed",
            format!(
                "failed to create temp symlink {} -> {}: {e}",
                tmp_link.display(),
                bundled.display()
            ),
        )
    })?;
    if let Err(e) = fs::rename(&tmp_link, install_bin) {
        let _ = fs::remove_file(&tmp_link);
        return Err(AppError::i18n(
            "STORAGE_ERROR",
            "cli.installFailed",
            format!(
                "failed to atomically replace {} -> {}: {e}",
                install_bin.display(),
                bundled.display()
            ),
        ));
    }
    Ok(())
}

#[cfg(unix)]
fn uninstall_symlink_at(install_bin: &Path, bundled: Option<&Path>) -> Result<(), AppError> {
    match fs::symlink_metadata(install_bin) {
        Ok(meta) if meta.file_type().is_symlink() => {
            let owned = resolve_symlink_target(install_bin)
                .is_some_and(|target| is_managed_collate_target(&target, bundled));
            if !owned {
                return Err(AppError::i18n(
                    "CONFLICT",
                    "cli.installPathConflict",
                    format!(
                        "{} is a symlink managed by another tool",
                        install_bin.display()
                    ),
                ));
            }
            fs::remove_file(install_bin).map_err(|e| {
                AppError::i18n(
                    "STORAGE_ERROR",
                    "cli.uninstallFailed",
                    format!("failed to remove symlink {}: {e}", install_bin.display()),
                )
            })
        }
        Ok(_) => Err(AppError::i18n(
            "CONFLICT",
            "cli.installPathConflict",
            format!("{} is not a Collate symlink", install_bin.display()),
        )),
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(()),
        Err(e) => Err(AppError::i18n(
            "STORAGE_ERROR",
            "cli.uninstallFailed",
            e.to_string(),
        )),
    }
}

#[cfg(windows)]
fn is_windows_user_path_contains(dir: &Path) -> bool {
    use std::os::windows::process::CommandExt;
    const CREATE_NO_WINDOW: u32 = 0x0800_0000;

    let Ok(out) = std::process::Command::new("powershell")
        .args([
            "-NoProfile",
            "-NonInteractive",
            "-Command",
            "[Environment]::GetEnvironmentVariable('Path','User')",
        ])
        .creation_flags(CREATE_NO_WINDOW)
        .output()
    else {
        return false;
    };
    if !out.status.success() {
        return false;
    }
    let current = String::from_utf8_lossy(&out.stdout);
    windows_user_path_contains_entry(&current, dir)
}

#[cfg(windows)]
fn update_windows_user_path(dir: &Path, add: bool) -> Result<(), AppError> {
    use std::os::windows::process::CommandExt;
    const CREATE_NO_WINDOW: u32 = 0x0800_0000;

    // 通过 .NET [Environment]::SetEnvironmentVariable('Path', ..., 'User') 免 UAC 写入 HKCU 并自动广播 WM_SETTINGCHANGE。
    // 写入前剥离 `\\?\` verbatim 前缀与多余尾斜杠，避免污染 PATH 导致 cmd.exe 或脚本无法解析。
    let clean_dir = normalize_windows_path_entry(&dir.to_string_lossy());
    let dir_str = clean_dir.replace('\'', "''");
    let norm_fn = r#"$norm = { param($p) $s = $p.Trim().Replace('/', '\'); if ($s.StartsWith('\\?\UNC\', [StringComparison]::OrdinalIgnoreCase)) { $s = '\\' + $s.Substring(8) } elseif ($s.StartsWith('\\?\') -and $s.Length -ge 6 -and $s[5] -eq ':') { $s = $s.Substring(4) }; while ($s.EndsWith('\') -and -not ($s.Length -eq 3 -and $s[1] -eq ':')) { $s = $s.Substring(0, $s.Length - 1) }; $s.ToLowerInvariant() };"#;
    let body = if add {
        r#" $tn = & $norm $t; $cur = [Environment]::GetEnvironmentVariable('Path','User'); $parts = @(); if ($cur) { $parts = @($cur.Split(';') | Where-Object { $_ -and $_.Trim() -ne '' }) }; if (-not ($parts | Where-Object { (& $norm $_) -eq $tn })) { $parts += $t }; [Environment]::SetEnvironmentVariable('Path', ($parts -join ';'), 'User')"#
    } else {
        r#" $tn = & $norm $t; $cur = [Environment]::GetEnvironmentVariable('Path','User'); $parts = @(); if ($cur) { $parts = @($cur.Split(';') | Where-Object { $_ -and $_.Trim() -ne '' -and (& $norm $_) -ne $tn }) }; [Environment]::SetEnvironmentVariable('Path', ($parts -join ';'), 'User')"#
    };
    let script = format!("$t='{dir_str}'; {norm_fn}{body}");
    let out = std::process::Command::new("powershell")
        .args(["-NoProfile", "-NonInteractive", "-Command", &script])
        .creation_flags(CREATE_NO_WINDOW)
        .output()
        .map_err(|e| {
            AppError::i18n(
                "STORAGE_ERROR",
                if add {
                    "cli.installFailed"
                } else {
                    "cli.uninstallFailed"
                },
                e.to_string(),
            )
        })?;
    if !out.status.success() {
        return Err(AppError::i18n(
            "STORAGE_ERROR",
            if add {
                "cli.installFailed"
            } else {
                "cli.uninstallFailed"
            },
            String::from_utf8_lossy(&out.stderr).trim().to_string(),
        ));
    }
    Ok(())
}

pub fn cli_install() -> Result<CliInstallStatus, AppError> {
    let bundled = resolve_bundled_cli_path().ok_or_else(|| {
        AppError::i18n(
            "NOT_FOUND",
            "cli.bundledNotFound",
            "Bundled `collate` binary was not found alongside Collate Desktop",
        )
    })?;
    let (install_dir, install_bin) = default_install_location();

    #[cfg(unix)]
    install_symlink_at(&bundled, &install_bin)?;

    #[cfg(windows)]
    {
        let _ = (&bundled, install_bin);
        update_windows_user_path(&install_dir, true)?;
    }

    let _ = install_dir;
    Ok(cli_status())
}

pub fn cli_uninstall() -> Result<CliInstallStatus, AppError> {
    let bundled = resolve_bundled_cli_path();
    let (install_dir, install_bin) = default_install_location();

    #[cfg(unix)]
    uninstall_symlink_at(&install_bin, bundled.as_deref())?;

    #[cfg(windows)]
    {
        let _ = install_bin;
        let _ = bundled;
        update_windows_user_path(&install_dir, false)?;
    }

    let _ = install_dir;
    Ok(cli_status())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[cfg(unix)]
    #[test]
    fn unix_symlink_install_and_uninstall_roundtrips_and_protects_conflicts() {
        let dir = tempfile::tempdir().unwrap();
        let bundled = dir.path().join("target/debug/collate");
        fs::create_dir_all(bundled.parent().unwrap()).unwrap();
        fs::write(&bundled, "#!/bin/sh\nexit 0\n").unwrap();
        let link = dir.path().join("bin").join("collate");
        let bin_dir = link.parent().unwrap();

        assert_eq!(
            inspect_cli_install_state(bin_dir, &link, Some(&bundled)),
            "not_installed"
        );

        install_symlink_at(&bundled, &link).unwrap();
        assert_eq!(
            inspect_cli_install_state(bin_dir, &link, Some(&bundled)),
            "installed"
        );
        assert!(
            fs::symlink_metadata(&link)
                .unwrap()
                .file_type()
                .is_symlink()
        );
        assert_eq!(fs::read_link(&link).unwrap(), bundled);

        // 重复安装可原子替换旧软链。
        install_symlink_at(&bundled, &link).unwrap();

        // 卸载无残留。
        uninstall_symlink_at(&link, Some(&bundled)).unwrap();
        assert!(!link.exists());

        // 普通文件：状态必须是 conflict（不是 installed），且安装/卸载都拒绝覆盖或删除。
        fs::write(&link, "custom user binary").unwrap();
        assert_eq!(
            inspect_cli_install_state(bin_dir, &link, Some(&bundled)),
            "conflict"
        );
        assert!(install_symlink_at(&bundled, &link).is_err());
        assert!(uninstall_symlink_at(&link, Some(&bundled)).is_err());
        fs::remove_file(&link).unwrap();

        // 指向第三方程序的软链：状态必须是 conflict，绝不静默改写或误删！
        let foreign = dir.path().join("go-bin-collate");
        fs::write(&foreign, "#!/bin/sh\necho foreign\n").unwrap();
        std::os::unix::fs::symlink(&foreign, &link).unwrap();
        assert_eq!(
            inspect_cli_install_state(bin_dir, &link, Some(&bundled)),
            "conflict"
        );
        assert!(install_symlink_at(&bundled, &link).is_err());
        assert!(uninstall_symlink_at(&link, Some(&bundled)).is_err());
        assert_eq!(fs::read_link(&link).unwrap(), foreign);
    }

    #[test]
    fn host_detection_ignores_unrelated_paths_containing_collate() {
        let home = tempfile::tempdir().unwrap();
        fs::create_dir_all(home.path().join(".claude")).unwrap();
        fs::create_dir_all(home.path().join(".cursor")).unwrap();
        fs::create_dir_all(home.path().join(".codex")).unwrap();

        // 目录名包含 "collate" 的无关配置不能触发误报！
        fs::write(
            home.path().join(".claude/settings.json"),
            r#"{"projects":["/Users/dev/work/collate"],"hooks":{"Stop":[{"hooks":[{"command":"echo hi"}]}]}}"#,
        )
        .unwrap();
        fs::write(
            home.path().join(".cursor/mcp.json"),
            r#"{"mcpServers":{"other":{"cwd":"/tmp/collate"}}}"#,
        )
        .unwrap();
        fs::write(
            home.path().join(".codex/config.toml"),
            "model = \"o3\"\n# notes about /Users/dev/collate\n[mcp_servers.other]\ncommand = \"/tmp/collate/other\"\n",
        )
        .unwrap();

        let empty = detect_host_integrations_in(home.path());
        assert!(!empty.claude_code);
        assert!(!empty.cursor);
        assert!(!empty.codex);

        // 写入真正的结构化集成后全部命中。
        fs::write(
            home.path().join(".claude.json"),
            r#"{"mcpServers":{"collate":{"command":"/usr/local/bin/collate","args":["mcp"]}}}"#,
        )
        .unwrap();
        fs::write(
            home.path().join(".cursor/hooks.json"),
            r#"{"version":1,"hooks":{"stop":[{"command":"C:\\Program Files\\Collate\\collate.exe hook cursor-stop"}]}}"#,
        )
        .unwrap();
        fs::write(
            home.path().join(".codex/config.toml"),
            "[mcp_servers.collate]\ncommand = \"collate\"\nargs = [\"mcp\"]\n",
        )
        .unwrap();

        let detected = detect_host_integrations_in(home.path());
        assert!(detected.claude_code);
        assert!(detected.cursor);
        assert!(detected.codex);
    }

    #[test]
    fn windows_path_normalization_strips_verbatim_prefix_and_matches_case_insensitively() {
        assert_eq!(
            normalize_windows_path_entry(r"\\?\C:\Users\Alice\AppData\Local\Programs\Collate\"),
            r"C:\Users\Alice\AppData\Local\Programs\Collate"
        );
        assert_eq!(
            normalize_windows_path_entry(r"\\?\UNC\filesrv\tools\Collate\"),
            r"\\filesrv\tools\Collate"
        );
        assert_eq!(normalize_windows_path_entry(r"\\?\C:\"), r"C:\");

        let user_path = r"C:\Windows\System32;C:\Users\Alice\AppData\Local\Programs\Collate\";
        assert!(windows_user_path_contains_entry(
            user_path,
            Path::new(r"\\?\c:\users\alice\appdata\local\programs\collate")
        ));
        assert!(!windows_user_path_contains_entry(
            user_path,
            Path::new(r"C:\Program Files\Other")
        ));
    }

    #[test]
    fn claude_plugin_detection_ignores_empty_entries_and_unrelated_paths() {
        let dir = tempfile::tempdir().unwrap();
        let file = dir.path().join("installed_plugins.json");

        fs::write(
            &file,
            r#"{"version":2,"plugins":{"other-plugin@official":[{"installPath":"/Users/dev/work/collate/other"}],"collate@official":[]}}"#,
        )
        .unwrap();
        assert!(!json_has_installed_claude_plugin(&file));

        fs::write(
            &file,
            r#"{"version":2,"plugins":{"collate@official":[{"scope":"user","installPath":"/Users/dev/.claude/plugins/collate"}]}}"#,
        )
        .unwrap();
        assert!(json_has_installed_claude_plugin(&file));
    }

    #[test]
    fn bundled_cli_resolution_prefers_isolated_subdirs_and_never_matches_self() {
        let dir = tempfile::tempdir().unwrap();
        let bin = cli_binary_name();

        // 1. 仅存在桌面端 `Collate.app/Contents/MacOS/Collate` 时，即使在大小写不敏感文件系统上也绝不能误命中自身。
        let app_exe = dir
            .path()
            .join("Collate.app")
            .join("Contents")
            .join("MacOS")
            .join(if cfg!(windows) {
                "Collate.exe"
            } else {
                "Collate"
            });
        fs::create_dir_all(app_exe.parent().unwrap()).unwrap();
        fs::write(&app_exe, "gui-binary").unwrap();
        assert_eq!(resolve_bundled_cli_path_from(&app_exe), None);

        // 2. 注入 macOS 独立子目录 `Contents/Resources/bin/collate` 后必须准确命中。
        let res_cli = dir
            .path()
            .join("Collate.app")
            .join("Contents")
            .join("Resources")
            .join("bin")
            .join(bin);
        fs::create_dir_all(res_cli.parent().unwrap()).unwrap();
        fs::write(&res_cli, "cli-binary").unwrap();
        assert_eq!(
            resolve_bundled_cli_path_from(&app_exe),
            Some(canonicalize_clean(&res_cli))
        );

        // 3. Windows / 便携布局 `<installDir>/bin/collate(.exe)` 必须准确命中且远离同级 Collate 可执行文件。
        let win_exe = dir.path().join("portable").join(if cfg!(windows) {
            "Collate.exe"
        } else {
            "Collate"
        });
        fs::create_dir_all(win_exe.parent().unwrap()).unwrap();
        fs::write(&win_exe, "gui-binary").unwrap();
        assert_eq!(resolve_bundled_cli_path_from(&win_exe), None);
        let sub_cli = dir.path().join("portable").join("bin").join(bin);
        fs::create_dir_all(sub_cli.parent().unwrap()).unwrap();
        fs::write(&sub_cli, "cli-binary").unwrap();
        assert_eq!(
            resolve_bundled_cli_path_from(&win_exe),
            Some(canonicalize_clean(&sub_cli))
        );

        // 4. 开发态独立 target 目录 `target/cli/debug/collate(.exe)`。
        let dev_exe = dir
            .path()
            .join("target")
            .join("debug")
            .join(if cfg!(windows) {
                "Collate.exe"
            } else {
                "Collate"
            });
        fs::create_dir_all(dev_exe.parent().unwrap()).unwrap();
        fs::write(&dev_exe, "gui-binary").unwrap();
        assert_eq!(resolve_bundled_cli_path_from(&dev_exe), None);
        let dev_cli = dir
            .path()
            .join("target")
            .join("cli")
            .join("debug")
            .join(bin);
        fs::create_dir_all(dev_cli.parent().unwrap()).unwrap();
        fs::write(&dev_cli, "cli-binary").unwrap();
        assert_eq!(
            resolve_bundled_cli_path_from(&dev_exe),
            Some(canonicalize_clean(&dev_cli))
        );
    }
}
