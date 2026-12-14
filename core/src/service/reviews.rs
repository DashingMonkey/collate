use super::*;
use crate::{
    git::PREVIEW_BYTES,
    store::{GC_GRACE_SECONDS, GC_RETENTION_DAYS},
};
use std::collections::{BTreeMap, HashSet};

impl Service {
    /// 计算工作空间审查时需要隔离的已登记子仓库相对路径（`/` 分隔）。
    ///
    /// - 本机无可用 Git 时返回空：允许用户将整个目录（含历史曾登记的仓库目录）按普通文件夹降级审查。
    /// - 本机 Git 可用时 fail-closed：数据库或登记路径读取失败直接向上传播，绝不静默放开隔离边界；
    ///   若 `reject_root_repo == true` 且工作空间根目录自身已登记为 Git 仓库，则拒绝以普通文件夹模式绕过 `.gitignore`。
    fn workspace_excluded_subdirs(
        &self,
        ws: &str,
        ws_root: &Path,
        reject_root_repo: bool,
    ) -> Result<Vec<String>> {
        if self.git_optional().is_none() {
            return Ok(Vec::new());
        }
        let ws_root_canon = ws_root.canonicalize().ok();
        let repos = self.repositories(ws)?;
        let mut excluded = Vec::new();
        for repo in repos {
            let repo_root = Git::paths(&self.store, &repo.id)?.root;
            let is_same_root = repo_root == ws_root
                || ws_root_canon
                    .as_ref()
                    .is_some_and(|ws_c| repo_root.canonicalize().ok().as_ref() == Some(ws_c));
            if is_same_root {
                if reject_root_repo {
                    return Err(AppError::i18n(
                        "INVALID_ARGUMENT",
                        "reviews.workspaceRootIsGitRepo",
                        "当前工作空间根目录本身是 Git 仓库，请使用仓库审查模式",
                    ));
                }
                continue;
            }
            if let Ok(rel) = repo_root.strip_prefix(ws_root) {
                let norm = rel
                    .to_string_lossy()
                    .replace('\\', "/")
                    .trim_matches('/')
                    .to_string();
                if !norm.is_empty() {
                    excluded.push(norm);
                }
            }
        }
        excluded.sort();
        excluded.dedup();
        Ok(excluded)
    }

    /// 优先使用审查创建时冻结在 context manifest 中的 `excludedSubdirs`；
    /// 仅对缺少该字段的历史记录回退到动态查询（同样 fail-closed），防止审查中途 Git 状态变化改写隔离边界。
    fn scope_excluded_subdirs(
        &self,
        scope: &Value,
        repo_id: &str,
        ws_root: &Path,
    ) -> Result<Vec<String>> {
        if let Some(arr) = scope.get("excludedSubdirs").and_then(Value::as_array) {
            let mut list: Vec<String> = arr
                .iter()
                .filter_map(Value::as_str)
                .map(|s| s.replace('\\', "/").trim_matches('/').to_string())
                .filter(|s| !s.is_empty())
                .collect();
            list.sort();
            list.dedup();
            return Ok(list);
        }
        self.workspace_excluded_subdirs(repo_id, ws_root, false)
    }

    fn list_workspace_paths(
        &self,
        ws: &str,
        excluded_subdirs: &[String],
        prefixes: &[String],
    ) -> Result<(Vec<Vec<u8>>, bool)> {
        const MAX_WORKSPACE_DIRS: usize = 10_000;
        const MAX_WORKSPACE_FILES: usize = 50_000;
        let root = self.workspace_root(ws)?;
        let capability = cap_std::fs::Dir::open_ambient_dir(&root, cap_std::ambient_authority())?;
        let mut queue: VecDeque<(PathBuf, Vec<u8>)> =
            VecDeque::from([(PathBuf::new(), Vec::new())]);
        let mut visited_dirs = 0usize;
        let mut paths: Vec<Vec<u8>> = Vec::new();
        let mut truncated = false;

        while let Some((rel_dir, rel_prefix)) = queue.pop_front() {
            if visited_dirs >= MAX_WORKSPACE_DIRS || paths.len() >= MAX_WORKSPACE_FILES {
                truncated = true;
                break;
            }
            visited_dirs += 1;
            let is_root = rel_dir.as_os_str().is_empty();
            let read_target = if is_root {
                Path::new(".")
            } else {
                rel_dir.as_path()
            };
            let entries = match capability.read_dir(read_target) {
                Ok(iter) => iter,
                Err(err) if is_root => return Err(err.into()),
                Err(_) => {
                    truncated = true;
                    continue;
                }
            };
            let mut subdirs: Vec<(PathBuf, Vec<u8>)> = Vec::new();
            let mut hit_file_limit = false;
            for entry_res in entries {
                let Ok(entry) = entry_res else {
                    truncated = true;
                    continue;
                };
                let file_name = entry.file_name();
                if is_vcs_metadata_dir(&file_name) {
                    continue;
                }
                let Ok(ty) = entry.file_type() else {
                    truncated = true;
                    continue;
                };
                if ty.is_symlink() {
                    continue;
                }
                let rel_path = if is_root {
                    PathBuf::from(&file_name)
                } else {
                    rel_dir.join(&file_name)
                };
                let name_bytes = raw(&file_name);
                let mut rel_bytes = Vec::with_capacity(
                    rel_prefix.len() + usize::from(!rel_prefix.is_empty()) + name_bytes.len(),
                );
                if !rel_prefix.is_empty() {
                    rel_bytes.extend_from_slice(&rel_prefix);
                    rel_bytes.push(b'/');
                }
                rel_bytes.extend_from_slice(&name_bytes);
                if ty.is_dir() {
                    if is_heavy_ignored_cache_dir(&file_name) {
                        continue;
                    }
                    let rel_norm = String::from_utf8_lossy(&rel_bytes);
                    if !excluded_subdirs.is_empty()
                        && excluded_subdirs
                            .iter()
                            .any(|excl| rel_matches_excluded_subdir(&rel_norm, excl))
                    {
                        continue;
                    }
                    if !prefixes.is_empty() && !dir_could_match_prefixes(&rel_norm, prefixes) {
                        continue;
                    }
                    subdirs.push((rel_path, rel_bytes));
                } else if ty.is_file() {
                    if !prefixes.is_empty() && !path_matches_prefixes(&rel_bytes, prefixes) {
                        continue;
                    }
                    if paths.len() >= MAX_WORKSPACE_FILES {
                        truncated = true;
                        hit_file_limit = true;
                        break;
                    }
                    paths.push(rel_bytes);
                }
            }
            if hit_file_limit {
                break;
            }
            subdirs.sort_by(|a, b| a.1.cmp(&b.1));
            for sub in subdirs {
                queue.push_back(sub);
            }
        }
        paths.sort();
        paths.dedup();
        Ok((paths, truncated))
    }

    fn resolve_scope_root(&self, scope: &Value, repo_id: &str) -> Result<PathBuf> {
        if scope["targetKind"].as_str() == Some("workspace") {
            self.workspace_root(repo_id)
        } else {
            Ok(Git::paths(&self.store, repo_id)?.root)
        }
    }

    /// 工作空间目录目标的纵深路径护栏：防止复用 files.list 生成的 path_tokens 或 reports.readFile
    /// 越界读取 VCS 元数据目录、重型依赖缓存目录，或混入同工作空间已由 Git 接管的子仓库内部文件。
    fn ensure_workspace_path_allowed(
        &self,
        scope: &Value,
        repo_id: &str,
        ws_root: &Path,
        path: &[u8],
    ) -> Result<()> {
        if scope["targetKind"].as_str() != Some("workspace") {
            return Ok(());
        }
        let rel = safe_relative(path)?;
        let comps: Vec<&std::ffi::OsStr> = rel
            .components()
            .filter_map(|comp| match comp {
                std::path::Component::Normal(seg) => Some(seg),
                _ => None,
            })
            .collect();
        if comps.is_empty() {
            return Err(AppError::i18n(
                "FORBIDDEN_PATH",
                "reviews.fileNotInReportScope",
                "文件不属于该报告的审查范围",
            ));
        }
        let target_meta = fs::symlink_metadata(ws_root.join(&rel)).ok();
        // 与 list_workspace_paths 保持一致：工作区模式下拒绝读取符号链接文件，避免泄露链接目标路径。
        if target_meta
            .as_ref()
            .is_some_and(|meta| meta.file_type().is_symlink())
        {
            return Err(AppError::i18n(
                "FORBIDDEN_PATH",
                "reviews.fileNotInReportScope",
                "文件不属于该报告的审查范围",
            ));
        }
        for (idx, seg) in comps.iter().enumerate() {
            let is_last = idx + 1 == comps.len();
            if is_vcs_metadata_dir(seg) {
                return Err(AppError::i18n(
                    "FORBIDDEN_PATH",
                    "reviews.fileNotInReportScope",
                    "文件不属于该报告的审查范围",
                ));
            }
            // 重型缓存目录仅禁止祖先目录段或末段本身为目录的路径，避免误拒与缓存目录同名的普通文件（如 `target`）。
            if is_heavy_ignored_cache_dir(seg)
                && (!is_last || target_meta.as_ref().is_some_and(|meta| meta.is_dir()))
            {
                return Err(AppError::i18n(
                    "FORBIDDEN_PATH",
                    "reviews.fileNotInReportScope",
                    "文件不属于该报告的审查范围",
                ));
            }
        }
        let excluded_subdirs = self.scope_excluded_subdirs(scope, repo_id, ws_root)?;
        if !excluded_subdirs.is_empty() {
            let rel_norm = rel.to_string_lossy().replace('\\', "/");
            if excluded_subdirs
                .iter()
                .any(|excl| rel_matches_excluded_subdir(&rel_norm, excl))
            {
                return Err(AppError::i18n(
                    "FORBIDDEN_PATH",
                    "reviews.fileNotInReportScope",
                    "文件不属于该报告的审查范围",
                ));
            }
        }
        Ok(())
    }

    fn list_repo_paths(
        &self,
        repo: &str,
        source: &str,
        tree_oid: Option<&str>,
    ) -> Result<Vec<Vec<u8>>> {
        let root = Git::paths(&self.store, repo)?.root;
        let mut paths: Vec<Vec<u8>> = if source == "working" {
            let bytes = self.git()?.bytes(
                &root,
                &[
                    "ls-files",
                    "--cached",
                    "--others",
                    "--exclude-standard",
                    "-z",
                ],
            )?;
            let deleted_bytes = self.git()?.bytes(&root, &["ls-files", "--deleted", "-z"])?;
            let deleted: HashSet<&[u8]> = deleted_bytes
                .split(|b| *b == 0)
                .filter(|b| !b.is_empty())
                .collect();
            bytes
                .split(|b| *b == 0)
                .filter(|b| !b.is_empty() && !deleted.contains(b))
                .map(Vec::from)
                .collect()
        } else {
            let tree = tree_oid.ok_or_else(|| {
                AppError::i18n(
                    "EMPTY_REPOSITORY",
                    "git.emptyRepositoryForHead",
                    "仓库尚无提交，无法按 HEAD 版本读取",
                )
            })?;
            let bytes = self
                .git()?
                .bytes(&root, &["ls-tree", "-r", "--name-only", "-z", tree, "--"])?;
            bytes
                .split(|b| *b == 0)
                .filter(|b| !b.is_empty())
                .map(Vec::from)
                .collect()
        };
        paths.sort();
        paths.dedup();
        Ok(paths)
    }

    pub(super) fn repository_tree(&self, p: &Value) -> Result<Value> {
        let repo = string(p, "repoId")?;
        let source = string(p, "source")?;
        if !["working", "head"].contains(&source) {
            return Err(invalid("source"));
        }
        let target_kind = optional_string(p, "targetKind").unwrap_or("repository");
        if !["repository", "workspace"].contains(&target_kind) {
            return Err(invalid("targetKind"));
        }
        let patterns: Vec<String> = if let Some(arr) = p.get("exclusions").and_then(Value::as_array)
        {
            arr.iter()
                .filter_map(Value::as_str)
                .map(String::from)
                .collect()
        } else {
            self.store
                .setting("exclusions")?
                .as_array()
                .map(|arr| {
                    arr.iter()
                        .filter_map(Value::as_str)
                        .map(String::from)
                        .collect()
                })
                .unwrap_or_default()
        };
        let (head_oid, all_paths, truncated) = if target_kind == "workspace" {
            if source != "working" {
                return Err(AppError::i18n(
                    "INVALID_ARGUMENT",
                    "reviews.workspaceNoHead",
                    "普通文件夹不支持按 HEAD 版本审查，请使用工作区文件",
                ));
            }
            let ws_root = self.workspace_root(repo)?;
            let excluded_subdirs = self.workspace_excluded_subdirs(repo, &ws_root, true)?;
            let (listed, truncated) = self.list_workspace_paths(repo, &excluded_subdirs, &[])?;
            (None, listed, truncated)
        } else {
            let paths = Git::paths(&self.store, repo)?;
            let git = self.git()?;
            let head_oid = git.head(&paths.root);
            if source == "head" && head_oid.is_none() {
                return value(RepositoryTree {
                    repo_id: repo.into(),
                    source: source.into(),
                    head_oid: None,
                    total_files: 0,
                    excluded_count: 0,
                    truncated: false,
                    directories: vec![],
                });
            }
            let tree_oid = if source == "head" {
                let head = head_oid.as_deref().unwrap();
                Some(git.text(
                    &paths.root,
                    &["rev-parse", "--verify", &format!("{head}^{{tree}}")],
                )?)
            } else {
                None
            };
            let listed = self.list_repo_paths(repo, source, tree_oid.as_deref())?;
            (head_oid, listed, false)
        };
        let mut total_files = 0u32;
        let mut excluded_count = 0u32;
        let mut dir_counts: BTreeMap<String, u32> = BTreeMap::new();
        for raw_path in all_paths {
            if excluded_by_patterns(&patterns, &raw_path) {
                excluded_count += 1;
                continue;
            }
            total_files += 1;
            let rel = String::from_utf8_lossy(&raw_path).replace('\\', "/");
            let mut end = rel.len();
            while let Some(idx) = rel[..end].rfind('/') {
                let dir = &rel[..idx];
                if !dir.is_empty() {
                    *dir_counts.entry(dir.to_string()).or_insert(0) += 1;
                }
                end = idx;
            }
        }
        let directories = dir_counts
            .into_iter()
            .map(|(path, file_count)| DirectoryEntry { path, file_count })
            .collect();
        value(RepositoryTree {
            repo_id: repo.into(),
            source: source.into(),
            head_oid,
            total_files,
            excluded_count,
            truncated,
            directories,
        })
    }

    fn scoped_snapshots(&self, ws: &str, ids: &[String]) -> Result<Vec<Snapshot>> {
        let repos = self.repositories(ws)?;
        let mut seen = std::collections::HashSet::new();
        let mut snaps = Vec::new();
        if ids.is_empty() {
            return Err(invalid_i18n("reviews.emptyScope", "审查范围不能为空"));
        }
        for id in ids {
            let s = self.snapshot(id)?;
            if !repos.iter().any(|r| r.id == s.repo_id)
                || !seen.insert(s.repo_id.clone())
                || s.files.is_empty()
            {
                return Err(invalid_i18n(
                    "reviews.invalidSnapshotScope",
                    "快照范围不属于空间、重复或为空",
                ));
            }
            snaps.push(s);
        }
        Ok(snaps)
    }
    pub(super) fn review_method(&self, method: &str, p: &Value) -> Result<Value> {
        match method {
            "reviews.create" => {
                let ws = string(p, "workspaceId")?;
                let profile = string(p, "profileId")?;
                let profile_exists: bool = self.store.db.query_row(
                    "SELECT EXISTS(SELECT 1 FROM executor_profiles WHERE id=?1 AND disabled_at IS NULL)",
                    [profile],
                    |r| r.get(0),
                )?;
                if !profile_exists {
                    return Err(AppError::i18n(
                        "EXECUTOR_NOT_CONFIGURED",
                        "reviews.selectProvider",
                        "请选择模型服务",
                    ));
                }
                let requested_review_id =
                    match optional_string(p, "reviewId").filter(|s| !s.is_empty()) {
                        Some(raw_id) => {
                            if uuid::Uuid::parse_str(raw_id).is_err() {
                                return Err(invalid("reviewId"));
                            }
                            Some(raw_id.to_string())
                        }
                        None => None,
                    };
                if optional_string(p, "mode") == Some("codebase") {
                    let targets = p["targets"]
                        .as_array()
                        .filter(|a| !a.is_empty() && a.len() <= 100)
                        .ok_or_else(|| invalid("targets"))?;
                    let patterns: Vec<String> = p["policy"]["exclusions"]
                        .as_array()
                        .map(|arr| {
                            arr.iter()
                                .filter_map(Value::as_str)
                                .map(String::from)
                                .collect()
                        })
                        .unwrap_or_default();
                    let mut allowed_repos: Option<Vec<Repository>> = None;
                    let mut seen = HashSet::new();
                    let mut context_repos = Vec::new();
                    let mut manifest_repos = Vec::new();
                    let mut total_matched = 0usize;
                    for target in targets {
                        let repo_id = string(target, "repoId")?;
                        if !seen.insert(repo_id) {
                            return Err(invalid_i18n("snapshot.duplicateRepo", "重复仓库"));
                        }
                        let target_kind =
                            optional_string(target, "targetKind").unwrap_or("repository");
                        if !["repository", "workspace"].contains(&target_kind) {
                            return Err(invalid("targetKind"));
                        }
                        let source = string(target, "source")?;
                        if !["working", "head"].contains(&source) {
                            return Err(invalid("source"));
                        }
                        let prefixes = normalize_dir_prefixes(target.get("paths"))?;
                        let (
                            display_name,
                            head_oid,
                            tree_oid,
                            all_paths,
                            excluded_subdirs,
                            target_truncated,
                        ) = if target_kind == "workspace" {
                            if repo_id != ws {
                                return Err(AppError::i18n(
                                    "FORBIDDEN_PATH",
                                    "snapshot.repoNotInWorkspace",
                                    "仓库不属于当前工作空间",
                                ));
                            }
                            if source != "working" {
                                return Err(AppError::i18n(
                                    "INVALID_ARGUMENT",
                                    "reviews.workspaceNoHead",
                                    "普通文件夹不支持按 HEAD 版本审查，请使用工作区文件",
                                ));
                            }
                            let ws_root = self.workspace_root(ws)?;
                            let ws_name = self.workspace_display_name(ws)?;
                            let excluded_subdirs =
                                self.workspace_excluded_subdirs(ws, &ws_root, true)?;
                            let (listed, truncated) =
                                self.list_workspace_paths(ws, &excluded_subdirs, &prefixes)?;
                            (ws_name, None, None, listed, excluded_subdirs, truncated)
                        } else {
                            let git = self.git()?;
                            if allowed_repos.is_none() {
                                allowed_repos = Some(self.repositories(ws)?);
                            }
                            let descriptor = allowed_repos
                                .as_ref()
                                .unwrap()
                                .iter()
                                .find(|r| r.id == repo_id)
                                .ok_or_else(|| {
                                    AppError::i18n(
                                        "FORBIDDEN_PATH",
                                        "snapshot.repoNotInWorkspace",
                                        "仓库不属于当前工作空间",
                                    )
                                })?;
                            let paths = git.validate_identity(&self.store, repo_id)?;
                            let head_oid = git.head(&paths.root);
                            let tree_oid = if let Some(ref head) = head_oid {
                                git.text(
                                    &paths.root,
                                    &["rev-parse", "--verify", &format!("{head}^{{tree}}")],
                                )
                                .ok()
                            } else {
                                None
                            };
                            if source == "head" && tree_oid.is_none() {
                                return Err(AppError::i18n(
                                        "EMPTY_REPOSITORY",
                                        "git.repoEmptyForHead",
                                        format!(
                                            "仓库 {} 尚无提交，无法按 HEAD 版本审查，请切换为工作区文件",
                                            descriptor.display_name
                                        ),
                                    )
                                    .with_params([("repo", descriptor.display_name.clone())]));
                            }
                            let listed =
                                self.list_repo_paths(repo_id, source, tree_oid.as_deref())?;
                            (
                                descriptor.display_name.clone(),
                                head_oid,
                                tree_oid,
                                listed,
                                Vec::new(),
                                false,
                            )
                        };
                        let mut matched: Vec<Vec<u8>> = Vec::new();
                        let mut excluded_count = 0usize;
                        let mut dir_counts: BTreeMap<String, u32> = BTreeMap::new();
                        for raw_path in all_paths {
                            if !path_matches_prefixes(&raw_path, &prefixes) {
                                continue;
                            }
                            if excluded_by_patterns(&patterns, &raw_path) {
                                excluded_count += 1;
                                continue;
                            }
                            let rel = String::from_utf8_lossy(&raw_path).replace('\\', "/");
                            let mut end = rel.len();
                            while let Some(idx) = rel[..end].rfind('/') {
                                let dir = &rel[..idx];
                                if !dir.is_empty() {
                                    *dir_counts.entry(dir.to_string()).or_insert(0) += 1;
                                }
                                end = idx;
                            }
                            matched.push(raw_path);
                        }
                        total_matched += matched.len();
                        // 浅层入口与配置文件排在前面，帮助模型首轮即可掌握项目结构。
                        let mut sample_sorted = matched.clone();
                        sample_sorted.sort_by(|a, b| {
                            let da = a.iter().filter(|&&c| c == b'/').count();
                            let db = b.iter().filter(|&&c| c == b'/').count();
                            da.cmp(&db).then_with(|| a.cmp(b))
                        });
                        let sample_slice: Vec<Vec<u8>> =
                            sample_sorted.into_iter().take(160).collect();
                        let sample_refs: Vec<&[u8]> =
                            sample_slice.iter().map(Vec::as_slice).collect();
                        let sample_keys = self.store.tokens(repo_id, &sample_refs)?;
                        let sample_files: Vec<Value> = sample_slice
                            .iter()
                            .zip(sample_keys)
                            .map(|(raw_path, path_key)| {
                                json!({
                                    "pathKey": path_key,
                                    "path": String::from_utf8_lossy(raw_path),
                                })
                            })
                            .collect();
                        let directories: Vec<Value> = dir_counts
                            .into_iter()
                            .take(120)
                            .map(
                                |(path, file_count)| json!({"path": path, "fileCount": file_count}),
                            )
                            .collect();
                        let mut context_repo = json!({
                            "repoId": repo_id,
                            "name": display_name,
                            "targetKind": target_kind,
                            "source": source,
                            "headOid": head_oid,
                            "treeOid": tree_oid,
                            "paths": prefixes,
                            "fileCount": matched.len(),
                            "excludedCount": excluded_count,
                            "truncated": target_truncated,
                        });
                        if target_kind == "workspace" {
                            context_repo["excludedSubdirs"] = json!(excluded_subdirs);
                        }
                        context_repos.push(context_repo);
                        manifest_repos.push(json!({
                            "repoId": repo_id,
                            "name": display_name,
                            "targetKind": target_kind,
                            "source": source,
                            "headOid": head_oid,
                            "paths": prefixes,
                            "totalFiles": matched.len(),
                            "excludedCount": excluded_count,
                            "truncated": target_truncated,
                            "directories": directories,
                            "sampleFiles": sample_files,
                            "sampleTruncated": matched.len() > 160,
                        }));
                    }
                    if total_matched == 0 {
                        return Err(AppError::i18n(
                            "EMPTY_SCOPE",
                            "reviews.noReviewableFilesInScope",
                            "所选仓库与目录范围内没有可审查的文件",
                        ));
                    }
                    let context = json!({
                        "repositories": context_repos,
                        "policy": p["policy"],
                        "reviewMode": "codebase",
                    });
                    let review = requested_review_id.unwrap_or_else(id);
                    let t = now();
                    let rule = self.rule(None, "review")?;
                    self.store.db.execute(
                        "INSERT INTO review_sessions (id,workspace_id,state,intent,executor_profile_id,prompt_version,review_rule_version_id,context_manifest_json,owner_session,created_at,updated_at) VALUES (?1,?2,'running',?3,?4,'review-v3',?5,?6,?7,?8,?8)",
                        params![review, ws, string(p, "intent")?, profile, rule.id, context.to_string(), self.session(), t],
                    )?;
                    return Ok(json!({
                        "taskId": review,
                        "reviewId": review,
                        "workspaceId": ws,
                        "state": "running",
                        "version": 1,
                        "context": context,
                        "rule": rule,
                        "manifest": manifest_repos,
                    }));
                }
                let ids = strings(p, "snapshotIds")?;
                let snaps = self.scoped_snapshots(ws, &ids)?;
                let first_kind = snaps
                    .first()
                    .and_then(|s| s.target_kind.as_deref())
                    .unwrap_or("staged");
                if snaps
                    .iter()
                    .any(|s| s.target_kind.as_deref().unwrap_or("staged") != first_kind)
                {
                    return Err(invalid_i18n(
                        "reviews.mixedSnapshotKinds",
                        "单次审查不能混用不同类型的快照",
                    ));
                }
                let review_mode = match first_kind {
                    "commit" => "commit",
                    "working-tree" => "working-tree",
                    "range" => "range",
                    _ => "staged",
                };
                let git = self.git()?;
                let mut context_repos = Vec::new();
                for repo in self.repositories(ws)? {
                    let (tree_oid, tree_source) =
                        if let Some(snap) = snaps.iter().find(|s| s.repo_id == repo.id) {
                            let src = if snap.target_kind.as_deref() == Some("working-tree")
                                || (snap.target_kind.as_deref() == Some("range")
                                    && snap
                                        .limitations
                                        .iter()
                                        .any(|l| l == "range-includes-working-tree"))
                            {
                                "working"
                            } else {
                                "index"
                            };
                            (Some(snap.index_tree_oid.clone()), src)
                        } else {
                            // 工作空间内未纳入本次变更的兄弟仓库：优先只读解析 HEAD^{tree}（有引用且不写 .git），
                            // 仅在尚无提交的空仓库时回落 write-tree，并如实记录 treeSource。
                            let root = Git::paths(&self.store, &repo.id)?.root;
                            if let Some(head_tree) = git.head(&root).and_then(|head| {
                                git.text(
                                    &root,
                                    &["rev-parse", "--verify", &format!("{head}^{{tree}}")],
                                )
                                .ok()
                            }) {
                                (Some(head_tree), "head")
                            } else {
                                let tree = self
                                    .with_repo_index_lock(&repo.id, || Ok(git.tree(&root).ok()))?;
                                (tree, "index")
                            }
                        };
                    context_repos.push(json!({
                        "repoId": repo.id,
                        "name": repo.display_name,
                        "treeOid": tree_oid,
                        "treeSource": tree_source,
                    }));
                }
                let context = json!({"repositories":context_repos,"policy":p["policy"],"reviewMode":review_mode});
                let review = requested_review_id.unwrap_or_else(id);
                let t = now();
                let rule = self.rule(None, "review")?;
                let tx = self.store.begin_immediate()?;
                tx.execute("INSERT INTO review_sessions (id,workspace_id,state,intent,executor_profile_id,prompt_version,review_rule_version_id,context_manifest_json,owner_session,created_at,updated_at) VALUES (?1,?2,'running',?3,?4,'review-v2',?5,?6,?7,?8,?8)",params![review,ws,string(p,"intent")?,profile,rule.id,context.to_string(),self.session(),t])?;
                for (i, s) in snaps.iter().enumerate() {
                    let sort_order = i64::try_from(i)
                        .map_err(|e| AppError::new("INVALID_ARGUMENT", e.to_string()))?;
                    tx.execute(
                        "INSERT INTO review_snapshots VALUES (?1,?2,?3,?4)",
                        params![review, s.id, s.repo_id, sort_order],
                    )?;
                }
                tx.commit()?;
                Ok(
                    json!({"taskId":review,"reviewId":review,"workspaceId":ws,"state":"running","version":1,"context":context,"rule":rule}),
                )
            }
            "reviews.inspect" => {
                struct InspectRow {
                    ws: String,
                    state: String,
                    version: u32,
                    intent: String,
                    context: String,
                    error: Option<String>,
                    created: String,
                    owner_session: Option<String>,
                    progress: Option<String>,
                }
                let review = string(p, "reviewId")?;
                let row = self
                    .store
                    .db
                    .query_row(
                        "SELECT workspace_id,state,version,intent,context_manifest_json,last_error_json,created_at,owner_session,progress_json FROM review_sessions WHERE id=?1",
                        [review],
                        |r| {
                            Ok(InspectRow {
                                ws: r.get(0)?,
                                state: r.get(1)?,
                                version: r.get(2)?,
                                intent: r.get(3)?,
                                context: r.get(4)?,
                                error: r.get(5)?,
                                created: r.get(6)?,
                                owner_session: r.get(7)?,
                                progress: r.get(8)?,
                            })
                        },
                    )
                    .optional()?
                    .ok_or_else(|| AppError::new("NOT_FOUND", "review session not found"))?;
                let mut stmt = self.store.db.prepare(
                    "SELECT snapshot_id FROM review_snapshots WHERE review_id=?1 ORDER BY sort_order",
                )?;
                let ids = stmt
                    .query_map([review], |r| r.get::<_, String>(0))?
                    .collect::<std::result::Result<Vec<_>, _>>()?;
                let report: Option<String> = self
                    .store
                    .db
                    .query_row("SELECT id FROM reports WHERE review_id=?1", [review], |r| {
                        r.get(0)
                    })
                    .optional()?;
                let context_val: Value = serde_json::from_str(&row.context)?;
                let repo_identities = self.review_repo_common_identities(review, &context_val)?;
                let workspace_scope_paths =
                    self.review_workspace_scope_paths(review, &row.ws, &context_val)?;
                Ok(json!({
                    "taskId": review,
                    "workspaceId": row.ws,
                    "state": row.state,
                    "version": row.version,
                    "intent": row.intent,
                    "context": context_val,
                    "error": row.error.map(|s| serde_json::from_str::<Value>(&s)).transpose()?,
                    "snapshotIds": ids,
                    "repositoryIdentities": repo_identities,
                    "workspaceScopePaths": workspace_scope_paths,
                    "reportId": report,
                    "createdAt": row.created,
                    "ownerSession": row.owner_session,
                    "progress": row.progress.map(|s| serde_json::from_str::<Value>(&s)).transpose()?,
                }))
            }
            "reviews.updateProgress" => {
                let review = string(p, "reviewId")?;
                let progress = &p["progress"];
                if !progress.is_object() {
                    return Err(invalid("progress"));
                }
                let encoded = progress.to_string();
                if encoded.len() > 32 * 1024 {
                    return Err(invalid("progress"));
                }
                self.store.db.execute(
                    "UPDATE review_sessions SET progress_json=?1, updated_at=?2 WHERE id=?3 AND state IN ('queued','preparing','running','finalizing')",
                    params![encoded, now(), review],
                )?;
                Ok(Value::Null)
            }
            "reviews.listTasks" => {
                let mut stmt=self.store.db.prepare("SELECT id FROM review_sessions WHERE workspace_id=?1 ORDER BY created_at DESC LIMIT 30")?;
                let ids = stmt
                    .query_map([string(p, "workspaceId")?], |r| r.get::<_, String>(0))?
                    .collect::<std::result::Result<Vec<_>, _>>()?;
                value(
                    ids.iter()
                        .map(|id| self.review_method("reviews.inspect", &json!({"reviewId":id})))
                        .collect::<Result<Vec<_>>>()?,
                )
            }
            "reviews.cancel" | "reviews.fail" => {
                let state = if method == "reviews.cancel" {
                    "cancelled"
                } else {
                    "failed"
                };
                let error = if method == "reviews.cancel" {
                    None
                } else {
                    Some(p["error"].to_string())
                };
                self.store.db.execute("UPDATE review_sessions SET state=?1,version=version+1,last_error_json=?2,updated_at=?3,finished_at=?3 WHERE id=?4 AND state IN ('queued','preparing','running','finalizing','cancel_requested')",params![state,error,now(),string(p,"reviewId")?])?;
                self.review_method("reviews.inspect", p)
            }
            "reviews.completeWithoutReport" => {
                let review = string(p, "reviewId")?;
                let task = self.review_method("reviews.inspect", &json!({"reviewId": review}))?;
                if task["state"] == "completed" {
                    return Ok(task);
                }
                let coverage_str = p
                    .get("coverage")
                    .filter(|v| v.is_object())
                    .map(|v| v.to_string());
                let expected_version = p.get("expectedVersion").and_then(Value::as_i64);
                let t = now();
                let updated = self.store.db.execute(
                    "UPDATE review_sessions SET state='completed',version=version+1,coverage_json=COALESCE(?1,coverage_json),last_error_json=NULL,updated_at=?2,finished_at=?2 WHERE id=?3 AND state IN ('queued','preparing','running','finalizing') AND (?4 IS NULL OR version=?4)",
                    params![coverage_str, t, review, expected_version],
                )?;
                if updated != 1 {
                    return Err(AppError::i18n(
                        "STATE_CHANGED",
                        "reviews.stateChanged",
                        "审查已取消、完成或状态发生改变",
                    ));
                }
                self.review_method("reviews.inspect", &json!({"reviewId": review}))
            }
            "reviews.resume" => {
                let review = string(p, "reviewId")?;
                let updated = self.store.db.execute(
                    "UPDATE review_sessions SET state='running',version=version+1,last_error_json=NULL,owner_session=?1,updated_at=?2,finished_at=NULL WHERE id=?3 AND state IN ('failed','cancelled') AND NOT EXISTS(SELECT 1 FROM reports WHERE review_id=?3)",
                    params![self.session(), now(), review],
                )?;
                if updated != 1 {
                    return Err(AppError::i18n(
                        "STATE_CHANGED",
                        "reviews.stateChanged",
                        "审查已取消、完成或状态发生改变",
                    ));
                }
                self.review_method("reviews.inspect", &json!({"reviewId": review}))
            }
            "reviews.finish" => {
                let review = string(p, "reviewId")?;
                let markdown = string(p, "rawMarkdown")?;
                if markdown.trim().is_empty() || markdown.len() > 512 * 1024 {
                    return Err(invalid_i18n(
                        "reviews.emptyOrOversizeReport",
                        "报告为空或超限",
                    ));
                }
                let task = self.review_method("reviews.inspect", &json!({"reviewId":review}))?;
                if task["state"] == "completed" {
                    return Ok(task);
                }
                let is_codebase = task["context"]["reviewMode"] == "codebase";
                let coverage = &p["coverage"];
                if !coverage.is_object() || !coverage["complete"].is_boolean() {
                    return Err(invalid("coverage"));
                }
                let snaps = if is_codebase {
                    let repos = task["context"]["repositories"]
                        .as_array()
                        .ok_or_else(|| invalid("context.repositories"))?;
                    for key in ["provided", "omitted"] {
                        let items = coverage[key]
                            .as_array()
                            .ok_or_else(|| invalid("coverage lists"))?;
                        for item in items {
                            let repo_id = item["repoId"].as_str().ok_or_else(|| {
                                invalid_i18n("reviews.coverageMismatch", "覆盖记录不属于此审查")
                            })?;
                            let path_key = item["pathKey"].as_str().ok_or_else(|| {
                                invalid_i18n("reviews.coverageMismatch", "覆盖记录不属于此审查")
                            })?;
                            let scope = repos
                                .iter()
                                .find(|r| r["repoId"].as_str() == Some(repo_id))
                                .ok_or_else(|| {
                                    invalid_i18n("reviews.coverageMismatch", "覆盖记录不属于此审查")
                                })?;
                            let path = self.store.path(repo_id, path_key).map_err(|_| {
                                invalid_i18n("reviews.coverageMismatch", "覆盖记录不属于此审查")
                            })?;
                            let scope_prefixes = scope_dir_prefixes(scope);
                            if (!scope_prefixes.is_empty()
                                && !path_matches_prefixes(&path, &scope_prefixes))
                                || excluded(&task, &path)
                            {
                                return Err(invalid_i18n(
                                    "reviews.coverageMismatch",
                                    "覆盖记录不属于此审查",
                                ));
                            }
                            if key == "provided" {
                                let has_evidence: bool = self.store.db.query_row(
                                    "SELECT EXISTS(SELECT 1 FROM context_evidence WHERE review_id=?1 AND repo_id=?2 AND path_key=?3)",
                                    params![review, repo_id, path_key],
                                    |r| r.get(0),
                                )?;
                                if !has_evidence {
                                    return Err(invalid_i18n(
                                        "reviews.coverageMismatch",
                                        "覆盖记录不属于此审查",
                                    ));
                                }
                            }
                        }
                    }
                    if coverage["complete"] == true {
                        let any_truncated =
                            repos.iter().any(|r| r["truncated"].as_bool() == Some(true));
                        let expected_total: usize = repos
                            .iter()
                            .filter_map(|r| r["fileCount"].as_u64())
                            .map(|n| n as usize)
                            .sum();
                        let covered: HashSet<(&str, &str)> = coverage["provided"]
                            .as_array()
                            .unwrap()
                            .iter()
                            .filter_map(|i| Some((i["repoId"].as_str()?, i["pathKey"].as_str()?)))
                            .collect();
                        let omitted_empty =
                            coverage["omitted"].as_array().is_some_and(Vec::is_empty);
                        if any_truncated
                            || expected_total == 0
                            || covered.len() < expected_total
                            || !omitted_empty
                        {
                            return Err(invalid_i18n(
                                "reviews.completeCoverageMismatch",
                                "完整覆盖声明与证据不一致",
                            ));
                        }
                    }
                    Vec::new()
                } else {
                    // review_snapshots 已在 reviews.create 事务中绑定到本任务；即使仓库在审查中途被删，
                    // 冻结快照仍完整可读，不应因仓库已移出 workspace_repositories 而阻断报告归档。
                    let ids = strings(&task, "snapshotIds")?;
                    let snaps = ids
                        .iter()
                        .map(|id| self.snapshot(id))
                        .collect::<Result<Vec<_>>>()?;
                    // Coverage references must match this exact task, not another workspace/run.
                    for key in ["provided", "omitted"] {
                        for item in coverage[key]
                            .as_array()
                            .ok_or_else(|| invalid("coverage lists"))?
                        {
                            if !snaps.iter().any(|s| {
                                Some(s.id.as_str()) == item["snapshotId"].as_str()
                                    && s.files.iter().any(|f| {
                                        Some(f.path_key.as_str()) == item["pathKey"].as_str()
                                    })
                            }) {
                                return Err(invalid_i18n(
                                    "reviews.coverageMismatch",
                                    "覆盖记录不属于此审查",
                                ));
                            }
                        }
                    }
                    let covered: std::collections::HashSet<_> = coverage["provided"]
                        .as_array()
                        .unwrap()
                        .iter()
                        .map(|i| {
                            (
                                i["snapshotId"].as_str().unwrap_or(""),
                                i["pathKey"].as_str().unwrap_or(""),
                            )
                        })
                        .collect();
                    let total: usize = snaps.iter().map(|s| s.files.len()).sum();
                    if coverage["complete"] == true
                        && (covered.len() != total
                            || !coverage["omitted"].as_array().unwrap().is_empty())
                    {
                        return Err(invalid_i18n(
                            "reviews.completeCoverageMismatch",
                            "完整覆盖声明与证据不一致",
                        ));
                    }
                    snaps
                };
                let tx = self.store.begin_immediate()?;
                let updated=tx.execute("UPDATE review_sessions SET state='finalizing',version=version+1 WHERE id=?1 AND version=?2 AND state='running'",params![review,number(p,"expectedVersion")?])?;
                if updated != 1 {
                    return Err(AppError::i18n(
                        "STATE_CHANGED",
                        "reviews.stateChanged",
                        "审查已取消、完成或状态发生改变",
                    ));
                }
                let report = id();
                let decision = id();
                let t = now();
                let trigger = optional_string(p, "trigger").unwrap_or("desktop");
                if !["desktop", "cli", "mcp", "hook"].contains(&trigger) {
                    return Err(invalid("trigger"));
                }
                tx.execute(
                    "INSERT INTO reports (id,review_id,raw_markdown,markdown_hash,coverage_json,metadata_json,trigger,created_at) VALUES (?1,?2,?3,?4,?5,?6,?7,?8)",
                    params![
                        report,
                        review,
                        markdown,
                        digest(markdown.as_bytes()),
                        coverage.to_string(),
                        p["metadata"].to_string(),
                        trigger,
                        t
                    ],
                )?;
                tx.execute(
                    "INSERT INTO scope_decisions VALUES (?1,?2,'reviewed',?3,?4)",
                    params![decision, string(&task, "workspaceId")?, report, t],
                )?;
                for s in snaps {
                    tx.execute(
                        "INSERT INTO decision_snapshots VALUES (?1,?2,?3)",
                        params![decision, s.id, s.repo_id],
                    )?;
                }
                tx.execute("UPDATE review_sessions SET state='completed',version=version+1,coverage_json=?1,updated_at=?2,finished_at=?2 WHERE id=?3",params![coverage.to_string(),t,review])?;
                tx.commit()?;
                self.review_method("reviews.inspect", &json!({"reviewId":review}))
            }
            "reviews.skip" => {
                let ws = string(p, "workspaceId")?;
                let snaps = self.scoped_snapshots(ws, &strings(p, "snapshotIds")?)?;
                let decision = id();
                let tx = self.store.begin_immediate()?;
                tx.execute(
                    "INSERT INTO scope_decisions VALUES (?1,?2,'skipped',NULL,?3)",
                    params![decision, ws, now()],
                )?;
                for s in snaps {
                    tx.execute(
                        "INSERT INTO decision_snapshots VALUES (?1,?2,?3)",
                        params![decision, s.id, s.repo_id],
                    )?;
                }
                tx.commit()?;
                Ok(json!({"id":decision,"kind":"skipped"}))
            }
            _ => Err(invalid("review method")),
        }
    }
    /// 收集一次审查会话实际涉及的全部 `repo_id`：
    /// - 有快照审查：取 `review_snapshots`（审查目标仓）∪ `context_evidence`（实际读取过上下文的仓库）；
    /// - 无快照审查（codebase 模式）：取 `context.repositories` ∪ `context_evidence`。
    fn review_involved_repo_ids(
        &self,
        review_id: &str,
        context_val: &Value,
    ) -> Result<std::collections::BTreeSet<String>> {
        let mut repo_ids = std::collections::BTreeSet::new();
        {
            let mut stmt = self
                .store
                .db
                .prepare("SELECT DISTINCT repo_id FROM review_snapshots WHERE review_id=?1")?;
            let rows = stmt.query_map([review_id], |r| r.get::<_, String>(0))?;
            for row in rows {
                repo_ids.insert(row?);
            }
        }
        // 仅当无快照（如 codebase 全仓审查）时才从 context.repositories 读取目标仓库；
        // 有快照审查时 reviews.create 会把同工作空间的兄弟仓也列入 context.repositories 供按需上下文查阅，
        // 若模型并未实际读取兄弟仓证据（context_evidence），不应把纯单仓报告误判为跨仓。
        if repo_ids.is_empty()
            && let Some(arr) = context_val.get("repositories").and_then(Value::as_array)
        {
            for entry in arr {
                if let Some(rid) = entry.get("repoId").and_then(Value::as_str)
                    && !rid.is_empty()
                {
                    repo_ids.insert(rid.to_string());
                }
            }
        }
        // 任何在审查过程中被模型实际读取过的上下文证据仓库同样计入归属边界，防止跨仓上下文泄露。
        {
            let mut stmt = self
                .store
                .db
                .prepare("SELECT DISTINCT repo_id FROM context_evidence WHERE review_id=?1")?;
            let rows = stmt.query_map([review_id], |r| r.get::<_, String>(0))?;
            for row in rows {
                repo_ids.insert(row?);
            }
        }
        Ok(repo_ids)
    }

    /// 收集一次审查会话实际涉及的全部仓库 `common_dir_identity`。
    /// 对无法映射到 `repositories` 表的目标（如非 Git 目录审查）使用 `__NON_GIT__:<id>` 占位，确保单仓授权校验绝不会误放行。
    fn review_repo_common_identities(
        &self,
        review_id: &str,
        context_val: &Value,
    ) -> Result<Vec<String>> {
        let repo_ids = self.review_involved_repo_ids(review_id, context_val)?;
        let mut identities = std::collections::BTreeSet::new();
        for repo_id in repo_ids {
            let ident: Option<String> = self
                .store
                .db
                .query_row(
                    "SELECT common_dir_identity FROM repositories WHERE id=?1",
                    [&repo_id],
                    |r| r.get(0),
                )
                .optional()?;
            identities.insert(ident.unwrap_or_else(|| format!("__NON_GIT__:{repo_id}")));
        }
        Ok(identities.into_iter().collect())
    }

    /// 计算审查会话相对于所属工作空间根目录的严格范围路径集合（用于 MCP 子目录级授权隔离）：
    /// - 普通文件夹审查（`targetKind == "workspace"`）：要求 `paths` 非空且并入实际读取的 `context_evidence` 路径；
    /// - Git 仓库审查：将每个涉及仓库的物理根目录映射为相对工作空间根的路径；
    /// - 若覆盖整个工作空间（`paths` 为空、仓库根等于工作空间根）、涉及工作空间外仓库或无法确定边界，返回 `Ok(None)`（fail-closed）。
    fn review_workspace_scope_paths(
        &self,
        review_id: &str,
        ws_id: &str,
        context_val: &Value,
    ) -> Result<Option<Vec<String>>> {
        let repo_ids = self.review_involved_repo_ids(review_id, context_val)?;
        if repo_ids.is_empty() {
            return Ok(None);
        }
        let Ok(ws_root) = self.workspace_root(ws_id) else {
            return Ok(None);
        };
        let ws_root_canon = ws_root.canonicalize().ok();
        let context_repos = context_val.get("repositories").and_then(Value::as_array);
        let mut scope_paths = std::collections::BTreeSet::new();

        for repo_id in repo_ids {
            let ws_scope = if repo_id == ws_id {
                context_repos.and_then(|arr| {
                    arr.iter().find(|entry| {
                        entry.get("repoId").and_then(Value::as_str) == Some(ws_id)
                            && entry.get("targetKind").and_then(Value::as_str) == Some("workspace")
                    })
                })
            } else {
                None
            };
            if let Some(scope) = ws_scope {
                let prefixes = scope_dir_prefixes(scope);
                if prefixes.is_empty() {
                    return Ok(None);
                }
                for prefix in prefixes {
                    let norm = prefix.replace('\\', "/").trim_matches('/').to_string();
                    if norm.is_empty() {
                        return Ok(None);
                    }
                    scope_paths.insert(norm);
                }
                let mut stmt = self.store.db.prepare(
                    "SELECT DISTINCT path_key FROM context_evidence WHERE review_id=?1 AND repo_id=?2",
                )?;
                let keys = stmt
                    .query_map(params![review_id, ws_id], |r| r.get::<_, String>(0))?
                    .collect::<std::result::Result<Vec<_>, _>>()?;
                for path_key in keys {
                    let Ok(raw_path) = self.store.path(ws_id, &path_key) else {
                        return Ok(None);
                    };
                    let norm = String::from_utf8_lossy(&raw_path)
                        .replace('\\', "/")
                        .trim_matches('/')
                        .to_string();
                    if norm.is_empty() {
                        return Ok(None);
                    }
                    scope_paths.insert(norm);
                }
            } else {
                let Ok(repo_paths) = Git::paths(&self.store, &repo_id) else {
                    return Ok(None);
                };
                let rel_opt = repo_paths
                    .root
                    .canonicalize()
                    .ok()
                    .and_then(|rc| {
                        ws_root_canon
                            .as_ref()
                            .and_then(|wc| rc.strip_prefix(wc).ok().map(PathBuf::from))
                    })
                    .or_else(|| {
                        repo_paths
                            .root
                            .strip_prefix(&ws_root)
                            .ok()
                            .map(PathBuf::from)
                    });
                let Some(rel) = rel_opt else {
                    return Ok(None);
                };
                let norm = rel
                    .to_string_lossy()
                    .replace('\\', "/")
                    .trim_matches('/')
                    .to_string();
                if norm.is_empty() {
                    return Ok(None);
                }
                scope_paths.insert(norm);
            }
        }
        if scope_paths.is_empty() {
            Ok(None)
        } else {
            Ok(Some(scope_paths.into_iter().collect()))
        }
    }

    pub(super) fn report_method(&self, method: &str, p: &Value) -> Result<Value> {
        match method {
            "reports.list" => {
                let include_hook = p
                    .get("includeHook")
                    .and_then(Value::as_bool)
                    .unwrap_or(true);
                let trigger_filter = optional_string(p, "trigger")
                    .map(str::trim)
                    .filter(|s| !s.is_empty());
                if let Some(t) = trigger_filter
                    && !matches!(t, "desktop" | "cli" | "mcp" | "hook")
                {
                    return Err(invalid("trigger"));
                }
                let common_dir_filter = optional_string(p, "commonDirIdentity")
                    .map(str::trim)
                    .filter(|s| !s.is_empty());
                let workspace_subpath_filter = optional_string(p, "workspaceSubpath")
                    .map(|s| s.trim().replace('\\', "/").trim_matches('/').to_string())
                    .filter(|s| !s.is_empty());
                let limit = p
                    .get("limit")
                    .and_then(Value::as_u64)
                    .map(|n| n.clamp(1, 100) as usize)
                    .unwrap_or(100);
                let sql_limit: i64 =
                    if common_dir_filter.is_some() || workspace_subpath_filter.is_some() {
                        -1
                    } else {
                        (limit + 1) as i64
                    };
                let mut stmt = self.store.db.prepare(
                    "SELECT r.id,r.review_id,r.created_at,r.coverage_json,r.metadata_json,s.workspace_id,r.trigger,s.context_manifest_json \
                     FROM reports r JOIN review_sessions s ON s.id=r.review_id \
                     WHERE (?1 IS NULL OR s.workspace_id=?1) \
                       AND (?2 IS NULL OR r.created_at || r.id < ?2) \
                       AND (?3 OR r.trigger <> 'hook') \
                       AND (?4 IS NULL OR r.trigger = ?4) \
                     ORDER BY r.created_at DESC,r.id DESC LIMIT ?5",
                )?;
                let rows = stmt.query_map(
                    params![
                        optional_string(p, "workspaceId"),
                        optional_string(p, "cursor"),
                        include_hook,
                        trigger_filter,
                        sql_limit,
                    ],
                    |r| {
                        Ok((
                            r.get::<_, String>(0)?,
                            r.get::<_, String>(1)?,
                            r.get::<_, String>(2)?,
                            r.get::<_, String>(3)?,
                            r.get::<_, String>(4)?,
                            r.get::<_, String>(5)?,
                            r.get::<_, String>(6)?,
                            r.get::<_, String>(7)?,
                        ))
                    },
                )?;
                let mut reports = Vec::new();
                for row in rows {
                    let (id, review, time, coverage, metadata, ws, trigger, context_str) = row?;
                    if common_dir_filter.is_some() || workspace_subpath_filter.is_some() {
                        let ctx_val: Value =
                            serde_json::from_str(&context_str).unwrap_or(Value::Null);
                        if let Some(required_ident) = common_dir_filter {
                            let idents = self.review_repo_common_identities(&review, &ctx_val)?;
                            if idents.len() != 1 || idents[0] != required_ident {
                                continue;
                            }
                        }
                        if let Some(ref required_subpath) = workspace_subpath_filter {
                            let scope_paths =
                                self.review_workspace_scope_paths(&review, &ws, &ctx_val)?;
                            let within = scope_paths.as_ref().is_some_and(|paths| {
                                !paths.is_empty()
                                    && paths
                                        .iter()
                                        .all(|p| rel_matches_excluded_subdir(p, required_subpath))
                            });
                            if !within {
                                continue;
                            }
                        }
                    }
                    reports.push(json!({"id":id,"reviewId":review,"createdAt":time,"workspaceId":ws,"trigger":trigger,"coverage":serde_json::from_str::<Value>(&coverage)?,"metadata":serde_json::from_str::<Value>(&metadata)?}));
                    if reports.len() > limit {
                        break;
                    }
                }
                let next = if reports.len() > limit {
                    reports.truncate(limit);
                    reports.last().map(|r| {
                        format!(
                            "{}{}",
                            r["createdAt"].as_str().unwrap(),
                            r["id"].as_str().unwrap()
                        )
                    })
                } else {
                    None
                };
                Ok(json!({"items":reports,"nextCursor":next}))
            }
            "reports.get" => {
                let lookup_id = string(p, "reportId")?;
                let row: Option<(String,String,String,String,String,String,String)> = self.store.db.query_row(
                    "SELECT id,review_id,raw_markdown,coverage_json,metadata_json,created_at,trigger FROM reports WHERE id=?1 OR review_id=?1 LIMIT 1",
                    [lookup_id],
                    |r| Ok((r.get(0)?,r.get(1)?,r.get(2)?,r.get(3)?,r.get(4)?,r.get(5)?,r.get(6)?)),
                ).optional()?;
                let (report, review, markdown, coverage, metadata, time, trigger) = row
                    .ok_or_else(|| {
                        AppError::i18n("NOT_FOUND", "storage.recordNotFound", "记录不存在")
                    })?;
                let task = self.review_method("reviews.inspect", &json!({"reviewId":review}))?;
                let snaps = strings(&task, "snapshotIds")?
                    .iter()
                    .map(|id| self.snapshot(id))
                    .collect::<Result<Vec<_>>>()?;
                let metadata_val: Value = serde_json::from_str(&metadata)?;
                let batch_reports = if let Some(batch_id) = metadata_val
                    .get("batchId")
                    .and_then(Value::as_str)
                    .filter(|s| !s.is_empty())
                    && let Some(ws_id) = task.get("workspaceId").and_then(Value::as_str)
                {
                    let mut stmt = self.store.db.prepare(
                        "SELECT r.id, r.metadata_json, r.created_at FROM reports r JOIN review_sessions s ON s.id=r.review_id WHERE s.workspace_id=?1 AND json_extract(r.metadata_json, '$.batchId')=?2 ORDER BY r.created_at ASC, r.id ASC",
                    )?;
                    let rows = stmt.query_map(params![ws_id, batch_id], |r| {
                        Ok((
                            r.get::<_, String>(0)?,
                            r.get::<_, String>(1)?,
                            r.get::<_, String>(2)?,
                        ))
                    })?;
                    let mut siblings = Vec::new();
                    for row in rows {
                        let (sib_id, sib_meta_str, sib_created) = row?;
                        let sib_meta: Value =
                            serde_json::from_str(&sib_meta_str).unwrap_or(Value::Null);
                        let sib_model = sib_meta
                            .get("model")
                            .and_then(Value::as_str)
                            .unwrap_or("")
                            .to_string();
                        let sib_profile = sib_meta
                            .get("profileId")
                            .and_then(Value::as_str)
                            .map(String::from);
                        let mut entry = json!({
                            "id": sib_id,
                            "model": sib_model,
                            "createdAt": sib_created,
                        });
                        if let (Some(pid), Some(obj)) = (sib_profile, entry.as_object_mut()) {
                            obj.insert("profileId".to_string(), json!(pid));
                        }
                        siblings.push(entry);
                    }
                    if siblings.len() > 1 {
                        Some(siblings)
                    } else {
                        None
                    }
                } else {
                    None
                };
                let mut out = json!({"id":report,"reviewId":review,"rawMarkdown":markdown,"coverage":serde_json::from_str::<Value>(&coverage)?,"metadata":metadata_val,"trigger":trigger,"createdAt":time,"snapshots":snaps,"workspaceId":task["workspaceId"],"repositoryIdentities":task["repositoryIdentities"],"workspaceScopePaths":task["workspaceScopePaths"]});
                if let (Some(siblings), Some(obj)) = (batch_reports, out.as_object_mut()) {
                    obj.insert("batchReports".to_string(), Value::Array(siblings));
                }
                Ok(out)
            }
            "reports.delete" => {
                let report = string(p, "reportId")?;
                let tx = self.store.begin_immediate()?;
                let review: Option<String> = tx
                    .query_row("SELECT review_id FROM reports WHERE id=?1", [report], |r| {
                        r.get(0)
                    })
                    .optional()?;
                // Keep immutable snapshots referenced by drafts/operations/other reports.
                tx.execute("DELETE FROM scope_decisions WHERE report_id=?1", [report])?;
                tx.execute("DELETE FROM reports WHERE id=?1", [report])?;
                if let Some(review) = review {
                    // 报告删除后，对应会话已无产物，连同证据与快照引用一起回收。
                    tx.execute(
                        "DELETE FROM review_sessions WHERE id=?1 AND NOT EXISTS(SELECT 1 FROM reports WHERE review_id=?1)",
                        [review],
                    )?;
                }
                tx.commit()?;
                let _ = self.store.gc(GC_RETENTION_DAYS, GC_GRACE_SECONDS);
                Ok(Value::Null)
            }
            "reports.deleteBatch" => {
                let ids = strings(p, "reportIds")?;
                if ids.is_empty() || ids.len() > 500 {
                    return Err(invalid("reportIds"));
                }
                let tx = self.store.begin_immediate()?;
                let mut deleted = 0usize;
                let mut reviews: Vec<String> = Vec::new();
                for report in &ids {
                    if let Some(review) = tx
                        .query_row("SELECT review_id FROM reports WHERE id=?1", [report], |r| {
                            r.get(0)
                        })
                        .optional()?
                    {
                        reviews.push(review);
                    }
                    tx.execute("DELETE FROM scope_decisions WHERE report_id=?1", [report])?;
                    deleted += tx.execute("DELETE FROM reports WHERE id=?1", [report])?;
                }
                for review in reviews {
                    tx.execute(
                        "DELETE FROM review_sessions WHERE id=?1 AND NOT EXISTS(SELECT 1 FROM reports WHERE review_id=?1)",
                        [review],
                    )?;
                }
                tx.commit()?;
                let _ = self.store.gc(GC_RETENTION_DAYS, GC_GRACE_SECONDS);
                Ok(json!({ "deleted": deleted }))
            }
            "reports.readFile" => {
                let report = string(p, "reportId")?;
                let repo_id = string(p, "repoId")?;
                let raw = string(p, "path")?
                    .trim()
                    .replace('\\', "/")
                    .trim_start_matches("./")
                    .to_string();
                let path_bytes = raw.as_bytes();
                safe_relative(path_bytes)?;
                let (review_id, context_str): (String, String) = self.store.db.query_row(
                    "SELECT r.review_id, s.context_manifest_json FROM reports r JOIN review_sessions s ON s.id=r.review_id WHERE r.id=?1",
                    [report],
                    |r| Ok((r.get(0)?, r.get(1)?)),
                )?;
                let context: Value = serde_json::from_str(&context_str)?;
                let scope = context["repositories"]
                    .as_array()
                    .and_then(|a| a.iter().find(|r| r["repoId"] == repo_id))
                    .ok_or_else(|| {
                        AppError::i18n(
                            "FORBIDDEN_PATH",
                            "reviews.fileNotInReportScope",
                            "文件不属于该报告的审查范围",
                        )
                    })?;
                let fake_task = json!({"context": &context});
                if excluded(&fake_task, path_bytes) {
                    return Err(AppError::i18n(
                        "EXCLUDED_CONTENT",
                        "reviews.fileExcludedByPolicy",
                        "文件被本次任务的发送规则排除",
                    ));
                }
                let scope_prefixes = scope_dir_prefixes(scope);
                if !scope_prefixes.is_empty() && !path_matches_prefixes(path_bytes, &scope_prefixes)
                {
                    return Err(AppError::i18n(
                        "FORBIDDEN_PATH",
                        "reviews.fileNotInReportScope",
                        "文件不属于该报告的审查范围",
                    ));
                }
                let workspace_root = if scope["targetKind"].as_str() == Some("workspace") {
                    let ws_root = self.workspace_root(repo_id)?;
                    self.ensure_workspace_path_allowed(scope, repo_id, &ws_root, path_bytes)?;
                    Some(ws_root)
                } else {
                    None
                };
                let review_mode_str = context["reviewMode"].as_str().unwrap_or("staged");
                let use_tree = scope["source"].as_str() == Some("head")
                    || matches!(review_mode_str, "commit" | "staged")
                    || (review_mode_str == "range"
                        && scope["treeSource"].as_str() != Some("working"));
                let preferred_source = if use_tree { "index" } else { "working" };
                let path_key = self.store.token(repo_id, path_bytes)?;
                let existing: Option<(String, String)> = self
                    .store
                    .db
                    .query_row(
                        "SELECT digest,metadata_json FROM context_evidence WHERE review_id=?1 AND repo_id=?2 AND path_key=?3 ORDER BY CASE WHEN source=?4 THEN 0 ELSE 1 END, id ASC LIMIT 1",
                        params![review_id, repo_id, path_key, preferred_source],
                        |r| Ok((r.get(0)?, r.get(1)?)),
                    )
                    .optional()?;
                if let Some((hash, metadata)) = existing {
                    let bytes = self.store.read_blob(&hash)?;
                    let meta: Value = serde_json::from_str(&metadata)?;
                    let mode = meta["mode"].as_str().unwrap_or("unknown");
                    let mut content = crate::git::preview(&bytes, None, mode);
                    content.blob_id = Some(hash);
                    return value(content);
                }
                if review_mode_str != "codebase" {
                    // 优先从本次审查绑定的冻结快照内容库回读（涵盖 staged / commit / working-tree / range），
                    // 即使后续工作区文件被修改或删除仍展示精确冻结版本。
                    let snap_blob: Option<(String, String)> = self
                        .store
                        .db
                        .query_row(
                            "SELECT sf.after_blob, COALESCE(sf.after_mode, '100644') \
                             FROM review_snapshots rs \
                             JOIN snapshot_files sf ON sf.snapshot_id = rs.snapshot_id \
                             WHERE rs.review_id = ?1 AND rs.repo_id = ?2 AND sf.path_key = ?3 \
                               AND sf.after_blob IS NOT NULL \
                             LIMIT 1",
                            params![review_id, repo_id, path_key],
                            |r| Ok((r.get(0)?, r.get(1)?)),
                        )
                        .optional()?;
                    if let Some((hash, mode)) = snap_blob {
                        let bytes = self.store.read_blob(&hash)?;
                        let mut content = crate::git::preview(&bytes, None, &mode);
                        content.blob_id = Some(hash);
                        return value(content);
                    }
                }
                let root = match workspace_root {
                    Some(ws_root) => ws_root,
                    None => self.resolve_scope_root(scope, repo_id)?,
                };
                let content = if use_tree {
                    let tree = string(scope, "treeOid")?;
                    self.git()?
                        .tree_file(&self.store, &root, tree, path_bytes)?
                } else {
                    self.read_working(&root, path_bytes)?
                };
                if scope["targetKind"].as_str() == Some("workspace") && content.mode == "120000" {
                    return Err(AppError::i18n(
                        "FORBIDDEN_PATH",
                        "reviews.fileNotInReportScope",
                        "文件不属于该报告的审查范围",
                    ));
                }
                value(content)
            }
            _ => Err(invalid("report method")),
        }
    }
    fn context_scope(&self, p: &Value) -> Result<(Value, Value)> {
        let task = self.review_method(
            "reviews.inspect",
            &json!({"reviewId":string(p,"reviewId")?}),
        )?;
        if task["state"] != "running" {
            return Err(AppError::i18n(
                "CANCELLED",
                "reviews.reviewEndedNoRead",
                "审查已结束，不再读取源码",
            ));
        }
        let repo = string(p, "repoId")?;
        let scope = task["context"]["repositories"]
            .as_array()
            .and_then(|a| a.iter().find(|r| r["repoId"] == repo))
            .cloned()
            .ok_or_else(|| {
                AppError::i18n(
                    "FORBIDDEN_PATH",
                    "reviews.repoOutOfScope",
                    "模型不能访问任务范围外的仓库",
                )
            })?;
        Ok((task, scope))
    }
    fn context_paths(
        &self,
        repo: &str,
        scope: &Value,
        source: &str,
        extra_prefix: Option<&str>,
    ) -> Result<(Vec<Vec<u8>>, bool)> {
        let scope_prefixes = scope_dir_prefixes(scope);
        let (mut paths, truncated) = if scope["targetKind"].as_str() == Some("workspace") {
            let ws_root = self.workspace_root(repo)?;
            let excluded_subdirs = self.scope_excluded_subdirs(scope, repo, &ws_root)?;
            let walk_prefixes: Vec<String> = if let Some(extra) = extra_prefix {
                if scope_prefixes.is_empty() {
                    vec![extra.to_string()]
                } else {
                    let narrowed: Vec<String> = scope_prefixes
                        .iter()
                        .filter_map(|sp| {
                            if rel_matches_prefix(extra, sp) {
                                Some(extra.to_string())
                            } else if rel_matches_prefix(sp, extra) {
                                Some(sp.clone())
                            } else {
                                None
                            }
                        })
                        .collect();
                    if narrowed.is_empty() {
                        return Ok((Vec::new(), false));
                    }
                    narrowed
                }
            } else {
                scope_prefixes.clone()
            };
            self.list_workspace_paths(repo, &excluded_subdirs, &walk_prefixes)?
        } else {
            let tree_oid = if source == "working" {
                None
            } else {
                Some(string(scope, "treeOid")?)
            };
            (self.list_repo_paths(repo, source, tree_oid)?, false)
        };
        if !scope_prefixes.is_empty() {
            paths.retain(|p| path_matches_prefixes(p, &scope_prefixes));
        }
        Ok((paths, truncated))
    }
    pub(super) fn context_method(&self, method: &str, p: &Value) -> Result<Value> {
        let (task, scope) = self.context_scope(p)?;
        let repo = string(p, "repoId")?;
        let review_mode = task["context"]["reviewMode"].as_str().unwrap_or("staged");
        let raw_source = optional_string(p, "source").unwrap_or_else(|| {
            if review_mode == "codebase" {
                scope["source"].as_str().unwrap_or("working")
            } else {
                effective_tree_source(&scope)
            }
        });
        if !["index", "working", "head"].contains(&raw_source) {
            return Err(invalid("context source"));
        }
        if review_mode == "commit" && raw_source == "working" {
            return Err(AppError::i18n(
                "FORBIDDEN_PATH",
                "reviews.commitReviewNoWorking",
                "历史提交审查不读取当前工作区未提交文件，请使用 index（提交树）源",
            ));
        }
        if scope["targetKind"].as_str() == Some("workspace") && raw_source != "working" {
            return Err(AppError::i18n(
                "FORBIDDEN_PATH",
                "reviews.workspaceNoHead",
                "普通文件夹不支持按 HEAD 版本审查，请使用工作区文件",
            ));
        }
        if review_mode == "codebase"
            && scope["source"].as_str() == Some("head")
            && raw_source == "working"
        {
            return Err(AppError::i18n(
                "FORBIDDEN_PATH",
                "reviews.headCodebaseNoWorking",
                "本次仓库审查已固定为 HEAD 提交树，不能读取工作区未提交文件",
            ));
        }
        let source = if raw_source == "head" {
            "index"
        } else {
            raw_source
        };
        let reported_source = if source == "working" {
            "working"
        } else {
            effective_tree_source(&scope)
        };
        let evidence_source_label = evidence_source_label(&scope, source);
        let extra_prefix = normalize_optional_prefix(optional_string(p, "prefix"))?;
        if method == "context.list" {
            let (mut paths, paths_truncated) =
                self.context_paths(repo, &scope, source, extra_prefix.as_deref())?;
            if let Some(ref pref) = extra_prefix {
                let single = vec![pref.clone()];
                paths.retain(|item| path_matches_prefixes(item, &single));
            }
            paths.retain(|item| !excluded(&task, item));
            let total = paths.len();
            let offset = p["offset"].as_u64().unwrap_or(0) as usize;
            let page: Vec<&[u8]> = paths
                .iter()
                .skip(offset)
                .take(200)
                .map(Vec::as_slice)
                .collect();
            let keys = self.store.tokens(repo, &page)?;
            let items: Vec<Value> = page
                .into_iter()
                .zip(keys)
                .map(|(path, path_key)| {
                    json!({"pathKey": path_key, "path": String::from_utf8_lossy(path)})
                })
                .collect();
            return Ok(json!({
                "items": items,
                "nextOffset": if offset + 200 < total { Some(offset + 200) } else { None },
                "totalFiles": total,
                "truncated": paths_truncated,
                "source": reported_source,
            }));
        }
        if method == "context.collectLockfiles" {
            const MAX_LOCKFILES_PER_REPO: usize = 32;
            const MAX_LOCKFILE_BYTES: usize = 8 * 1024 * 1024;
            const LOCKFILE_NAMES: &[&str] = &[
                "package-lock.json",
                "pnpm-lock.yaml",
                "yarn.lock",
                "Cargo.lock",
                "go.sum",
                "requirements.txt",
                "uv.lock",
                "poetry.lock",
            ];
            const IGNORED_LOCKFILE_DIRS: &[&str] = &[
                "node_modules",
                "vendor",
                ".venv",
                "venv",
                "target",
                ".git",
                "dist",
                "build",
                "__pycache__",
            ];

            fn is_supported_lockfile_path(raw: &[u8]) -> bool {
                let Ok(s) = std::str::from_utf8(raw) else {
                    return false;
                };
                let mut parts = s.split('/');
                let Some(file_name) = parts.next_back() else {
                    return false;
                };
                if !LOCKFILE_NAMES.contains(&file_name) {
                    return false;
                }
                !parts.any(|dir| {
                    let lower = dir.to_ascii_lowercase();
                    IGNORED_LOCKFILE_DIRS.contains(&lower.as_str())
                })
            }

            struct SnapshotLockfileDiff {
                change_kind: String,
                after_kind: String,
                after_mode: String,
                before_blob: Option<String>,
                after_blob: Option<String>,
            }
            impl SnapshotLockfileDiff {
                fn is_deleted(&self) -> bool {
                    self.change_kind == "deleted" || self.after_kind == "absent"
                }
            }

            let review_id = string(p, "reviewId")?;
            // Look up snapshot_files BEFORE sorting/truncating so diff-touched lockfiles in deep
            // monorepo subdirectories are always prioritized ahead of untouched shallow lockfiles,
            // deleted lockfiles never fall back to post-capture disk files, and non-deleted diff
            // entries (including omitted/symlink/gitlink lockfiles) remain visible even if removed
            // from disk after capture or omitted by path truncation.
            let mut snapshot_diff_blobs =
                std::collections::HashMap::<Vec<u8>, SnapshotLockfileDiff>::new();
            {
                let mut stmt = self.store.db.prepare(
                    "SELECT sf.raw_path, sf.change_kind, COALESCE(sf.after_kind, ''), \
                            COALESCE(sf.after_mode, ''), sf.before_blob, sf.after_blob \
                     FROM review_snapshots rs \
                     JOIN snapshot_files sf ON sf.snapshot_id = rs.snapshot_id \
                     WHERE rs.review_id = ?1 AND rs.repo_id = ?2",
                )?;
                let rows = stmt.query_map(params![review_id, repo], |r| {
                    Ok((
                        r.get::<_, Vec<u8>>(0)?,
                        r.get::<_, String>(1)?,
                        r.get::<_, String>(2)?,
                        r.get::<_, String>(3)?,
                        r.get::<_, Option<String>>(4)?,
                        r.get::<_, Option<String>>(5)?,
                    ))
                })?;
                for row in rows {
                    let (raw_path, change_kind, after_kind, after_mode, before_blob, after_blob) =
                        row?;
                    if is_supported_lockfile_path(&raw_path) {
                        snapshot_diff_blobs.insert(
                            raw_path,
                            SnapshotLockfileDiff {
                                change_kind,
                                after_kind,
                                after_mode,
                                before_blob,
                                after_blob,
                            },
                        );
                    }
                }
            }

            let scope_prefixes = scope_dir_prefixes(&scope);
            let (mut paths, paths_truncated) = self.context_paths(repo, &scope, source, None)?;
            paths.retain(|item| {
                safe_relative(item).is_ok()
                    && is_supported_lockfile_path(item)
                    && !excluded(&task, item)
                    && !snapshot_diff_blobs
                        .get(item)
                        .is_some_and(SnapshotLockfileDiff::is_deleted)
            });
            let mut path_set: std::collections::HashSet<Vec<u8>> = paths.iter().cloned().collect();
            for (raw_path, diff) in &snapshot_diff_blobs {
                if !diff.is_deleted()
                    && safe_relative(raw_path).is_ok()
                    && !excluded(&task, raw_path)
                    && (scope_prefixes.is_empty()
                        || path_matches_prefixes(raw_path, &scope_prefixes))
                    && path_set.insert(raw_path.clone())
                {
                    paths.push(raw_path.clone());
                }
            }
            paths.sort_by(|a, b| {
                let a_touched = snapshot_diff_blobs.contains_key(a);
                let b_touched = snapshot_diff_blobs.contains_key(b);
                b_touched
                    .cmp(&a_touched)
                    .then_with(|| a.len().cmp(&b.len()))
                    .then_with(|| a.cmp(b))
            });

            let mut lockfile_cap_truncated = false;
            if paths.len() > MAX_LOCKFILES_PER_REPO {
                paths.truncate(MAX_LOCKFILES_PER_REPO);
                lockfile_cap_truncated = true;
            }

            let root = self.resolve_scope_root(&scope, repo)?;
            let mut tree_blobs: std::collections::HashMap<
                usize,
                std::result::Result<Vec<u8>, &'static str>,
            > = std::collections::HashMap::new();
            if source != "working" && !paths.is_empty() {
                let non_diff_paths: Vec<Vec<u8>> = paths
                    .iter()
                    .filter(|p| !snapshot_diff_blobs.contains_key(*p))
                    .cloned()
                    .collect();
                if !non_diff_paths.is_empty() {
                    let tree_oid = string(&scope, "treeOid")?;
                    let git = self.git()?;
                    let tree_entries =
                        git.tree_entries_all_for_paths(&root, tree_oid, &non_diff_paths)?;
                    let mut batch_indices: Vec<usize> = Vec::new();
                    let mut batch_items: Vec<(String, String)> = Vec::new();
                    for (idx, path) in paths.iter().enumerate() {
                        if snapshot_diff_blobs.contains_key(path) {
                            continue;
                        }
                        if let Some((oid, mode, kind)) = tree_entries.get(path) {
                            if kind != "blob" {
                                tree_blobs.insert(idx, Err("not_regular"));
                            } else if mode == "120000" {
                                tree_blobs.insert(idx, Err("symlink"));
                            } else {
                                batch_indices.push(idx);
                                batch_items.push((oid.clone(), mode.clone()));
                            }
                        } else {
                            tree_blobs.insert(idx, Err("missing"));
                        }
                    }
                    if !batch_items.is_empty() {
                        match git.read_blobs_batch(&root, &batch_items, MAX_LOCKFILE_BYTES) {
                            Ok(results) => {
                                for (idx, res) in batch_indices.into_iter().zip(results) {
                                    tree_blobs.insert(idx, res);
                                }
                            }
                            Err(_) => {
                                for idx in batch_indices {
                                    tree_blobs.insert(idx, Err("read_failed"));
                                }
                            }
                        }
                    }
                }
            }
            let working_dir = if source == "working" && !paths.is_empty() {
                Some(cap_std::fs::Dir::open_ambient_dir(
                    &root,
                    cap_std::ambient_authority(),
                )?)
            } else {
                None
            };

            let mut lockfiles = Vec::new();
            let mut skipped = Vec::new();
            for (idx, path) in paths.iter().enumerate() {
                let display_path = String::from_utf8_lossy(path).to_string();
                let diff_info = snapshot_diff_blobs.get(path);
                if diff_info.is_some_and(SnapshotLockfileDiff::is_deleted) {
                    continue;
                }
                let touched_in_diff = diff_info.is_some();

                let raw_bytes: std::result::Result<Vec<u8>, &'static str> =
                    if let Some(diff) = diff_info {
                        if diff.after_mode == "120000" {
                            Err("symlink")
                        } else if diff.after_kind == "gitlink" {
                            Err("not_regular")
                        } else if let Some(ref after_blob) = diff.after_blob {
                            match self.store.read_blob(after_blob) {
                                Ok(b) if b.len() <= MAX_LOCKFILE_BYTES => Ok(b),
                                Ok(_) => Err("size_limit"),
                                Err(_) => Err("read_failed"),
                            }
                        } else {
                            Err("omitted")
                        }
                    } else if source != "working" {
                        tree_blobs.remove(&idx).unwrap_or(Err("missing"))
                    } else if let Some(ref dir) = working_dir {
                        match safe_relative(path) {
                            Ok(rel) => {
                                let mut is_symlink = false;
                                let mut prefix = std::path::PathBuf::new();
                                for comp in rel.components() {
                                    prefix.push(comp.as_os_str());
                                    if dir
                                        .symlink_metadata(&prefix)
                                        .is_ok_and(|m| m.file_type().is_symlink())
                                    {
                                        is_symlink = true;
                                        break;
                                    }
                                }
                                if is_symlink {
                                    Err("symlink")
                                } else {
                                    match read_beneath_dir(dir, path, MAX_LOCKFILE_BYTES) {
                                        Ok(b) => Ok(b),
                                        Err(e) if e.code == "CONTENT_LIMIT" => Err("size_limit"),
                                        Err(e) if e.code == "UNSUPPORTED_CAPABILITY" => {
                                            Err("not_regular")
                                        }
                                        Err(_) => Err("read_failed"),
                                    }
                                }
                            }
                            Err(_) => Err("unsafe_path"),
                        }
                    } else {
                        Err("read_failed")
                    };

                let bytes = match raw_bytes {
                    Ok(b) => b,
                    Err(reason) => {
                        skipped.push(json!({ "path": display_path, "reason": reason }));
                        continue;
                    }
                };
                if bytes.contains(&0) {
                    skipped.push(json!({ "path": display_path, "reason": "binary" }));
                    continue;
                }
                let Ok(content) = String::from_utf8(bytes) else {
                    skipped.push(json!({ "path": display_path, "reason": "binary" }));
                    continue;
                };

                let (previous_content, previous_unavailable): (
                    Option<String>,
                    Option<&'static str>,
                ) = match diff_info {
                    Some(SnapshotLockfileDiff {
                        before_blob: Some(before_blob),
                        ..
                    }) => match self.store.read_blob(before_blob) {
                        Ok(b) if b.len() > MAX_LOCKFILE_BYTES => (None, Some("size_limit")),
                        Ok(b) if b.contains(&0) => (None, Some("binary")),
                        Ok(b) => match String::from_utf8(b) {
                            Ok(text) => (Some(text), None),
                            Err(_) => (None, Some("binary")),
                        },
                        Err(_) => (None, Some("read_failed")),
                    },
                    Some(SnapshotLockfileDiff {
                        change_kind,
                        before_blob: None,
                        ..
                    }) if change_kind == "added" => (Some(String::new()), None),
                    Some(_) => (None, Some("omitted")),
                    None => (None, None),
                };

                lockfiles.push(json!({
                    "path": display_path,
                    "content": content,
                    "touchedInDiff": touched_in_diff,
                    "previousContent": previous_content,
                    "previousUnavailable": previous_unavailable,
                }));
            }

            return Ok(json!({
                "source": reported_source,
                "lockfiles": lockfiles,
                "skipped": skipped,
                "truncated": paths_truncated || lockfile_cap_truncated,
                "pathsTruncated": paths_truncated,
                "lockfileCapTruncated": lockfile_cap_truncated,
            }));
        }
        if method == "context.search" {
            let query = string(p, "query")?;
            if query.len() < 2 || query.len() > 200 {
                return Err(invalid_i18n(
                    "reviews.searchQueryLength",
                    "搜索词长度应为 2–200",
                ));
            }
            let matcher = regex::RegexBuilder::new(&regex::escape(query))
                .case_insensitive(true)
                .build()
                .map_err(|_| invalid("query"))?;
            let review = string(p, "reviewId")?;
            let scope_prefixes = scope_dir_prefixes(&scope);

            // 一次性查出当前审查已冻结的证据（按 raw_path 索引），避免未命中文件也写入 path_tokens 或 context_evidence。
            let mut existing_by_path =
                std::collections::HashMap::<Vec<u8>, (String, String, String)>::new();
            {
                let mut stmt = self.store.db.prepare(
                    "SELECT t.raw_path, e.path_key, e.digest, e.metadata_json FROM context_evidence e JOIN path_tokens t ON t.id=e.path_key AND t.owner_id=e.repo_id WHERE e.review_id=?1 AND e.repo_id=?2 AND e.source=?3",
                )?;
                let rows = stmt.query_map(params![review, repo, source], |r| {
                    Ok((
                        r.get::<_, Vec<u8>>(0)?,
                        r.get::<_, String>(1)?,
                        r.get::<_, String>(2)?,
                        r.get::<_, String>(3)?,
                    ))
                })?;
                for row in rows {
                    let (raw_path, path_key, hash, metadata) = row?;
                    existing_by_path.insert(raw_path, (path_key, hash, metadata));
                }
            }

            let root = self.resolve_scope_root(&scope, repo)?;
            let mut matches = Vec::new();
            let mut examined = 0usize;

            let complete = if source != "working" {
                // index/head 源直接用 `git grep -l -I -z -F -i <treeOid>` 在 C 层多线程搜索整棵冻结树：
                // 彻底消除 500 文件字母序截断与大小写敏感漏检，且在读入内容前严格按 exclusions 过滤隐私文件。
                let tree_oid = string(&scope, "treeOid")?;
                let grep_pathspecs: Vec<String> = if let Some(ref pref) = extra_prefix {
                    if scope_prefixes.is_empty()
                        || scope_prefixes
                            .iter()
                            .any(|sp| pref == sp || pref.starts_with(&format!("{sp}/")))
                    {
                        vec![pref.clone()]
                    } else {
                        scope_prefixes.clone()
                    }
                } else {
                    scope_prefixes.clone()
                };
                let mut hit_paths =
                    self.git()?
                        .grep_tree_files(&root, tree_oid, query, &grep_pathspecs)?;
                hit_paths.retain(|item| {
                    safe_relative(item).is_ok()
                        && (scope_prefixes.is_empty()
                            || path_matches_prefixes(item, &scope_prefixes))
                        && extra_prefix.as_ref().is_none_or(|pref| {
                            path_matches_prefixes(item, std::slice::from_ref(pref))
                        })
                        && !excluded(&task, item)
                });
                let total_hits = hit_paths.len();
                let mut processed_hits = 0usize;
                for chunk in hit_paths.chunks(40) {
                    if matches.len() >= 20 {
                        break;
                    }
                    let uncached: Vec<Vec<u8>> = chunk
                        .iter()
                        .filter(|path| !existing_by_path.contains_key(*path))
                        .cloned()
                        .collect();
                    let mut batch_previews = std::collections::HashMap::<Vec<u8>, Content>::new();
                    if !uncached.is_empty() {
                        let entries = self
                            .git()?
                            .tree_entries_for_paths(&root, tree_oid, &uncached)?;
                        let mut batch_paths = Vec::new();
                        let mut batch_items = Vec::new();
                        for path in &uncached {
                            if let Some((oid, mode)) = entries.get(path) {
                                batch_paths.push(path.clone());
                                batch_items.push((oid.clone(), mode.clone()));
                            }
                        }
                        if !batch_items.is_empty() {
                            let previews =
                                self.git()?.objects_batch_preview(&root, &batch_items)?;
                            for (path, item) in batch_paths.into_iter().zip(previews) {
                                if let Some(content) = item {
                                    batch_previews.insert(path, content);
                                }
                            }
                        }
                    }
                    for path in chunk {
                        processed_hits += 1;
                        examined += 1;
                        let (existing_key, content) =
                            if let Some((path_key, hash, metadata)) = existing_by_path.get(path) {
                                let bytes = self.store.read_blob(hash)?;
                                let meta: Value = serde_json::from_str(metadata)?;
                                let mode = meta["mode"].as_str().unwrap_or("unknown");
                                let mut c = crate::git::preview(&bytes, None, mode);
                                c.blob_id = Some(hash.clone());
                                (Some(path_key.clone()), c)
                            } else if let Some(c) = batch_previews.remove(path) {
                                (None, c)
                            } else {
                                continue;
                            };
                        if content.truncated
                            || content.binary
                            || content.kind == "gitlink"
                            || content.kind == "absent"
                        {
                            continue;
                        }
                        if let Some(text) = &content.text {
                            let lines: Vec<_> = text
                                .lines()
                                .enumerate()
                                .filter(|(_, l)| matcher.is_match(l))
                                .take(5)
                                .map(|(i, l)| {
                                    json!({"line": i + 1, "text": l.chars().take(300).collect::<String>()})
                                })
                                .collect();
                            if !lines.is_empty() {
                                let (path_key, digest) = if let Some(key) = existing_key {
                                    (key, content.blob_id)
                                } else {
                                    let key = self.store.token(repo, path)?;
                                    let stored = self.store.put_blob(
                                        text.as_bytes(),
                                        content.git_oid.clone(),
                                        &content.mode,
                                    )?;
                                    let hash = stored.blob_id.clone().ok_or_else(|| {
                                        AppError::i18n(
                                            "STORAGE_ERROR",
                                            "storage.missingContentDigest",
                                            "内容摘要缺失",
                                        )
                                    })?;
                                    self.store.db.execute(
                                        "INSERT OR IGNORE INTO context_evidence VALUES (?1,?2,?3,?4,?5,?6,?7)",
                                        params![
                                            id(),
                                            review,
                                            repo,
                                            key,
                                            source,
                                            hash,
                                            json!({
                                                "capturedAt": now(),
                                                "path": String::from_utf8_lossy(path),
                                                "mode": content.mode,
                                                "source": evidence_source_label,
                                                "notPartOfStagedChanges": task["context"]["reviewMode"] != "codebase",
                                            })
                                            .to_string(),
                                        ],
                                    )?;
                                    (key, Some(hash))
                                };
                                matches.push(json!({"pathKey": path_key, "path": String::from_utf8_lossy(path), "lines": lines, "digest": digest}));
                            }
                        }
                        if matches.len() >= 20 {
                            break;
                        }
                    }
                }
                processed_hits == total_hits
            } else {
                // working 源保留 cap-std 目录能力边界，提升扫描上限至 5000 文件 + 5 秒预算，并统一忽略大小写。
                const WORKING_SEARCH_MAX_FILES: usize = 5_000;
                const WORKING_SEARCH_TIMEOUT: Duration = Duration::from_secs(5);
                let (mut paths, paths_truncated) =
                    self.context_paths(repo, &scope, source, extra_prefix.as_deref())?;
                if let Some(ref pref) = extra_prefix {
                    let single = vec![pref.clone()];
                    paths.retain(|item| path_matches_prefixes(item, &single));
                }
                paths.retain(|item| !excluded(&task, item));
                let total = paths.len();
                let candidates: &[Vec<u8>] = &paths[..paths.len().min(WORKING_SEARCH_MAX_FILES)];
                let started = Instant::now();
                for path in candidates {
                    if examined > 0 && started.elapsed() > WORKING_SEARCH_TIMEOUT {
                        break;
                    }
                    examined += 1;
                    let (existing_key, content) =
                        if let Some((path_key, hash, metadata)) = existing_by_path.get(path) {
                            let bytes = self.store.read_blob(hash)?;
                            let meta: Value = serde_json::from_str(metadata)?;
                            let mode = meta["mode"].as_str().unwrap_or("unknown");
                            let mut c = crate::git::preview(&bytes, None, mode);
                            c.blob_id = Some(hash.clone());
                            (Some(path_key.clone()), c)
                        } else {
                            match self.read_working(&root, path) {
                                Ok(c) => (None, c),
                                Err(e)
                                    if ["CONTENT_LIMIT", "UNSUPPORTED_CAPABILITY"]
                                        .contains(&e.code.as_str()) =>
                                {
                                    continue;
                                }
                                Err(e) => return Err(e),
                            }
                        };
                    if content.truncated
                        || content.binary
                        || content.kind == "gitlink"
                        || content.kind == "absent"
                    {
                        continue;
                    }
                    if let Some(text) = &content.text {
                        let lines: Vec<_> = text
                            .lines()
                            .enumerate()
                            .filter(|(_, l)| matcher.is_match(l))
                            .take(5)
                            .map(|(i, l)| {
                                json!({"line": i + 1, "text": l.chars().take(300).collect::<String>()})
                            })
                            .collect();
                        if !lines.is_empty() {
                            let (path_key, digest) = if let Some(key) = existing_key {
                                (key, content.blob_id)
                            } else {
                                let key = self.store.token(repo, path)?;
                                let stored = self.store.put_blob(
                                    text.as_bytes(),
                                    content.git_oid.clone(),
                                    &content.mode,
                                )?;
                                let hash = stored.blob_id.clone().ok_or_else(|| {
                                    AppError::i18n(
                                        "STORAGE_ERROR",
                                        "storage.missingContentDigest",
                                        "内容摘要缺失",
                                    )
                                })?;
                                self.store.db.execute(
                                    "INSERT OR IGNORE INTO context_evidence VALUES (?1,?2,?3,?4,?5,?6,?7)",
                                    params![
                                        id(),
                                        review,
                                        repo,
                                        key,
                                        source,
                                        hash,
                                        json!({
                                            "capturedAt": now(),
                                            "path": String::from_utf8_lossy(path),
                                            "mode": content.mode,
                                            "source": evidence_source_label,
                                            "notPartOfStagedChanges": task["context"]["reviewMode"] != "codebase",
                                        })
                                        .to_string(),
                                    ],
                                )?;
                                (key, Some(hash))
                            };
                            matches.push(json!({"pathKey": path_key, "path": String::from_utf8_lossy(path), "lines": lines, "digest": digest}));
                        }
                    }
                    if matches.len() >= 20 {
                        break;
                    }
                }
                examined == total && !paths_truncated
            };
            return Ok(json!({
                "matches": matches,
                "examinedFiles": examined,
                "complete": complete,
                "source": reported_source,
                "limitation": "搜索受单次命中条数与预览字节限制；命中内容已冻结，未证明模型已充分分析",
            }));
        }
        let start_line = optional_line_number(p, "startLine")?;
        let end_line = optional_line_number(p, "endLine")?;
        if let (Some(s), Some(e)) = (start_line, end_line)
            && e < s
        {
            return Err(invalid_i18n(
                "reviews.endLineBeforeStart",
                "endLine 不能小于 startLine",
            ));
        }
        if start_line.is_some() || end_line.is_some() || review_mode == "codebase" {
            return self.read_context_sliced(p, &task, &scope, source, start_line, end_line);
        }
        value(self.read_context(p, &task, &scope, source, true)?)
    }
    fn read_context_sliced(
        &self,
        p: &Value,
        task: &Value,
        scope: &Value,
        source: &str,
        start_line: Option<u32>,
        end_line: Option<u32>,
    ) -> Result<Value> {
        let review = string(p, "reviewId")?;
        let repo = string(p, "repoId")?;
        let key = string(p, "pathKey")?;
        let path = self.store.path(repo, key)?;
        let scope_prefixes = scope_dir_prefixes(scope);
        if !scope_prefixes.is_empty() && !path_matches_prefixes(&path, &scope_prefixes) {
            return Err(AppError::i18n(
                "FORBIDDEN_PATH",
                "reviews.fileNotInReportScope",
                "文件不属于该报告的审查范围",
            ));
        }
        if excluded(task, &path) {
            return Err(AppError::i18n(
                "EXCLUDED_CONTENT",
                "reviews.fileExcludedByPolicy",
                "文件被本次任务的发送规则排除",
            ));
        }
        if scope["targetKind"].as_str() == Some("workspace") {
            let ws_root = self.workspace_root(repo)?;
            self.ensure_workspace_path_allowed(scope, repo, &ws_root, &path)?;
        }
        let existing: Option<(String, String)> = self
            .store
            .db
            .query_row(
                "SELECT digest,metadata_json FROM context_evidence WHERE review_id=?1 AND repo_id=?2 AND path_key=?3 AND source=?4",
                params![review, repo, key, source],
                |r| Ok((r.get(0)?, r.get(1)?)),
            )
            .optional()?;
        let (hash, mode, bytes) = if let Some((hash, metadata)) = existing {
            let bytes = self.store.read_blob(&hash)?;
            let meta: Value = serde_json::from_str(&metadata)?;
            let mode = meta["mode"].as_str().unwrap_or("unknown").to_string();
            (hash, mode, bytes)
        } else {
            let root = self.resolve_scope_root(scope, repo)?;
            let stored = if source == "working" {
                Git::working_file_persisted(&self.store, &root, &path)?
            } else {
                self.git()?.tree_file_persisted(
                    &self.store,
                    &root,
                    string(scope, "treeOid")?,
                    &path,
                )?
            };
            if stored.kind == "absent" {
                return Ok(json!({
                    "kind": "absent",
                    "path": String::from_utf8_lossy(&path),
                    "text": null,
                    "totalLines": 0,
                    "truncated": false,
                }));
            }
            if scope["targetKind"].as_str() == Some("workspace") && stored.mode == "120000" {
                return Err(AppError::i18n(
                    "FORBIDDEN_PATH",
                    "reviews.fileNotInReportScope",
                    "文件不属于该报告的审查范围",
                ));
            }
            if stored.binary || stored.kind == "gitlink" {
                return Err(AppError::i18n(
                    "UNSUPPORTED_CAPABILITY",
                    "reviews.contextNotText",
                    "补充上下文不是普通文本",
                ));
            }
            let hash = stored.blob_id.clone().ok_or_else(|| {
                AppError::i18n(
                    "STORAGE_ERROR",
                    "storage.missingContentDigest",
                    "内容摘要缺失",
                )
            })?;
            self.store.db.execute(
                "INSERT OR IGNORE INTO context_evidence VALUES (?1,?2,?3,?4,?5,?6,?7)",
                params![
                    id(),
                    review,
                    repo,
                    key,
                    source,
                    hash,
                    json!({
                        "capturedAt": now(),
                        "path": String::from_utf8_lossy(&path),
                        "mode": stored.mode,
                        "source": evidence_source_label(scope, source),
                        "notPartOfStagedChanges": task["context"]["reviewMode"] != "codebase",
                    })
                    .to_string(),
                ],
            )?;
            let bytes = self.store.read_blob(&hash)?;
            (hash, stored.mode, bytes)
        };
        let full_text = String::from_utf8(bytes).map_err(|_| {
            AppError::i18n(
                "UNSUPPORTED_CAPABILITY",
                "reviews.contextNotUtf8",
                "补充上下文不是有效 UTF-8 文本",
            )
        })?;
        let all_lines: Vec<&str> = full_text.lines().collect();
        let total_lines = all_lines.len();
        if total_lines == 0 {
            return Ok(json!({
                "kind": "stored",
                "blobId": hash,
                "mode": mode,
                "path": String::from_utf8_lossy(&path),
                "byteLength": full_text.len(),
                "binary": false,
                "text": "",
                "totalLines": 0,
                "startLine": 1,
                "endLine": 0,
                "truncated": false,
                "nextStartLine": null,
            }));
        }
        let start = (start_line.unwrap_or(1) as usize).max(1);
        if start > total_lines {
            return Ok(json!({
                "kind": "stored",
                "blobId": hash,
                "mode": mode,
                "path": String::from_utf8_lossy(&path),
                "byteLength": full_text.len(),
                "binary": false,
                "text": "",
                "totalLines": total_lines,
                "startLine": start,
                "endLine": total_lines,
                "truncated": false,
                "nextStartLine": null,
            }));
        }
        let requested_end = end_line
            .map(|e| (e as usize).min(total_lines))
            .unwrap_or(total_lines);
        let mut out = String::new();
        let mut actual_end = start - 1;
        let mut capped = false;
        for (idx, line) in all_lines[start - 1..requested_end].iter().enumerate() {
            let line_no = start + idx;
            let extra = line.len() + usize::from(!out.is_empty());
            if !out.is_empty() && out.len() + extra > PREVIEW_BYTES {
                capped = true;
                break;
            }
            if !out.is_empty() {
                out.push('\n');
            }
            if line.len() > PREVIEW_BYTES {
                let mut end = PREVIEW_BYTES;
                while !line.is_char_boundary(end) {
                    end -= 1;
                }
                out.push_str(&line[..end]);
                actual_end = line_no;
                capped = true;
                break;
            }
            out.push_str(line);
            actual_end = line_no;
        }
        let next_start = if actual_end < total_lines {
            Some(actual_end + 1)
        } else {
            None
        };
        Ok(json!({
            "kind": "stored",
            "blobId": hash,
            "mode": mode,
            "path": String::from_utf8_lossy(&path),
            "byteLength": full_text.len(),
            "binary": false,
            "text": out,
            "totalLines": total_lines,
            "startLine": start,
            "endLine": actual_end,
            "truncated": capped || actual_end < requested_end,
            "nextStartLine": next_start,
        }))
    }
    fn read_context(
        &self,
        p: &Value,
        task: &Value,
        scope: &Value,
        source: &str,
        persist: bool,
    ) -> Result<Content> {
        let review = string(p, "reviewId")?;
        let repo = string(p, "repoId")?;
        let key = string(p, "pathKey")?;
        let path = self.store.path(repo, key)?;
        let scope_prefixes = scope_dir_prefixes(scope);
        if !scope_prefixes.is_empty() && !path_matches_prefixes(&path, &scope_prefixes) {
            return Err(AppError::i18n(
                "FORBIDDEN_PATH",
                "reviews.fileNotInReportScope",
                "文件不属于该报告的审查范围",
            ));
        }
        if excluded(task, &path) {
            return Err(AppError::i18n(
                "EXCLUDED_CONTENT",
                "reviews.fileExcludedByPolicy",
                "文件被本次任务的发送规则排除",
            ));
        }
        if scope["targetKind"].as_str() == Some("workspace") {
            let ws_root = self.workspace_root(repo)?;
            self.ensure_workspace_path_allowed(scope, repo, &ws_root, &path)?;
        }
        let existing:Option<(String,String)>=self.store.db.query_row("SELECT digest,metadata_json FROM context_evidence WHERE review_id=?1 AND repo_id=?2 AND path_key=?3 AND source=?4",params![review,repo,key,source],|r|Ok((r.get(0)?,r.get(1)?))).optional()?;
        if let Some((hash, metadata)) = existing {
            let bytes = self.store.read_blob(&hash)?;
            let meta: Value = serde_json::from_str(&metadata)?;
            // 旧版本证据没有记录 mode；工作区来源的 mode 也无法从任何快照回填。
            // 用 unknown 明确表示不可知，而不是伪装成 100644。
            let mode = meta["mode"].as_str().unwrap_or("unknown");
            let mut content = crate::git::preview(&bytes, None, mode);
            content.blob_id = Some(hash);
            return Ok(content);
        }
        let root = self.resolve_scope_root(scope, repo)?;
        let mut content = if source == "working" {
            self.read_working(&root, &path)?
        } else {
            self.git()?
                .tree_file(&self.store, &root, string(scope, "treeOid")?, &path)?
        };
        if scope["targetKind"].as_str() == Some("workspace") && content.mode == "120000" {
            return Err(AppError::i18n(
                "FORBIDDEN_PATH",
                "reviews.fileNotInReportScope",
                "文件不属于该报告的审查范围",
            ));
        }
        if content.truncated {
            return Err(AppError::i18n(
                "CONTENT_LIMIT",
                "reviews.contextExceedsLimit",
                "补充文件超出单次上下文限制，未发送截断内容",
            ));
        }
        if content.binary || content.kind == "gitlink" {
            return Err(AppError::i18n(
                "UNSUPPORTED_CAPABILITY",
                "reviews.contextNotText",
                "补充上下文不是普通文本",
            ));
        }
        if persist && content.kind != "absent" {
            let text = content
                .text
                .as_ref()
                .ok_or_else(|| invalid_i18n("reviews.missingText", "缺少文本"))?;
            let stored =
                self.store
                    .put_blob(text.as_bytes(), content.git_oid.clone(), &content.mode)?;
            let hash = stored.blob_id.as_ref().unwrap();
            self.store.db.execute("INSERT OR IGNORE INTO context_evidence VALUES (?1,?2,?3,?4,?5,?6,?7)",params![id(),review,repo,key,source,hash,json!({"capturedAt":now(),"path":String::from_utf8_lossy(&path),"mode":content.mode,"source":evidence_source_label(scope, source),"notPartOfStagedChanges":true}).to_string()])?;
            content.blob_id = Some(hash.clone());
        }
        Ok(content)
    }
    pub(super) fn run_method(&self, method: &str, p: &Value) -> Result<Value> {
        match method {
            "runs.create" => {
                let run = id();
                let kind = string(p, "kind")?;
                let owner = string(p, "ownerId")?;
                let sql = match kind {
                    "review" => "SELECT EXISTS(SELECT 1 FROM review_sessions WHERE id=?1)",
                    "message" => "SELECT EXISTS(SELECT 1 FROM message_drafts WHERE id=?1)",
                    "rule-inference" => "SELECT EXISTS(SELECT 1 FROM repositories WHERE id=?1)",
                    _ => return Err(invalid("run kind")),
                };
                if !self
                    .store
                    .db
                    .query_row(sql, [owner], |r| r.get::<_, bool>(0))?
                {
                    return Err(invalid_i18n("reviews.runOwnerNotFound", "任务归属不存在"));
                }
                self.store.db.execute("INSERT INTO executor_runs (id,task_id,owner_kind,owner_id,executor_profile_id,attempt_number,state,input_hash,profile_snapshot_json,owner_session,created_at) VALUES (?1,?1,?2,?3,?4,1,'running',?5,?6,?7,?8)",params![run,kind,owner,string(p,"profileId")?,string(p,"inputHash")?,p["profileSnapshot"].to_string(),self.session(),now()])?;
                Ok(json!({"runId":run}))
            }
            "runs.finish" => {
                let state = string(p, "state")?;
                if !["completed", "failed", "cancelled"].contains(&state) {
                    return Err(invalid("run state"));
                }
                let output = if let Some(text) = optional_string(p, "output") {
                    Some(self.store.put_blob(text.as_bytes(), None, "100644")?)
                } else {
                    None
                };
                let manifest = json!({"content":output,"inputVersions":p["inputVersions"]});
                let changed = self.store.db.execute("UPDATE executor_runs SET state=?1,usage_json=?2,error_json=?3,output_manifest_json=?4,finished_at=?5 WHERE id=?6 AND state='running'",params![state,p["usage"].to_string(),p["error"].to_string(),manifest.to_string(),now(),string(p,"runId")?])?;
                if changed != 1 {
                    return Err(AppError::i18n(
                        "STATE_CHANGED",
                        "reviews.runAlreadyEnded",
                        "任务不存在或已结束",
                    ));
                }
                Ok(manifest)
            }
            "runs.get" => {
                let manifest: Value = self.store.get_json(
                    "SELECT output_manifest_json FROM executor_runs WHERE id=?1",
                    string(p, "runId")?,
                )?;
                let output = if manifest["content"].is_null() {
                    None
                } else {
                    Some(self.store.hydrate(
                        &serde_json::from_value(manifest["content"].clone())?,
                        PREVIEW_BYTES,
                    )?)
                };
                Ok(json!({"output":output,"inputVersions":manifest["inputVersions"]}))
            }
            _ => Err(invalid("run method")),
        }
    }
}

fn effective_tree_source(scope: &Value) -> &'static str {
    if scope["treeSource"].as_str() == Some("working") {
        "working"
    } else if scope["treeSource"].as_str() == Some("head")
        || scope["source"].as_str() == Some("head")
    {
        "head"
    } else {
        "index"
    }
}

fn evidence_source_label(scope: &Value, source: &str) -> &'static str {
    if source == "working" {
        "frozen-working"
    } else if effective_tree_source(scope) == "head" {
        "head-tree"
    } else {
        "index-tree"
    }
}

fn optional_line_number(p: &Value, key: &str) -> Result<Option<u32>> {
    match p.get(key) {
        None | Some(Value::Null) => Ok(None),
        Some(v) => {
            let n = v
                .as_u64()
                .and_then(|n| u32::try_from(n).ok())
                .filter(|&n| n >= 1)
                .ok_or_else(|| invalid(key))?;
            Ok(Some(n))
        }
    }
}

fn normalize_single_prefix(raw: &str) -> Result<String> {
    let cleaned = raw.trim().replace('\\', "/").trim_matches('/').to_string();
    if cleaned.is_empty() || cleaned.len() > 500 || cleaned.contains('\0') {
        return Err(invalid_i18n("reviews.invalidDirFilter", "目录过滤路径无效"));
    }
    if cleaned
        .split('/')
        .any(|seg| seg.is_empty() || seg == "." || seg == "..")
    {
        return Err(invalid_i18n(
            "reviews.dirFilterRelativeSegment",
            "目录过滤路径不能包含相对跳转",
        ));
    }
    Ok(cleaned)
}

fn normalize_optional_prefix(raw: Option<&str>) -> Result<Option<String>> {
    match raw.map(str::trim).filter(|s| !s.is_empty()) {
        None => Ok(None),
        Some(s) => Ok(Some(normalize_single_prefix(s)?)),
    }
}

const MAX_CODEBASE_SCOPE_PATHS: usize = 200;

fn normalize_dir_prefixes(raw: Option<&Value>) -> Result<Vec<String>> {
    let Some(val) = raw.filter(|v| !v.is_null()) else {
        return Ok(Vec::new());
    };
    let arr = val.as_array().ok_or_else(|| invalid("paths"))?;
    if arr.len() > MAX_CODEBASE_SCOPE_PATHS {
        return Err(AppError::i18n(
            "INVALID_ARGUMENT",
            "reviews.tooManyScopePaths",
            format!("单个仓库最多指定 {MAX_CODEBASE_SCOPE_PATHS} 个审查路径，请改选上级目录或整仓"),
        )
        .with_params([("limit", MAX_CODEBASE_SCOPE_PATHS.to_string())]));
    }
    let mut normalized = Vec::with_capacity(arr.len());
    for item in arr {
        let s = item.as_str().ok_or_else(|| invalid("paths"))?;
        normalized.push(normalize_single_prefix(s)?);
    }
    normalized.sort();
    normalized.dedup();
    // 去掉已被父目录覆盖的子目录前缀。
    let mut compact: Vec<String> = Vec::with_capacity(normalized.len());
    for prefix in normalized {
        if compact.iter().any(|parent| {
            prefix.starts_with(parent.as_str())
                && prefix.as_bytes().get(parent.len()) == Some(&b'/')
        }) {
            continue;
        }
        compact.push(prefix);
    }
    Ok(compact)
}

fn scope_dir_prefixes(scope: &Value) -> Vec<String> {
    scope["paths"]
        .as_array()
        .map(|arr| {
            arr.iter()
                .filter_map(Value::as_str)
                .map(String::from)
                .collect()
        })
        .unwrap_or_default()
}

fn rel_matches_prefix(rel_norm: &str, prefix: &str) -> bool {
    if cfg!(windows) {
        let rel_l = rel_norm.to_lowercase();
        let pref_l = prefix.to_lowercase();
        rel_l == pref_l
            || (rel_l.starts_with(pref_l.as_str())
                && rel_l.as_bytes().get(pref_l.len()) == Some(&b'/'))
    } else {
        rel_norm == prefix
            || (rel_norm.starts_with(prefix)
                && rel_norm.as_bytes().get(prefix.len()) == Some(&b'/'))
    }
}

/// 工作空间隔离边界（已登记子仓库）的前缀匹配：在 Windows 与 macOS 默认大小写不敏感文件系统上
/// 做大小写折叠，避免通过 `Repo/secret.txt` 等变体大小写绕过子仓库隔离。
fn rel_matches_excluded_subdir(rel_norm: &str, prefix: &str) -> bool {
    if cfg!(any(windows, target_os = "macos")) {
        let rel_l = rel_norm.to_lowercase();
        let pref_l = prefix.to_lowercase();
        rel_l == pref_l
            || (rel_l.starts_with(pref_l.as_str())
                && rel_l.as_bytes().get(pref_l.len()) == Some(&b'/'))
    } else {
        rel_norm == prefix
            || (rel_norm.starts_with(prefix)
                && rel_norm.as_bytes().get(prefix.len()) == Some(&b'/'))
    }
}

fn dir_could_match_prefixes(dir_norm: &str, prefixes: &[String]) -> bool {
    prefixes
        .iter()
        .any(|p| rel_matches_prefix(dir_norm, p) || rel_matches_prefix(p, dir_norm))
}

fn path_matches_prefixes(path: &[u8], prefixes: &[String]) -> bool {
    if prefixes.is_empty() {
        return true;
    }
    let norm = String::from_utf8_lossy(path).replace('\\', "/");
    prefixes.iter().any(|p| rel_matches_prefix(&norm, p))
}

fn excluded(task: &Value, path: &[u8]) -> bool {
    let patterns: Vec<String> = task["context"]["policy"]["exclusions"]
        .as_array()
        .map(|arr| {
            arr.iter()
                .filter_map(Value::as_str)
                .map(String::from)
                .collect()
        })
        .unwrap_or_default();
    excluded_by_patterns(&patterns, path)
}

#[cfg(test)]
mod exclusion_tests {
    use super::*;
    #[test]
    fn exclusions_match_desktop_contract() {
        let cases: Vec<(String, String, bool)> =
            serde_json::from_str(include_str!("../../../tests/fixtures/exclusions.json")).unwrap();
        for (path, pattern, expected) in cases {
            let task = json!({"context":{"policy":{"exclusions":[pattern]}}});
            assert_eq!(excluded(&task, path.as_bytes()), expected, "{path}: {task}");
        }
    }
}
