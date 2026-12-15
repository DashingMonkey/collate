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

#[derive(Debug, Clone, PartialEq, Eq)]
enum BundledCli {
    /// 独立伴随 CLI（如 `Contents/Resources/bin/collate`、`<installDir>/bin/collate.exe`、`target/cli/.../collate`）。
    Dedicated(PathBuf),
    /// 绿色单文件桌面主程序自身（`Collate` / `Collate.exe`），已内嵌全部 CLI / MCP / Hook 子命令。
    SelfExecutable(PathBuf),
}

impl BundledCli {
    fn path(&self) -> &Path {
        match self {
            Self::Dedicated(p) | Self::SelfExecutable(p) => p,
        }
    }
}

fn resolve_bundled_cli_from(exe: &Path) -> Option<BundledCli> {
    let dir = exe.parent()?;
    let bin = cli_binary_name();

    // 1. macOS 正式包：`Collate.app/Contents/Resources/bin/collate`（远离 Contents/MacOS/Collate，避免 APFS 大小写冲突）。
    if let Some(contents_dir) = dir.parent() {
        let macos_res = contents_dir.join("Resources").join("bin").join(bin);
        if let Some(found) = accept_bundled_candidate(&macos_res, exe) {
            return Some(BundledCli::Dedicated(found));
        }
    }

    // 2. Windows 正式包 / 便携包独立子目录：`<installDir>/bin/collate.exe`。
    let sub_bin = dir.join("bin").join(bin);
    if let Some(found) = accept_bundled_candidate(&sub_bin, exe) {
        return Some(BundledCli::Dedicated(found));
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
                return Some(BundledCli::Dedicated(found));
            }
            for fallback_profile in ["release", "debug"] {
                let alt = target_dir.join("cli").join(fallback_profile).join(bin);
                if let Some(found) = accept_bundled_candidate(&alt, exe) {
                    return Some(BundledCli::Dedicated(found));
                }
            }
        }
        probe_opt = cur.parent();
    }

    // 4. 大小写敏感文件系统（Linux）或独立开发目录兜底，仍通过 is_same_executable 严格防误命中自身。
    let direct = dir.join(bin);
    if let Some(found) = accept_bundled_candidate(&direct, exe) {
        return Some(BundledCli::Dedicated(found));
    }
    if let Some(parent) = dir.parent() {
        let up = parent.join(bin);
        if let Some(found) = accept_bundled_candidate(&up, exe) {
            return Some(BundledCli::Dedicated(found));
        }
    }

    // 5. 绿色单文件版兜底：桌面主程序（`Collate` / `Collate.exe`）已内嵌全部 CLI / MCP / Hook 子命令，
    // 未随包附带独立 `bin/collate(.exe)` 时直接回退到自身可执行文件。
    if exe.is_file() {
        return Some(BundledCli::SelfExecutable(canonicalize_clean(exe)));
    }

    None
}

/// 定位与当前桌面应用同源的 `collate` 二进制：
/// - 正式包：macOS `Collate.app/Contents/Resources/bin/collate`、Windows `<installDir>/bin/collate.exe`；
/// - 开发态：`target/cli/{debug,release}/collate(.exe)`；
/// - 绿色单文件版：直接回退到当前桌面主程序（`Collate.exe` / `Collate`）自身。
fn resolve_bundled_cli() -> Option<BundledCli> {
    let exe = env::current_exe().ok()?;
    resolve_bundled_cli_from(&exe)
}

#[cfg(test)]
fn resolve_bundled_cli_path_from(exe: &Path) -> Option<PathBuf> {
    resolve_bundled_cli_from(exe).map(|b| b.path().to_path_buf())
}

#[cfg(windows)]
fn windows_managed_bin_dir() -> PathBuf {
    env::var_os("LOCALAPPDATA")
        .map(|v| {
            PathBuf::from(v)
                .join("Programs")
                .join("Collate")
                .join("bin")
        })
        .unwrap_or_else(|| PathBuf::from(r"C:\Program Files\Collate\bin"))
}

#[cfg(any(windows, test))]
const WINDOWS_SHIM_MARKER: &str = "rem collate-managed-shim";

/// Windows 下的安装目录与入口路径：
/// - 独立伴随 CLI（如 `<installDir>\bin\collate.exe`）：直接将受控的 `bin` 目录写入用户 PATH；
/// - 绿色单文件 `Collate.exe`（可能位于 Downloads / Desktop 等共享目录）：绝不把共享目录加入 PATH，
///   而是在受控目录 `%LOCALAPPDATA%\Programs\Collate\bin` 生成轻量 `collate.cmd` 垫片指向当前 `Collate.exe`。
#[cfg(any(windows, test))]
fn windows_install_location_for(
    bundled: Option<&BundledCli>,
    managed_bin_dir: &Path,
) -> (PathBuf, PathBuf) {
    match bundled {
        Some(BundledCli::Dedicated(bin_path)) => {
            if let Some(parent) = bin_path.parent() {
                return (parent.to_path_buf(), bin_path.clone());
            }
            (managed_bin_dir.to_path_buf(), bin_path.clone())
        }
        Some(BundledCli::SelfExecutable(_)) => (
            managed_bin_dir.to_path_buf(),
            managed_bin_dir.join("collate.cmd"),
        ),
        None => (
            managed_bin_dir.to_path_buf(),
            managed_bin_dir.join("collate.exe"),
        ),
    }
}

fn default_install_location_for(bundled: Option<&BundledCli>) -> (PathBuf, PathBuf) {
    #[cfg(windows)]
    {
        windows_install_location_for(bundled, &windows_managed_bin_dir())
    }
    #[cfg(not(windows))]
    {
        let _ = bundled;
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
    collate_core::util::text_contains_collate_hook(&serialized)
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
        || normalized.ends_with("/Collate.app/Contents/MacOS/Collate")
        || normalized.ends_with("/target/cli/debug/collate")
        || normalized.ends_with("/target/cli/release/collate")
        || normalized.ends_with("/target/debug/collate")
        || normalized.ends_with("/target/release/collate")
        || normalized.ends_with("/target/debug/Collate")
        || normalized.ends_with("/target/release/Collate")
}

#[cfg(any(windows, test))]
fn format_windows_shim_target(target_exe: &Path) -> String {
    #[cfg(windows)]
    {
        normalize_windows_path_entry(&target_exe.to_string_lossy())
    }
    #[cfg(not(windows))]
    {
        let raw = target_exe.to_string_lossy();
        if raw.starts_with(r"\\?\") || raw.contains('\\') || raw.as_bytes().get(1) == Some(&b':') {
            normalize_windows_path_entry(&raw)
        } else {
            raw.into_owned()
        }
    }
}

#[cfg(windows)]
fn windows_short_path_if_ascii(path: &str) -> Option<String> {
    use std::ffi::OsStr;
    use std::os::windows::ffi::OsStrExt;

    #[link(name = "kernel32")]
    unsafe extern "system" {
        fn GetShortPathNameW(
            lpsz_long_path: *const u16,
            lpsz_short_path: *mut u16,
            cch_buffer: u32,
        ) -> u32;
    }

    let wide: Vec<u16> = OsStr::new(path)
        .encode_wide()
        .chain(std::iter::once(0))
        .collect();
    let required = unsafe { GetShortPathNameW(wide.as_ptr(), std::ptr::null_mut(), 0) };
    if required == 0 {
        return None;
    }
    let mut buf = vec![0u16; required as usize];
    let written = unsafe { GetShortPathNameW(wide.as_ptr(), buf.as_mut_ptr(), required) };
    if written == 0 || written >= required {
        return None;
    }
    let short = String::from_utf16(&buf[..written as usize]).ok()?;
    let normalized = normalize_windows_path_entry(&short);
    if !normalized.is_empty() && normalized.is_ascii() {
        Some(normalized)
    } else {
        None
    }
}

#[cfg(any(windows, test))]
fn render_windows_cmd_shim(target_exe: &Path) -> String {
    // 批处理内直接调用 GUI 子系统 `.exe` 会同步等待进程退出并传递 `%ERRORLEVEL%`，
    // 同时通过 `setlocal DisableDelayedExpansion` + `COLLATE_FORCE_CLI=1` 确保无参 `collate`
    // 或拼错子命令走 CLI 而非误弹 GUI，且不会在父 shell 启用延迟展开时吞掉路径/参数中的 `!`。
    let clean = format_windows_shim_target(target_exe);
    #[cfg(windows)]
    let clean = if !clean.is_ascii() {
        windows_short_path_if_ascii(&clean).unwrap_or(clean)
    } else {
        clean
    };
    let escaped = clean.replace('%', "%%");
    if clean.is_ascii() {
        format!(
            "@echo off\r\nsetlocal DisableDelayedExpansion\r\n{WINDOWS_SHIM_MARKER}\r\nset \"COLLATE_FORCE_CLI=1\"\r\n\"{escaped}\" %*\r\nexit /b %ERRORLEVEL%\r\n"
        )
    } else {
        // 非 ASCII 路径且所在卷未启用 8.3 短路径（如 Windows 10/11 非系统盘）时，
        // cmd.exe 默认按 OEMCP 解析批处理会导致乱码；这里临时切到 UTF-8（65001）执行并在退出前恢复原代码页。
        format!(
            "@echo off\r\nsetlocal DisableDelayedExpansion\r\n{WINDOWS_SHIM_MARKER}\r\nset \"COLLATE_FORCE_CLI=1\"\r\nfor /f \"tokens=2 delims=:.\" %%A in ('%SystemRoot%\\System32\\chcp.com 2^>nul') do set \"_COLLATE_CP=%%A\"\r\n\"%SystemRoot%\\System32\\chcp.com\" 65001 >nul 2>&1\r\n\"{escaped}\" %*\r\nset \"_COLLATE_RC=%ERRORLEVEL%\"\r\nif defined _COLLATE_CP \"%SystemRoot%\\System32\\chcp.com\" %_COLLATE_CP% >nul 2>&1\r\nexit /b %_COLLATE_RC%\r\n"
        )
    }
}

#[cfg(any(windows, test))]
fn parse_managed_windows_cmd_shim_target(shim_path: &Path) -> Option<PathBuf> {
    let raw = fs::read_to_string(shim_path).ok()?;
    let mut has_marker = false;
    for line in raw.lines() {
        let trimmed = line.trim();
        if trimmed.eq_ignore_ascii_case(WINDOWS_SHIM_MARKER) {
            has_marker = true;
            continue;
        }
        if has_marker
            && let Some(rest) = trimmed.strip_prefix('"')
            && let Some(end_quote) = rest.find('"')
            && rest[end_quote + 1..].trim() == "%*"
        {
            let unescaped = rest[..end_quote].replace("%%", "%");
            if !unescaped.is_empty() {
                return Some(PathBuf::from(unescaped));
            }
        }
    }
    None
}

#[cfg(any(windows, test))]
fn install_windows_shim_at(target_exe: &Path, shim_path: &Path) -> Result<(), AppError> {
    let parent = shim_path.parent().ok_or_else(|| {
        AppError::i18n(
            "STORAGE_ERROR",
            "cli.installFailed",
            format!("invalid install path {}", shim_path.display()),
        )
    })?;
    fs::create_dir_all(parent).map_err(|e| {
        AppError::i18n(
            "STORAGE_ERROR",
            "cli.installFailed",
            format!("failed to create {}: {e}", parent.display()),
        )
    })?;

    if let Ok(meta) = fs::symlink_metadata(shim_path) {
        let owned = meta.file_type().is_file()
            && parse_managed_windows_cmd_shim_target(shim_path).is_some();
        if !owned {
            return Err(AppError::i18n(
                "CONFLICT",
                "cli.installPathConflict",
                format!(
                    "{} already exists and is not managed by Collate; refusing to overwrite",
                    shim_path.display()
                ),
            ));
        }
    }

    let tmp_shim = parent.join(format!(".collate.cmd.tmp.{}", uuid::Uuid::new_v4()));
    let content = render_windows_cmd_shim(target_exe);
    fs::write(&tmp_shim, content).map_err(|e| {
        AppError::i18n(
            "STORAGE_ERROR",
            "cli.installFailed",
            format!("failed to write temp shim {}: {e}", tmp_shim.display()),
        )
    })?;
    if let Err(e) = fs::rename(&tmp_shim, shim_path) {
        let _ = fs::remove_file(&tmp_shim);
        return Err(AppError::i18n(
            "STORAGE_ERROR",
            "cli.installFailed",
            format!("failed to atomically replace {}: {e}", shim_path.display()),
        ));
    }
    Ok(())
}

#[cfg(any(windows, test))]
fn uninstall_windows_shim_at(shim_path: &Path) -> Result<(), AppError> {
    match fs::symlink_metadata(shim_path) {
        Ok(meta) if meta.file_type().is_file() => {
            if parse_managed_windows_cmd_shim_target(shim_path).is_none() {
                return Err(AppError::i18n(
                    "CONFLICT",
                    "cli.installPathConflict",
                    format!(
                        "{} is not a Collate-managed shim; refusing to remove",
                        shim_path.display()
                    ),
                ));
            }
            fs::remove_file(shim_path).map_err(|e| {
                AppError::i18n(
                    "STORAGE_ERROR",
                    "cli.uninstallFailed",
                    format!("failed to remove shim {}: {e}", shim_path.display()),
                )
            })
        }
        Ok(_) => Err(AppError::i18n(
            "CONFLICT",
            "cli.installPathConflict",
            format!("{} is not a Collate-managed shim", shim_path.display()),
        )),
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(()),
        Err(e) => Err(AppError::i18n(
            "STORAGE_ERROR",
            "cli.uninstallFailed",
            e.to_string(),
        )),
    }
}

#[cfg(any(windows, test))]
fn inspect_windows_install_state(
    install_bin: &Path,
    bundled: Option<&BundledCli>,
    dir_in_path: bool,
) -> &'static str {
    if matches!(bundled, Some(BundledCli::SelfExecutable(_))) {
        return match fs::symlink_metadata(install_bin) {
            Ok(meta) if meta.file_type().is_file() => {
                match parse_managed_windows_cmd_shim_target(install_bin) {
                    Some(target) if dir_in_path && target.is_file() => "installed",
                    Some(_) => "not_installed",
                    None => "conflict",
                }
            }
            Ok(_) => "conflict",
            Err(_) => "not_installed",
        };
    }

    if dir_in_path {
        "installed"
    } else {
        "not_installed"
    }
}

fn inspect_cli_install_state(
    install_dir: &Path,
    install_bin: &Path,
    bundled: Option<&BundledCli>,
) -> &'static str {
    #[cfg(windows)]
    {
        let dir_in_path = is_windows_user_path_contains(install_dir) || is_dir_in_path(install_dir);
        inspect_windows_install_state(install_bin, bundled, dir_in_path)
    }
    #[cfg(not(windows))]
    {
        let _ = install_dir;
        let bundled_path = bundled.map(BundledCli::path);
        match fs::symlink_metadata(install_bin) {
            Ok(meta) if meta.file_type().is_symlink() => {
                let Some(resolved) = resolve_symlink_target(install_bin) else {
                    return "conflict";
                };
                if is_managed_collate_target(&resolved, bundled_path) {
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
    let bundled = resolve_bundled_cli();
    let (install_dir, install_bin) = default_install_location_for(bundled.as_ref());
    let install_state = inspect_cli_install_state(&install_dir, &install_bin, bundled.as_ref());
    let installed = install_state == "installed";
    let in_path = is_dir_in_path(&install_dir) || is_collate_on_path();

    CliInstallStatus {
        installed,
        install_state: install_state.to_string(),
        bundled_available: bundled.is_some(),
        bundled_path: bundled.map(|b| b.path().to_string_lossy().into_owned()),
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
    #[cfg(windows)]
    {
        env::split_paths(&path_var)
            .any(|dir| dir.join("collate.exe").is_file() || dir.join("collate.cmd").is_file())
    }
    #[cfg(not(windows))]
    {
        let bin = cli_binary_name();
        env::split_paths(&path_var).any(|dir| dir.join(bin).is_file())
    }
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
            "[Console]::OutputEncoding = New-Object System.Text.UTF8Encoding($false); [Environment]::GetEnvironmentVariable('Path','User')",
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
    let script = format!(
        "[Console]::OutputEncoding = New-Object System.Text.UTF8Encoding($false); $t='{dir_str}'; {norm_fn}{body}"
    );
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
    let bundled = resolve_bundled_cli().ok_or_else(|| {
        AppError::i18n(
            "NOT_FOUND",
            "cli.bundledNotFound",
            "Bundled `collate` binary was not found alongside Collate Desktop",
        )
    })?;
    let (install_dir, install_bin) = default_install_location_for(Some(&bundled));

    #[cfg(unix)]
    install_symlink_at(bundled.path(), &install_bin)?;

    #[cfg(windows)]
    {
        if let BundledCli::SelfExecutable(self_exe) = &bundled {
            install_windows_shim_at(self_exe, &install_bin)?;
        }
        update_windows_user_path(&install_dir, true)?;
    }

    let _ = install_dir;
    Ok(cli_status())
}

pub fn cli_uninstall() -> Result<CliInstallStatus, AppError> {
    let bundled = resolve_bundled_cli();
    let (install_dir, install_bin) = default_install_location_for(bundled.as_ref());

    #[cfg(unix)]
    uninstall_symlink_at(&install_bin, bundled.as_ref().map(BundledCli::path))?;

    #[cfg(windows)]
    {
        if matches!(bundled, Some(BundledCli::SelfExecutable(_))) {
            uninstall_windows_shim_at(&install_bin)?;
        }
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
        let bundled_cli = BundledCli::Dedicated(bundled.clone());
        fs::create_dir_all(bundled.parent().unwrap()).unwrap();
        fs::write(&bundled, "#!/bin/sh\nexit 0\n").unwrap();
        let link = dir.path().join("bin").join("collate");
        let bin_dir = link.parent().unwrap();

        assert_eq!(
            inspect_cli_install_state(bin_dir, &link, Some(&bundled_cli)),
            "not_installed"
        );

        install_symlink_at(&bundled, &link).unwrap();
        assert_eq!(
            inspect_cli_install_state(bin_dir, &link, Some(&bundled_cli)),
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
            inspect_cli_install_state(bin_dir, &link, Some(&bundled_cli)),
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
            inspect_cli_install_state(bin_dir, &link, Some(&bundled_cli)),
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
    fn bundled_cli_resolution_prefers_isolated_subdirs_and_falls_back_to_self() {
        let dir = tempfile::tempdir().unwrap();
        let bin = cli_binary_name();

        // 1. 仅存在桌面端 `Collate.app/Contents/MacOS/Collate` 时回退到自身（单文件模式自带 CLI/MCP/Hook）。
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
        assert_eq!(
            resolve_bundled_cli_path_from(&app_exe),
            Some(canonicalize_clean(&app_exe))
        );

        // 2. 注入 macOS 独立子目录 `Contents/Resources/bin/collate` 后必须优先命中独立 CLI。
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

        // 3. Windows 绿色单文件 `portable/Collate.exe` 回退到自身；若存在 `<installDir>/bin/collate.exe` 则优先命中独立控制台 CLI。
        let win_exe = dir.path().join("portable").join(if cfg!(windows) {
            "Collate.exe"
        } else {
            "Collate"
        });
        fs::create_dir_all(win_exe.parent().unwrap()).unwrap();
        fs::write(&win_exe, "gui-binary").unwrap();
        assert_eq!(
            resolve_bundled_cli_path_from(&win_exe),
            Some(canonicalize_clean(&win_exe))
        );
        let sub_cli = dir.path().join("portable").join("bin").join(bin);
        fs::create_dir_all(sub_cli.parent().unwrap()).unwrap();
        fs::write(&sub_cli, "cli-binary").unwrap();
        assert_eq!(
            resolve_bundled_cli_path_from(&win_exe),
            Some(canonicalize_clean(&sub_cli))
        );

        // 4. 开发态无独立 `target/cli` 时回退自身，存在 `target/cli/debug/collate(.exe)` 时优先命中独立 CLI。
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
        assert_eq!(
            resolve_bundled_cli_path_from(&dev_exe),
            Some(canonicalize_clean(&dev_exe))
        );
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

    #[test]
    fn windows_portable_install_uses_managed_cmd_shim_and_never_exposes_shared_dir() {
        let dir = tempfile::tempdir().unwrap();
        let managed_bin = dir.path().join("AppData/Local/Programs/Collate/bin");
        let downloads_exe = dir.path().join("Downloads/Collate.exe");
        fs::create_dir_all(downloads_exe.parent().unwrap()).unwrap();
        fs::write(&downloads_exe, "portable-gui").unwrap();

        let self_bundled = BundledCli::SelfExecutable(downloads_exe.clone());
        let (install_dir, install_bin) =
            windows_install_location_for(Some(&self_bundled), &managed_bin);
        assert_eq!(install_dir, managed_bin);
        assert_eq!(install_bin, managed_bin.join("collate.cmd"));
        assert_ne!(install_dir, downloads_exe.parent().unwrap());

        // 独立伴随 CLI（NSIS `<installDir>/bin/collate.exe`）继续使用自身受控 bin 目录。
        let nsis_cli = dir.path().join("Programs/Collate/bin/collate.exe");
        let dedicated = BundledCli::Dedicated(nsis_cli.clone());
        let (ded_dir, ded_bin) = windows_install_location_for(Some(&dedicated), &managed_bin);
        assert_eq!(ded_dir, nsis_cli.parent().unwrap());
        assert_eq!(ded_bin, nsis_cli);

        // 垫片读写、特殊字符 `%` 转义与状态检测全闭环。
        let percent_shim =
            render_windows_cmd_shim(Path::new(r"\\?\C:\Users\100% Dev\Downloads\Collate.exe"));
        assert!(percent_shim.contains(WINDOWS_SHIM_MARKER));
        assert!(percent_shim.contains("setlocal DisableDelayedExpansion"));
        assert!(percent_shim.contains("set \"COLLATE_FORCE_CLI=1\""));
        assert!(percent_shim.contains(r#""C:\Users\100%% Dev\Downloads\Collate.exe" %*"#));
        assert!(!percent_shim.contains("chcp.com"));

        // 含中文/非 ASCII 路径且无 8.3 短路径时，必须生成 UTF-8 代码页切换与恢复包装，且仍可反解析。
        let non_ascii_shim =
            render_windows_cmd_shim(Path::new(r"\\?\D:\不存在的中文工具目录\Collate.exe"));
        assert!(non_ascii_shim.contains(WINDOWS_SHIM_MARKER));
        assert!(non_ascii_shim.contains("chcp.com\" 65001 >nul 2>&1"));
        assert!(non_ascii_shim.contains("if defined _COLLATE_CP"));
        assert!(non_ascii_shim.contains(r#""D:\不存在的中文工具目录\Collate.exe" %*"#));

        // 真实落盘的中文路径垫片必须能反解析到同一可执行文件，且状态检测返回 installed。
        let cn_exe = dir.path().join("中文目录").join("Collate.exe");
        fs::create_dir_all(cn_exe.parent().unwrap()).unwrap();
        fs::write(&cn_exe, "portable-gui-cn").unwrap();
        let cn_shim = managed_bin.join("collate-cn.cmd");
        install_windows_shim_at(&cn_exe, &cn_shim).unwrap();
        let parsed_cn = parse_managed_windows_cmd_shim_target(&cn_shim).unwrap();
        assert!(parsed_cn.is_file());
        assert!(is_same_executable(&parsed_cn, &cn_exe));
        let cn_raw = fs::read_to_string(&cn_shim).unwrap();
        assert!(cn_raw.is_ascii() || cn_raw.contains("chcp.com\" 65001 >nul 2>&1"));
        let cn_bundled = BundledCli::SelfExecutable(cn_exe);
        assert_eq!(
            inspect_windows_install_state(&cn_shim, Some(&cn_bundled), true),
            "installed"
        );
        uninstall_windows_shim_at(&cn_shim).unwrap();
        assert!(!cn_shim.exists());

        assert_eq!(
            inspect_windows_install_state(&install_bin, Some(&self_bundled), false),
            "not_installed"
        );
        install_windows_shim_at(&downloads_exe, &install_bin).unwrap();
        assert_eq!(
            parse_managed_windows_cmd_shim_target(&install_bin),
            Some(downloads_exe.clone())
        );
        assert_eq!(
            inspect_windows_install_state(&install_bin, Some(&self_bundled), false),
            "not_installed"
        );
        assert_eq!(
            inspect_windows_install_state(&install_bin, Some(&self_bundled), true),
            "installed"
        );

        // 重复安装原子更新，卸载干净移除。
        install_windows_shim_at(&downloads_exe, &install_bin).unwrap();
        uninstall_windows_shim_at(&install_bin).unwrap();
        assert!(!install_bin.exists());

        // 第三方同名 `collate.cmd` 必须上报 conflict，绝不覆盖或误删。
        fs::write(&install_bin, "@echo off\r\necho custom\r\n").unwrap();
        assert_eq!(
            inspect_windows_install_state(&install_bin, Some(&self_bundled), true),
            "conflict"
        );
        assert!(install_windows_shim_at(&downloads_exe, &install_bin).is_err());
        assert!(uninstall_windows_shim_at(&install_bin).is_err());
        assert_eq!(
            fs::read_to_string(&install_bin).unwrap(),
            "@echo off\r\necho custom\r\n"
        );
    }
}
