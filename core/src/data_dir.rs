use crate::error::{AppError, Result};
use std::path::PathBuf;

/// Collate 桌面端与无头 CLI 共享的应用标识符（与 `src-tauri/tauri.conf.json` 中的 `identifier` 严格一致）。
pub const APP_IDENTIFIER: &str = "app.collate.review";

/// 解析缺省的应用数据目录（不读 `COLLATE_DATA_DIR` 环境变量），保证与 Tauri v2 `app_data_dir()` 字节一致：
/// - macOS: `$HOME/Library/Application Support/app.collate.review`
/// - Windows: `%APPDATA%\app.collate.review` (`FOLDERID_RoamingAppData`)
/// - Linux: `$XDG_DATA_HOME/app.collate.review` 或 `$HOME/.local/share/app.collate.review`
pub fn resolve_default_data_root() -> Result<PathBuf> {
    let base = dirs::data_dir().ok_or_else(|| {
        AppError::i18n(
            "INTERNAL_ERROR",
            "storage.dataDirUnavailable",
            "无法解析系统应用数据目录，请通过 COLLATE_DATA_DIR 显式指定",
        )
    })?;
    Ok(base.join(APP_IDENTIFIER))
}

/// 解析权威应用数据目录：优先使用 `COLLATE_DATA_DIR` 环境变量，缺省回退至系统默认数据目录。
pub fn resolve_data_root() -> Result<PathBuf> {
    if let Ok(override_dir) = std::env::var("COLLATE_DATA_DIR") {
        let trimmed = override_dir.trim();
        if !trimmed.is_empty() {
            return Ok(PathBuf::from(trimmed));
        }
    }
    resolve_default_data_root()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn default_data_root_ends_with_app_identifier() {
        let root = resolve_default_data_root().expect("default data root");
        assert!(root.is_absolute(), "expected absolute path: {root:?}");
        assert_eq!(
            root.file_name().and_then(|s| s.to_str()),
            Some(APP_IDENTIFIER)
        );
    }
}
