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
use serde_json::{Value, json};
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

    /// 按任意工作空间目录或 Git 仓库路径解析归属工作空间与仓库列表（若不存在则创建 `origin='cli'` 工作空间）。
    pub async fn resolve_workspace_for_path(
        &self,
        path: &Path,
    ) -> Result<ResolvedWorkspaceTarget, AppError> {
        let raw_path = path.to_string_lossy().to_string();
        let val = self
            .core
            .call("workspace.resolveForPath", json!({ "path": raw_path }))
            .await?;
        let repositories = val["repositories"]
            .as_array()
            .map(|arr| {
                arr.iter()
                    .filter_map(|item| {
                        Some(ResolvedRepoEntry {
                            id: item.get("id")?.as_str()?.to_string(),
                            display_name: item
                                .get("displayName")
                                .and_then(Value::as_str)
                                .unwrap_or("")
                                .to_string(),
                            root_display_path: item
                                .get("rootDisplayPath")
                                .and_then(Value::as_str)
                                .unwrap_or("")
                                .to_string(),
                            common_dir_identity: item
                                .get("commonDirIdentity")
                                .and_then(Value::as_str)
                                .unwrap_or("")
                                .to_string(),
                        })
                    })
                    .collect()
            })
            .unwrap_or_default();
        Ok(ResolvedWorkspaceTarget {
            workspace_id: val["workspaceId"].as_str().unwrap_or("").to_string(),
            workspace_root: PathBuf::from(val["workspaceRoot"].as_str().unwrap_or("")),
            workspace_name: val["workspaceName"].as_str().unwrap_or("").to_string(),
            origin: val["origin"].as_str().unwrap_or("cli").to_string(),
            created: val["created"].as_bool().unwrap_or(false),
            kind: val["kind"].as_str().unwrap_or("folder").to_string(),
            focused_repo_id: val["repoId"].as_str().map(String::from),
            focused_repo_root: val["repoRoot"].as_str().map(PathBuf::from),
            focused_worktree_identity: val["worktreeIdentity"].as_str().map(String::from),
            focused_common_dir_identity: val["commonDirIdentity"].as_str().map(String::from),
            subpath: val["subpath"].as_str().map(String::from),
            repositories,
        })
    }

    pub async fn resolve_repo_for_path(
        &self,
        path: &Path,
    ) -> Result<ResolvedWorkspaceRepo, AppError> {
        let target = self.resolve_workspace_for_path(path).await?;
        let (Some(repo_id), Some(repo_root), Some(wt), Some(common)) = (
            target.focused_repo_id,
            target.focused_repo_root,
            target.focused_worktree_identity,
            target.focused_common_dir_identity,
        ) else {
            return Err(AppError::i18n(
                "NOT_A_REPOSITORY",
                "git.notRepository",
                "所选路径不是有效的 Git 仓库",
            ));
        };
        Ok(ResolvedWorkspaceRepo {
            workspace_id: target.workspace_id,
            repo_id,
            origin: target.origin,
            repo_root,
            worktree_identity: wt,
            common_dir_identity: common,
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
pub struct ResolvedRepoEntry {
    pub id: String,
    pub display_name: String,
    pub root_display_path: String,
    pub common_dir_identity: String,
}

#[derive(Debug, Clone)]
pub struct ResolvedWorkspaceTarget {
    pub workspace_id: String,
    pub workspace_root: PathBuf,
    pub workspace_name: String,
    pub origin: String,
    pub created: bool,
    pub kind: String,
    pub focused_repo_id: Option<String>,
    pub focused_repo_root: Option<PathBuf>,
    pub focused_worktree_identity: Option<String>,
    pub focused_common_dir_identity: Option<String>,
    pub subpath: Option<String>,
    pub repositories: Vec<ResolvedRepoEntry>,
}

impl ResolvedWorkspaceTarget {
    /// 返回本次目标对应的仓库集合：聚焦单个子仓时仅返回该仓；命中工作空间内非 Git 子目录时返回空；
    /// 否则返回工作空间内全部已发现仓库。
    pub fn target_repositories(&self) -> Vec<&ResolvedRepoEntry> {
        if let Some(ref rid) = self.focused_repo_id {
            self.repositories.iter().filter(|r| &r.id == rid).collect()
        } else if self.subpath.is_some() {
            Vec::new()
        } else {
            self.repositories.iter().collect()
        }
    }

    /// 返回加载项目 `.collate.toml` 的目录（聚焦单仓时优先该仓库根，否则工作空间根）。
    pub fn config_dir(&self) -> &Path {
        self.focused_repo_root
            .as_deref()
            .unwrap_or(&self.workspace_root)
    }

    pub fn to_summary_json(&self) -> Value {
        json!({
            "id": self.workspace_id,
            "name": self.workspace_name,
            "root": display_path(&self.workspace_root),
            "origin": self.origin,
            "created": self.created,
            "kind": self.kind,
            "focusedRepoId": self.focused_repo_id,
            "subpath": self.subpath,
            "repositories": self.repositories.iter().map(|r| json!({
                "id": r.id,
                "name": r.display_name,
                "root": r.root_display_path,
            })).collect::<Vec<_>>(),
        })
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

#[derive(Debug, Clone)]
pub struct PreparedReviewSpecs {
    pub scope_label: String,
    pub repositories: Vec<Value>,
    pub skip_empty_repos: bool,
    pub is_codebase: bool,
}

/// 根据工作空间形态（单仓 / 多仓父目录 / 无 Git 文件夹）与审查参数统一构建 `HeadlessReviewRequest.repositories`。
#[allow(clippy::too_many_arguments)]
pub fn prepare_review_specs(
    runtime: &CliRuntime,
    target: &ResolvedWorkspaceTarget,
    scope: &str,
    base_ref: Option<&str>,
    rev: Option<&str>,
    include_working: bool,
    include_untracked: bool,
    only_paths: &[String],
    exclusions: &[String],
) -> Result<PreparedReviewSpecs, String> {
    let target_repos = target.target_repositories();

    if let Some(base) = base_ref {
        if target_repos.is_empty() {
            return Err(
                "Plain folder workspace has no Git repository; branch range review (`base`) requires a Git repository."
                    .to_string(),
            );
        }
        let routed = partition_repo_only_paths(target, &target_repos, only_paths)?;
        let specs: Vec<Value> = routed
            .iter()
            .map(|(r, paths)| {
                let mut obj = json!({
                    "repoId": r.id,
                    "targetKind": "range",
                    "baseRef": base,
                    "includeWorking": include_working,
                    "includeUntracked": include_untracked,
                    "exclusions": exclusions,
                });
                if !paths.is_empty() {
                    obj["onlyPaths"] = json!(paths);
                }
                obj
            })
            .collect();
        return Ok(PreparedReviewSpecs {
            scope_label: format!("range:{base}"),
            repositories: specs,
            skip_empty_repos: routed.len() > 1,
            is_codebase: false,
        });
    }

    let auto_folder_codebase =
        target_repos.is_empty() && matches!(scope, "uncommitted" | "working-tree");
    if scope == "codebase" || auto_folder_codebase {
        if target_repos.is_empty() {
            let paths: Vec<String> = if !only_paths.is_empty() {
                if let Some(ref sub) = target.subpath {
                    only_paths
                        .iter()
                        .map(|p| {
                            let clean = p.trim_matches('/');
                            if clean.is_empty() {
                                sub.clone()
                            } else if clean == sub || clean.starts_with(&format!("{sub}/")) {
                                clean.to_string()
                            } else {
                                format!("{sub}/{clean}")
                            }
                        })
                        .collect()
                } else {
                    only_paths.to_vec()
                }
            } else if let Some(ref sub) = target.subpath {
                vec![sub.clone()]
            } else {
                Vec::new()
            };
            return Ok(PreparedReviewSpecs {
                scope_label: "codebase".to_string(),
                repositories: vec![json!({
                    "repoId": target.workspace_id,
                    "targetKind": "workspace",
                    "source": "working",
                    "paths": paths,
                })],
                skip_empty_repos: false,
                is_codebase: true,
            });
        }
        let routed = partition_repo_only_paths(target, &target_repos, only_paths)?;
        let specs: Vec<Value> = routed
            .iter()
            .map(|(r, paths)| {
                json!({
                    "repoId": r.id,
                    "targetKind": "repository",
                    "source": "working",
                    "includeUntracked": include_untracked,
                    "paths": paths,
                })
            })
            .collect();
        return Ok(PreparedReviewSpecs {
            scope_label: "codebase".to_string(),
            repositories: specs,
            skip_empty_repos: false,
            is_codebase: true,
        });
    }

    if scope == "staged" {
        if target_repos.is_empty() {
            return Err(
                "Plain folder workspace has no Git repository; use scope=\"codebase\" (or omit scope)."
                    .to_string(),
            );
        }
        if !only_paths.is_empty() {
            return Err(
                "`files` filter is only supported with uncommitted, range (`base`), or codebase scope (not staged)."
                    .to_string(),
            );
        }
        let specs: Vec<Value> = target_repos
            .iter()
            .map(|r| {
                json!({
                    "repoId": r.id,
                    "exclusions": exclusions,
                })
            })
            .collect();
        return Ok(PreparedReviewSpecs {
            scope_label: "staged".to_string(),
            repositories: specs,
            skip_empty_repos: target_repos.len() > 1,
            is_codebase: false,
        });
    }

    if scope == "commit" {
        if target_repos.is_empty() {
            return Err(
                "Plain folder workspace has no Git repository; commit review requires a Git repository."
                    .to_string(),
            );
        }
        if target_repos.len() > 1 {
            return Err(
                "Commit review targets a single Git repository; pass the specific sub-repository path."
                    .to_string(),
            );
        }
        if !only_paths.is_empty() {
            return Err("`files` filter is not supported with scope=\"commit\".".to_string());
        }
        let repo = target_repos[0];
        let git = runtime.locate_git().map_err(|e| e.message)?;
        let rev_expr = rev.unwrap_or("HEAD");
        let commit_oid = git
            .resolve_commit_oid(Path::new(&repo.root_display_path), rev_expr)
            .map_err(|e| format!("Failed to resolve commit {rev_expr}: {}", e.message))?;
        return Ok(PreparedReviewSpecs {
            scope_label: format!("commit:{}", &commit_oid[..commit_oid.len().min(8)]),
            repositories: vec![json!({
                "repoId": repo.id,
                "targetKind": "commit",
                "commitOid": commit_oid,
                "exclusions": exclusions,
            })],
            skip_empty_repos: false,
            is_codebase: false,
        });
    }

    // Default: uncommitted / working-tree across target repo(s).
    let routed = partition_repo_only_paths(target, &target_repos, only_paths)?;
    let specs: Vec<Value> = routed
        .iter()
        .map(|(r, paths)| {
            let mut obj = json!({
                "repoId": r.id,
                "targetKind": "working-tree",
                "includeUntracked": include_untracked,
                "exclusions": exclusions,
            });
            if !paths.is_empty() {
                obj["onlyPaths"] = json!(paths);
            }
            obj
        })
        .collect();
    Ok(PreparedReviewSpecs {
        scope_label: "uncommitted".to_string(),
        repositories: specs,
        skip_empty_repos: routed.len() > 1,
        is_codebase: false,
    })
}

fn repo_relative_prefix(workspace_root: &Path, repo_root_display: &str) -> Option<String> {
    let ws_canon = workspace_root
        .canonicalize()
        .unwrap_or_else(|_| workspace_root.to_path_buf());
    let repo_path = Path::new(repo_root_display);
    let repo_canon = repo_path
        .canonicalize()
        .unwrap_or_else(|_| repo_path.to_path_buf());
    let rel = repo_canon
        .strip_prefix(&ws_canon)
        .or_else(|_| repo_path.strip_prefix(workspace_root))
        .ok()?;
    let norm = rel
        .to_string_lossy()
        .replace('\\', "/")
        .trim_matches('/')
        .to_string();
    if norm.is_empty() { None } else { Some(norm) }
}

/// 比较工作空间相对路径 `clean` 与子仓相对前缀 `prefix`：
/// - `Some(None)`：`clean` 等于 `prefix`、或 `clean` 是 `prefix` 的祖先目录（如 `packages` 覆盖 `packages/repo-a`），命中整个子仓；
/// - `Some(Some(rest))`：`clean` 位于 `prefix` 之下（如 `repo-a/src/lib.rs` -> `src/lib.rs`），命中子仓内相对路径；
/// - `None`：两者不相交。
fn strip_subrepo_prefix<'a>(clean: &'a str, prefix: &str) -> Option<Option<&'a str>> {
    let eq = |a: &str, b: &str| {
        if cfg!(any(windows, target_os = "macos")) {
            a.eq_ignore_ascii_case(b)
        } else {
            a == b
        }
    };
    if eq(clean, prefix) {
        return Some(None);
    }
    if clean.len() > prefix.len()
        && clean
            .get(..prefix.len())
            .is_some_and(|head| eq(head, prefix))
        && clean.as_bytes().get(prefix.len()) == Some(&b'/')
    {
        let rest = clean[prefix.len() + 1..].trim_matches('/');
        return if rest.is_empty() {
            Some(None)
        } else {
            Some(Some(rest))
        };
    }
    // 祖先目录前缀（如工作空间含 `packages/repo-a`，传入 `files=["packages"]`）：覆盖整个子仓。
    if prefix.len() > clean.len()
        && prefix
            .get(..clean.len())
            .is_some_and(|head| eq(head, clean))
        && prefix.as_bytes().get(clean.len()) == Some(&b'/')
    {
        return Some(None);
    }
    None
}

/// 按子仓相对目录剥离并分发 `only_paths`：
/// - 聚焦单仓时：兼容仓库相对路径与工作空间相对路径（若路径不在当前仓内但命中自身子仓前缀则自动剥离；
///   若命中同工作空间兄弟仓前缀则报错，避免误筛出零文件返回假绿 PASS）；
/// - 未聚焦单仓（工作空间根 / 多仓父目录）时：严格按子仓前缀或祖先目录路由；
///   任何未命中子仓（且不存在根仓兜底）的路径均直接返回明确错误，杜绝零文件静默 PASS。
fn partition_repo_only_paths<'a>(
    target: &ResolvedWorkspaceTarget,
    target_repos: &[&'a ResolvedRepoEntry],
    only_paths: &[String],
) -> Result<Vec<(&'a ResolvedRepoEntry, Vec<String>)>, String> {
    let cleaned: Vec<&str> = only_paths
        .iter()
        .map(|s| s.trim_matches('/'))
        .filter(|s| !s.is_empty())
        .collect();
    if cleaned.is_empty() {
        return Ok(target_repos.iter().map(|r| (*r, Vec::new())).collect());
    }

    if target.focused_repo_id.is_some() {
        let Some(repo) = target_repos.first().copied() else {
            return Ok(Vec::new());
        };
        let self_prefix = repo_relative_prefix(&target.workspace_root, &repo.root_display_path);
        let Some(ref sp) = self_prefix else {
            return Ok(vec![(
                repo,
                cleaned.into_iter().map(String::from).collect(),
            )]);
        };
        let sibling_prefixes: Vec<String> = target
            .repositories
            .iter()
            .filter(|other| other.id != repo.id)
            .filter_map(|other| {
                repo_relative_prefix(&target.workspace_root, &other.root_display_path)
            })
            .collect();
        let repo_root = Path::new(&repo.root_display_path);
        let mut whole = false;
        let mut rels: Vec<String> = Vec::new();
        for clean in cleaned {
            if repo_root.join(clean).exists() {
                let s = clean.to_string();
                if !rels.contains(&s) {
                    rels.push(s);
                }
                continue;
            }
            if let Some(stripped) = strip_subrepo_prefix(clean, sp) {
                match stripped {
                    None => whole = true,
                    Some(rel) => {
                        let s = rel.to_string();
                        if !rels.contains(&s) {
                            rels.push(s);
                        }
                    }
                }
            } else if let Some(sib) = sibling_prefixes
                .iter()
                .find(|sib| strip_subrepo_prefix(clean, sib).is_some())
            {
                return Err(format!(
                    "`files` entry \"{clean}\" targets sibling repository \"{sib}\", which is outside the focused repository \"{sp}\". Pass the workspace root in `path` or target \"{sib}\" directly."
                ));
            } else {
                let s = clean.to_string();
                if !rels.contains(&s) {
                    rels.push(s);
                }
            }
        }
        return Ok(vec![(repo, if whole { Vec::new() } else { rels })]);
    }

    let prefixes: Vec<Option<String>> = target_repos
        .iter()
        .map(|r| repo_relative_prefix(&target.workspace_root, &r.root_display_path))
        .collect();
    if prefixes.iter().all(Option::is_none) {
        return Ok(target_repos
            .iter()
            .map(|r| (*r, cleaned.iter().map(|s| (*s).to_string()).collect()))
            .collect());
    }

    let root_repo_indices: Vec<usize> = prefixes
        .iter()
        .enumerate()
        .filter_map(|(idx, p)| p.is_none().then_some(idx))
        .collect();
    let mut per_repo: Vec<(bool, Vec<String>)> = vec![(false, Vec::new()); target_repos.len()];
    let mut unmatched: Vec<String> = Vec::new();

    for clean in cleaned {
        let mut matched_this = false;
        for (idx, prefix_opt) in prefixes.iter().enumerate() {
            let Some(prefix) = prefix_opt.as_deref() else {
                continue;
            };
            if let Some(stripped) = strip_subrepo_prefix(clean, prefix) {
                matched_this = true;
                match stripped {
                    None => per_repo[idx].0 = true,
                    Some(rel) => {
                        let rel_str = rel.to_string();
                        if !per_repo[idx].1.contains(&rel_str) {
                            per_repo[idx].1.push(rel_str);
                        }
                    }
                }
            }
        }
        if !matched_this {
            if !root_repo_indices.is_empty() {
                for &idx in &root_repo_indices {
                    let s = clean.to_string();
                    if !per_repo[idx].1.contains(&s) {
                        per_repo[idx].1.push(s);
                    }
                }
            } else {
                unmatched.push(clean.to_string());
            }
        }
    }

    if !unmatched.is_empty() {
        let available: Vec<&str> = prefixes.iter().flatten().map(String::as_str).collect();
        let example = available.first().copied().unwrap_or("<repo>");
        return Err(format!(
            "`files` filter ({}) did not match any repository prefix in workspace \"{}\" (available sub-repository prefixes: {}). Prefix each path with its sub-repository directory (e.g. `{example}/...`), or pass a specific sub-repository in `path`.",
            unmatched.join(", "),
            target.workspace_name,
            available.join(", "),
        ));
    }

    Ok(target_repos
        .iter()
        .enumerate()
        .filter_map(|(idx, r)| {
            let (whole, rels) = &per_repo[idx];
            if *whole {
                Some((*r, Vec::new()))
            } else if !rels.is_empty() {
                Some((*r, rels.clone()))
            } else {
                None
            }
        })
        .collect())
}

/// 规范化目标目录并拒绝文件系统根目录、用户主目录及系统顶级目录，防止误把敏感宽根目录建为工作空间。
pub fn canonicalize_safe_target_dir(raw_path: &Path) -> Result<PathBuf, String> {
    if raw_path.as_os_str().is_empty() {
        return Err("Target path must not be empty.".to_string());
    }
    let probe = if raw_path.is_file() {
        raw_path.parent().unwrap_or(raw_path)
    } else {
        raw_path
    };
    let canonical = probe
        .canonicalize()
        .map_err(|e| format!("Invalid target path \"{}\": {e}", raw_path.display()))?;
    if !canonical.is_dir() {
        return Err(format!(
            "Target path \"{}\" is not a directory.",
            display_path(&canonical)
        ));
    }
    if is_dangerous_broad_root(&canonical) {
        return Err(format!(
            "Refusing to target broad system or home root directory \"{}\". Pass a specific project or workspace folder.",
            display_path(&canonical)
        ));
    }
    Ok(canonical)
}

/// 判断规范化路径是否为文件系统根、用户家目录或操作系统顶级系统目录。
pub fn is_dangerous_broad_root(canonical: &Path) -> bool {
    if canonical.parent().is_none() {
        return true;
    }
    if let Some(home) = dirs::home_dir().and_then(|h| h.canonicalize().ok())
        && canonical == home
    {
        return true;
    }
    let display = display_path(canonical);
    let trimmed = display.trim_end_matches(['/', '\\']);
    #[cfg(windows)]
    {
        let lower = trimmed.to_ascii_lowercase();
        if matches!(
            lower.as_str(),
            "c:\\users"
                | "c:\\windows"
                | "c:\\program files"
                | "c:\\program files (x86)"
                | "c:\\programdata"
        ) {
            return true;
        }
    }
    #[cfg(not(windows))]
    {
        if matches!(
            trimmed,
            "" | "/Users"
                | "/home"
                | "/etc"
                | "/private/etc"
                | "/var"
                | "/private/var"
                | "/usr"
                | "/System"
                | "/Library"
                | "/bin"
                | "/sbin"
                | "/tmp"
                | "/private/tmp"
        ) {
            return true;
        }
    }
    false
}

/// 按路径组件严格判断 `candidate` 是否位于 `root` 之下（免疫字符串前缀绕过 CVE-2025-53110）。
pub fn path_is_within(candidate: &Path, root: &Path) -> bool {
    candidate.starts_with(root)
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

#[cfg(test)]
mod tests {
    use super::*;
    use std::fs;

    fn make_mixed_workspace_target(root: &Path, subpath: Option<&str>) -> ResolvedWorkspaceTarget {
        let repo_a = root.join("repo-a");
        let repo_b = root.join("repo-b");
        ResolvedWorkspaceTarget {
            workspace_id: "ws-mixed".to_string(),
            workspace_root: root.to_path_buf(),
            workspace_name: "mixed".to_string(),
            origin: "user".to_string(),
            created: false,
            kind: if subpath.is_some() {
                "folder".to_string()
            } else {
                "multi-repo".to_string()
            },
            focused_repo_id: None,
            focused_repo_root: None,
            focused_worktree_identity: None,
            focused_common_dir_identity: None,
            subpath: subpath.map(String::from),
            repositories: vec![
                ResolvedRepoEntry {
                    id: "repo-a-id".to_string(),
                    display_name: "repo-a".to_string(),
                    root_display_path: display_path(&repo_a),
                    common_dir_identity: "ident-a".to_string(),
                },
                ResolvedRepoEntry {
                    id: "repo-b-id".to_string(),
                    display_name: "repo-b".to_string(),
                    root_display_path: display_path(&repo_b),
                    common_dir_identity: "ident-b".to_string(),
                },
            ],
        }
    }

    #[test]
    fn non_git_subpath_in_mixed_workspace_routes_to_workspace_folder_not_sibling_repo() {
        let dir = tempfile::tempdir().unwrap();
        let data = dir.path().join("data");
        let runtime = CliRuntime::open_at(data).unwrap();
        let ws_root = dir.path().join("ws");
        fs::create_dir_all(ws_root.join("repo-a")).unwrap();
        fs::create_dir_all(ws_root.join("repo-b")).unwrap();
        fs::create_dir_all(ws_root.join("docs")).unwrap();

        let target = make_mixed_workspace_target(&ws_root, Some("docs"));
        assert!(
            target.target_repositories().is_empty(),
            "non-Git subpath inside a multi-repo workspace must not expand to sibling Git repos"
        );

        let default_spec = prepare_review_specs(
            &runtime,
            &target,
            "uncommitted",
            None,
            None,
            false,
            true,
            &[],
            &[],
        )
        .unwrap();
        assert!(default_spec.is_codebase);
        assert_eq!(default_spec.scope_label, "codebase");
        assert_eq!(default_spec.repositories.len(), 1);
        assert_eq!(default_spec.repositories[0]["targetKind"], "workspace");
        assert_eq!(default_spec.repositories[0]["repoId"], "ws-mixed");
        assert_eq!(default_spec.repositories[0]["paths"], json!(["docs"]));

        let filtered_spec = prepare_review_specs(
            &runtime,
            &target,
            "codebase",
            None,
            None,
            false,
            true,
            &["guide.md".to_string()],
            &[],
        )
        .unwrap();
        assert_eq!(filtered_spec.repositories[0]["targetKind"], "workspace");
        assert_eq!(
            filtered_spec.repositories[0]["paths"],
            json!(["docs/guide.md"])
        );

        assert!(
            prepare_review_specs(
                &runtime,
                &target,
                "staged",
                None,
                None,
                false,
                true,
                &[],
                &[]
            )
            .is_err()
        );
        assert!(
            prepare_review_specs(
                &runtime,
                &target,
                "uncommitted",
                Some("main"),
                None,
                false,
                true,
                &[],
                &[],
            )
            .is_err()
        );
    }

    #[test]
    fn multi_repo_only_paths_strips_subrepo_prefix_and_routes_to_matching_repos() {
        let dir = tempfile::tempdir().unwrap();
        let data = dir.path().join("data");
        let runtime = CliRuntime::open_at(data).unwrap();
        let ws_root = dir.path().join("ws");
        fs::create_dir_all(ws_root.join("repo-a")).unwrap();
        fs::create_dir_all(ws_root.join("repo-b")).unwrap();

        let target = make_mixed_workspace_target(&ws_root, None);

        // 1. 仅指定 repo-a 下的路径：只路由到 repo-a 并剥离 repo-a/ 前缀。
        let single_routed = prepare_review_specs(
            &runtime,
            &target,
            "uncommitted",
            None,
            None,
            false,
            true,
            &["repo-a/src/lib.rs".to_string()],
            &[],
        )
        .unwrap();
        assert_eq!(single_routed.repositories.len(), 1);
        assert!(!single_routed.skip_empty_repos);
        assert_eq!(single_routed.repositories[0]["repoId"], "repo-a-id");
        assert_eq!(
            single_routed.repositories[0]["onlyPaths"],
            json!(["src/lib.rs"])
        );

        // 2. 同时指定 repo-a 与 repo-b 下的路径（codebase 模式）：按子仓分别剥离前缀。
        let both_codebase = prepare_review_specs(
            &runtime,
            &target,
            "codebase",
            None,
            None,
            false,
            true,
            &["repo-a/src".to_string(), "repo-b/pkg/mod.rs".to_string()],
            &[],
        )
        .unwrap();
        assert_eq!(both_codebase.repositories.len(), 2);
        assert_eq!(both_codebase.repositories[0]["repoId"], "repo-a-id");
        assert_eq!(both_codebase.repositories[0]["paths"], json!(["src"]));
        assert_eq!(both_codebase.repositories[1]["repoId"], "repo-b-id");
        assert_eq!(
            both_codebase.repositories[1]["paths"],
            json!(["pkg/mod.rs"])
        );

        // 3. 直接传子仓目录名 repo-a：命中整个 repo-a，不设 onlyPaths。
        let whole_subrepo = prepare_review_specs(
            &runtime,
            &target,
            "uncommitted",
            None,
            None,
            false,
            true,
            &["repo-a".to_string()],
            &[],
        )
        .unwrap();
        assert_eq!(whole_subrepo.repositories.len(), 1);
        assert_eq!(whole_subrepo.repositories[0]["repoId"], "repo-a-id");
        assert!(whole_subrepo.repositories[0].get("onlyPaths").is_none());

        // 4. 分支范围模式同样按子仓剥离前缀。
        let range_routed = prepare_review_specs(
            &runtime,
            &target,
            "uncommitted",
            Some("main"),
            None,
            true,
            true,
            &["repo-b/cmd/main.go".to_string()],
            &[],
        )
        .unwrap();
        assert_eq!(range_routed.repositories.len(), 1);
        assert_eq!(range_routed.repositories[0]["repoId"], "repo-b-id");
        assert_eq!(
            range_routed.repositories[0]["onlyPaths"],
            json!(["cmd/main.go"])
        );

        // 5. 未命中任何子仓前缀时必须报错，禁止静默透传导致零文件假绿 PASS。
        let unmatched_err = prepare_review_specs(
            &runtime,
            &target,
            "uncommitted",
            None,
            None,
            false,
            true,
            &["src/common.rs".to_string()],
            &[],
        )
        .unwrap_err();
        assert!(
            unmatched_err.contains("did not match any repository prefix"),
            "unexpected error: {unmatched_err}"
        );
        assert!(unmatched_err.contains("repo-a"));
        assert!(unmatched_err.contains("repo-b"));

        // 6. 部分路径命中、部分路径拼错时也应显式报错，避免静默漏审。
        let partial_err = prepare_review_specs(
            &runtime,
            &target,
            "uncommitted",
            None,
            None,
            false,
            true,
            &["repo-a/src/lib.rs".to_string(), "typo-b/foo.rs".to_string()],
            &[],
        )
        .unwrap_err();
        assert!(partial_err.contains("typo-b/foo.rs"));

        // 7. 嵌套子仓的祖先目录前缀（如 packages 覆盖 packages/repo-a 与 packages/repo-b）应选中整个子仓。
        let nested_ws = dir.path().join("nested-ws");
        fs::create_dir_all(nested_ws.join("packages/repo-a")).unwrap();
        fs::create_dir_all(nested_ws.join("packages/repo-b")).unwrap();
        fs::create_dir_all(nested_ws.join("services/repo-c")).unwrap();
        let nested_target = ResolvedWorkspaceTarget {
            workspace_id: "ws-nested".to_string(),
            workspace_name: "nested-ws".to_string(),
            workspace_root: nested_ws.clone(),
            origin: "user".to_string(),
            kind: "multi-repo".to_string(),
            created: false,
            repositories: vec![
                ResolvedRepoEntry {
                    id: "pkg-a".to_string(),
                    display_name: "repo-a".to_string(),
                    root_display_path: nested_ws
                        .join("packages/repo-a")
                        .to_string_lossy()
                        .to_string(),
                    common_dir_identity: "id-pkg-a".to_string(),
                },
                ResolvedRepoEntry {
                    id: "pkg-b".to_string(),
                    display_name: "repo-b".to_string(),
                    root_display_path: nested_ws
                        .join("packages/repo-b")
                        .to_string_lossy()
                        .to_string(),
                    common_dir_identity: "id-pkg-b".to_string(),
                },
                ResolvedRepoEntry {
                    id: "svc-c".to_string(),
                    display_name: "repo-c".to_string(),
                    root_display_path: nested_ws
                        .join("services/repo-c")
                        .to_string_lossy()
                        .to_string(),
                    common_dir_identity: "id-svc-c".to_string(),
                },
            ],
            focused_repo_id: None,
            focused_repo_root: None,
            focused_worktree_identity: None,
            focused_common_dir_identity: None,
            subpath: None,
        };
        let ancestor_routed = prepare_review_specs(
            &runtime,
            &nested_target,
            "uncommitted",
            None,
            None,
            false,
            true,
            &["packages".to_string()],
            &[],
        )
        .unwrap();
        assert_eq!(ancestor_routed.repositories.len(), 2);
        assert_eq!(ancestor_routed.repositories[0]["repoId"], "pkg-a");
        assert!(ancestor_routed.repositories[0].get("onlyPaths").is_none());
        assert_eq!(ancestor_routed.repositories[1]["repoId"], "pkg-b");
        assert!(ancestor_routed.repositories[1].get("onlyPaths").is_none());

        // 8. 聚焦子仓（focused_repo_id = Some(repo-a)）：
        //    - 传 workspace-relative 路径 `repo-a/src/lib.rs` 自动剥离前缀为 `src/lib.rs`；
        //    - 传 `repo-a` 选中整个子仓；
        //    - 传 repo-relative 路径 `src/lib.rs` 原样保留；
        //    - 传兄弟仓前缀 `repo-b/src/lib.rs` 显式报错而非零文件 PASS。
        let focused_a = ResolvedWorkspaceTarget {
            focused_repo_id: Some("repo-a-id".to_string()),
            focused_repo_root: Some(ws_root.join("repo-a")),
            focused_common_dir_identity: Some("id-a".to_string()),
            ..target.clone()
        };
        let focused_ws_rel = prepare_review_specs(
            &runtime,
            &focused_a,
            "uncommitted",
            None,
            None,
            false,
            true,
            &["repo-a/src/lib.rs".to_string()],
            &[],
        )
        .unwrap();
        assert_eq!(focused_ws_rel.repositories.len(), 1);
        assert_eq!(
            focused_ws_rel.repositories[0]["onlyPaths"],
            json!(["src/lib.rs"])
        );

        let focused_whole = prepare_review_specs(
            &runtime,
            &focused_a,
            "uncommitted",
            None,
            None,
            false,
            true,
            &["repo-a".to_string()],
            &[],
        )
        .unwrap();
        assert!(focused_whole.repositories[0].get("onlyPaths").is_none());

        let focused_repo_rel = prepare_review_specs(
            &runtime,
            &focused_a,
            "uncommitted",
            None,
            None,
            false,
            true,
            &["src/lib.rs".to_string()],
            &[],
        )
        .unwrap();
        assert_eq!(
            focused_repo_rel.repositories[0]["onlyPaths"],
            json!(["src/lib.rs"])
        );

        let focused_sibling_err = prepare_review_specs(
            &runtime,
            &focused_a,
            "uncommitted",
            None,
            None,
            false,
            true,
            &["repo-b/src/lib.rs".to_string()],
            &[],
        )
        .unwrap_err();
        assert!(
            focused_sibling_err.contains("sibling repository"),
            "unexpected error: {focused_sibling_err}"
        );
    }
}
