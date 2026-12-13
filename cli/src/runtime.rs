use collate_core::{
    data_dir::resolve_data_root,
    error::AppError,
    git::Git,
    store::OpenMode,
    util::{digest, display_path, raw},
};
use collate_engine::{
    core_bridge::CoreHandle,
    credentials::{CredentialVault, ProfileCredentialService},
    executor::Executor,
    i18n::{AiLanguagePref, resolve_system_locale, set_desktop_locale},
    skills::SkillStore,
};
use serde_json::json;
use std::{
    path::{Path, PathBuf},
    sync::Arc,
};

pub struct CliRuntime {
    pub data_root: PathBuf,
    pub core: CoreHandle,
    pub credentials: Arc<ProfileCredentialService>,
    pub skills: Arc<SkillStore>,
    pub executor: Arc<Executor>,
}

impl CliRuntime {
    pub fn open() -> Result<Self, AppError> {
        let data_root = resolve_data_root()?;
        Self::open_at(data_root)
    }

    pub fn open_at(data_root: PathBuf) -> Result<Self, AppError> {
        let loc = resolve_system_locale();
        set_desktop_locale(loc, AiLanguagePref::Ui);
        let core = CoreHandle::open_with_mode(&data_root, OpenMode::Cli)?;
        let credentials = Arc::new(ProfileCredentialService::new(
            core.clone(),
            CredentialVault::new(data_root.join("secrets")),
        ));
        let skills = Arc::new(SkillStore::new(data_root.clone()));
        let executor = Arc::new(Executor::new(
            core.clone(),
            Arc::clone(&credentials),
            Arc::clone(&skills),
            Arc::new(|_| {}),
            Arc::new(|_| {}),
        ));
        Ok(Self {
            data_root,
            core,
            credentials,
            skills,
            executor,
        })
    }

    pub async fn resolve_repo_for_path(
        &self,
        path: &Path,
    ) -> Result<ResolvedWorkspaceRepo, AppError> {
        let raw_path = path.to_string_lossy().to_string();
        let val = self
            .core
            .call("workspace.resolveForPath", json!({ "path": raw_path }))
            .await?;
        Ok(ResolvedWorkspaceRepo {
            workspace_id: val["workspaceId"].as_str().unwrap_or("").to_string(),
            repo_id: val["repoId"].as_str().unwrap_or("").to_string(),
            origin: val["origin"].as_str().unwrap_or("cli").to_string(),
            repo_root: PathBuf::from(val["repoRoot"].as_str().unwrap_or("")),
            worktree_identity: val["worktreeIdentity"].as_str().unwrap_or("").to_string(),
            common_dir_identity: val["commonDirIdentity"].as_str().unwrap_or("").to_string(),
        })
    }

    pub fn locate_git(&self) -> Result<Git, AppError> {
        let custom = self
            .core
            .git_executable()
            .map(|p| p.to_string_lossy().into_owned());
        Git::locate(custom.as_deref())
    }

    /// 优先使用桌面端在 SQLite 中配置的自定义 `gitPath` 探测仓库信息，兼容未把 Git 加入系统 PATH 的环境。
    pub fn probe_git_repo(&self, path: &Path) -> Result<FastGitRepoInfo, AppError> {
        let git = self.locate_git()?;
        probe_git_repo_with_git(path, git)
    }
}

#[derive(Debug, Clone)]
pub struct ResolvedWorkspaceRepo {
    pub workspace_id: String,
    pub repo_id: String,
    pub origin: String,
    pub repo_root: PathBuf,
    pub worktree_identity: String,
    pub common_dir_identity: String,
}

/// 零 SQLite 开销快速识别仓库根与 `common_dir_identity`（供 `PostToolUse` <5ms 轻打标使用）。
pub struct FastGitRepoInfo {
    pub repo_root: PathBuf,
    pub git_dir: PathBuf,
    pub common_dir_identity: String,
    pub display_root: String,
    pub git: Git,
}

pub fn probe_git_repo_with_git(path: &Path, git: Git) -> Result<FastGitRepoInfo, AppError> {
    let probe = if path.is_file() {
        path.parent().unwrap_or(path)
    } else {
        path
    };
    let canonical = probe.canonicalize()?;
    let (paths, _) = git.identity(&canonical)?;
    let common_dir_identity = digest(&raw(paths.common_dir.as_os_str()));
    let display_root = display_path(&paths.root);
    Ok(FastGitRepoInfo {
        repo_root: paths.root,
        git_dir: paths.git_dir,
        common_dir_identity,
        display_root,
        git,
    })
}

pub fn probe_git_repo_fast(path: &Path) -> Result<FastGitRepoInfo, AppError> {
    let git = Git::locate(None)?;
    probe_git_repo_with_git(path, git)
}

pub fn resolve_target_dir(path: Option<&Path>) -> PathBuf {
    match path {
        Some(p) if !p.as_os_str().is_empty() => p.to_path_buf(),
        _ => std::env::current_dir().unwrap_or_else(|_| PathBuf::from(".")),
    }
}
