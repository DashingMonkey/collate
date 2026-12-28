use super::*;

pub const DEFAULT_MESSAGE_RULE_PROMPT: &str = r#"根据已暂存的变更生成一条 Git 提交信息，严格遵循以下规则：

1. 标题行使用 Conventional Commits 格式：type(scope): 摘要
   - type 限定为：feat, fix, docs, style, refactor, perf, test, build, ci, chore, revert
   - scope 用小写英文表示本次变更最核心的模块（如 auth、api、ui），无法确定时省略
   - 摘要使用中文，以动词开头，不超过 50 字，结尾不加句号
2. 标题后空一行，正文使用要点列表（变更极简单时可省略正文，只保留标题）：
   - 每条明细必须以连字符加空格 "- " 开头，禁止使用数字编号、星号或无前缀段落
   - 按逻辑变更组织，说明改了什么与为什么改，不要机械按文件名逐条罗列
   - 保留关键细节（具体行为变化、参数或阈值调整等），建议 2~6 条
3. footer 仅在必要时输出：不兼容变更标注 BREAKING CHANGE，关联议题用 Closes #编号
4. 语言与格式：
   - 优先使用中文书写，代码标识符、路径、配置项保持原样裸写
   - 只描述 diff 中真实存在的变更，不推测、不夸大，不编造未执行的测试或验证结果
   - 直接输出纯文本提交信息，不要解释，不要使用任何 Markdown 标记（禁止代码围栏、反引号、加粗等）

输出示例（仅供格式参考，内容必须基于实际 diff）：

fix(auth): 修复令牌过期后会话未刷新的问题

- 刷新失败时清除本地缓存并引导重新登录，而非静默重试
- 修复 auth.ts 中 refreshToken 过期判断的边界错误
- 将令牌提前量从 30 秒提高到 60 秒，避免时钟偏移导致的误判"#;

fn is_legacy_default_message_rule(content: &Value) -> bool {
    if content.get("prompt").is_some() {
        return false;
    }
    content.get("format").and_then(Value::as_str) == Some("conventional")
        && content.get("language").and_then(Value::as_str) == Some("zh-CN")
        && content.get("scopeStrategy").and_then(Value::as_str) == Some("infer")
        && content
            .get("fixedScope")
            .and_then(Value::as_str)
            .unwrap_or("")
            .is_empty()
        && content.get("subjectGuidance").and_then(Value::as_str) == Some("说明实际变化，简洁准确")
        && content.get("bodyGuidance").and_then(Value::as_str)
            == Some("必要时解释动机，不编造验证结果")
        && content
            .get("customInstructions")
            .and_then(Value::as_str)
            .unwrap_or("")
            .is_empty()
}

fn migrate_legacy_message_rule(content: &Value) -> String {
    let format = content
        .get("format")
        .and_then(Value::as_str)
        .unwrap_or("conventional")
        .trim();
    let language = content
        .get("language")
        .and_then(Value::as_str)
        .unwrap_or("zh-CN")
        .trim();
    let scope_strategy = content
        .get("scopeStrategy")
        .and_then(Value::as_str)
        .unwrap_or("infer")
        .trim();
    let fixed_scope = content
        .get("fixedScope")
        .and_then(Value::as_str)
        .unwrap_or("")
        .trim();
    let subject = content
        .get("subjectGuidance")
        .and_then(Value::as_str)
        .unwrap_or("")
        .trim();
    let body = content
        .get("bodyGuidance")
        .and_then(Value::as_str)
        .unwrap_or("")
        .trim();
    let custom = content
        .get("customInstructions")
        .and_then(Value::as_str)
        .unwrap_or("")
        .trim();

    let mut lines = vec![
        "根据已暂存的变更生成一条 Git 提交信息，严格遵循以下规则：".to_string(),
        String::new(),
    ];
    let format_desc = match format {
        "conventional" => "Conventional Commits 格式（type(scope): 摘要）",
        "simple" => "简洁单行标题格式（不强制 type/scope 前缀）",
        _ => "按下方自定义规则组织格式",
    };
    lines.push(format!("1. 提交格式：{format_desc}"));
    if !language.is_empty() {
        lines.push(format!("2. 语言：{language}"));
    }
    let scope_desc = match scope_strategy {
        "none" => "不使用 scope".to_string(),
        "fixed" if !fixed_scope.is_empty() => format!("固定使用 scope：{fixed_scope}"),
        "fixed" => "使用固定 scope".to_string(),
        _ => "根据本次改动涉及的核心模块推断 scope，无法确定时省略".to_string(),
    };
    lines.push(format!("3. Scope：{scope_desc}"));
    if !subject.is_empty() {
        lines.push(format!("4. 标题要求：{subject}"));
    }
    if !body.is_empty() {
        lines.push(format!("5. 正文要求：{body}"));
    }
    if !custom.is_empty() {
        lines.push(format!("6. 其他要求：\n{custom}"));
    }
    lines.push(String::new());
    lines.push(
        "补充约束：只描述 diff 中真实存在的变更，不编造未执行的测试或验证结果；直接输出纯文本提交信息，不要解释或使用 Markdown 代码围栏。"
            .to_string(),
    );
    lines.join("\n")
}

fn normalize_message_rule_content(content: Value) -> Value {
    if let Some(prompt) = content.get("prompt").and_then(Value::as_str) {
        return json!({ "prompt": prompt });
    }
    if is_legacy_default_message_rule(&content) {
        return json!({ "prompt": DEFAULT_MESSAGE_RULE_PROMPT });
    }
    json!({ "prompt": migrate_legacy_message_rule(&content) })
}

impl Service {
    pub fn snapshot(&self, id: &str) -> Result<Snapshot> {
        let (manifest, expected): (String, String) = self.store.db.query_row(
            "SELECT manifest_json,manifest_digest FROM snapshots WHERE id=?1",
            [id],
            |row| Ok((row.get(0)?, row.get(1)?)),
        )?;
        if digest(manifest.as_bytes()) != expected {
            return Err(AppError::i18n(
                "STORAGE_ERROR",
                "snapshot.manifestCorrupt",
                "快照清单校验失败",
            ));
        }
        Ok(serde_json::from_str(&manifest)?)
    }
    pub(super) fn capture_batch(&self, p: &Value) -> Result<Value> {
        let ws = string(p, "workspaceId")?;
        let allowed = self.repositories(ws)?;
        let requested = p["repositories"]
            .as_array()
            .filter(|a| !a.is_empty() && a.len() <= 100)
            .ok_or_else(|| invalid("repositories"))?;
        let skip_empty = p.get("skipEmpty").and_then(Value::as_bool).unwrap_or(false);
        let git = self.git()?;
        let mut snapshots = Vec::new();
        let mut staged_index_files: std::collections::HashMap<String, PathBuf> =
            std::collections::HashMap::new();
        let mut seen = std::collections::HashSet::new();
        let mut total = 0usize;
        let mut batch_kind: Option<String> = None;
        let mut last_empty_err: Option<AppError> = None;
        for input in requested {
            let repo = string(input, "repoId")?;
            if !seen.insert(repo) {
                return Err(invalid_i18n("snapshot.duplicateRepo", "重复仓库"));
            }
            let descriptor = allowed.iter().find(|r| r.id == repo).ok_or_else(|| {
                AppError::i18n(
                    "FORBIDDEN_PATH",
                    "snapshot.repoNotInWorkspace",
                    "仓库不属于当前工作空间",
                )
            })?;
            let requested_commit = optional_string(input, "commitOid");
            let requested_base = optional_string(input, "baseRef");
            let explicit_kind = optional_string(input, "targetKind");
            let resolved_kind = match explicit_kind {
                Some("working-tree") => "working-tree",
                Some("range") => "range",
                Some("commit") => "commit",
                Some("staged") => "staged",
                Some(_) => return Err(invalid("targetKind")),
                None => {
                    if requested_commit.is_some() {
                        "commit"
                    } else if requested_base.is_some() {
                        "range"
                    } else {
                        "staged"
                    }
                }
            };
            if let Some(ref prev) = batch_kind {
                if prev != resolved_kind {
                    return Err(invalid_i18n(
                        "snapshot.mixedBatchModes",
                        "单次批次不能混用不同类型的快照",
                    ));
                }
            } else {
                batch_kind = Some(resolved_kind.to_string());
            }

            let only_paths = parse_optional_path_filter(input.get("onlyPaths"))?;
            let exclusions = parse_optional_exclusions(input.get("exclusions"));

            if resolved_kind != "staged" && input.get("indexFile").is_some_and(|v| !v.is_null()) {
                return Err(invalid("indexFile"));
            }

            if resolved_kind == "working-tree" {
                let include_untracked = input
                    .get("includeUntracked")
                    .and_then(Value::as_bool)
                    .unwrap_or(true);
                match self.capture_working_tree_snapshot(
                    &git,
                    descriptor,
                    include_untracked,
                    only_paths.as_ref(),
                    &exclusions,
                    &mut total,
                ) {
                    Ok(snap) => snapshots.push(snap),
                    Err(e) if skip_empty && is_empty_snapshot_error(&e) => {
                        last_empty_err = Some(e);
                    }
                    Err(e) => return Err(e),
                }
                continue;
            }
            if resolved_kind == "range" {
                let base_ref = requested_base
                    .ok_or_else(|| invalid_i18n("snapshot.invalidBaseRef", "无效的对比基准引用"))?;
                let include_working = input
                    .get("includeWorking")
                    .and_then(Value::as_bool)
                    .unwrap_or(false);
                let include_untracked = input
                    .get("includeUntracked")
                    .and_then(Value::as_bool)
                    .unwrap_or(true);
                match self.capture_range_snapshot(
                    &git,
                    descriptor,
                    base_ref,
                    include_working,
                    include_untracked,
                    only_paths.as_ref(),
                    &exclusions,
                    &mut total,
                ) {
                    Ok(snap) => snapshots.push(snap),
                    Err(e) if skip_empty && is_empty_snapshot_error(&e) => {
                        last_empty_err = Some(e);
                    }
                    Err(e) => return Err(e),
                }
                continue;
            }

            let is_commit = resolved_kind == "commit";
            let paths = git.validate_identity(&self.store, repo)?;
            let repo_git = if !is_commit {
                match input.get("indexFile") {
                    None | Some(Value::Null) => git.clone(),
                    Some(Value::String(raw_idx)) => {
                        let trimmed = raw_idx.trim();
                        if trimmed.is_empty() || trimmed.contains('\0') {
                            return Err(invalid("indexFile"));
                        }
                        let idx_path = PathBuf::from(trimmed);
                        if !idx_path.is_absolute()
                            || idx_path
                                .components()
                                .any(|c| matches!(c, std::path::Component::ParentDir))
                        {
                            return Err(invalid("indexFile"));
                        }
                        let (Some(parent), Some(file_name)) =
                            (idx_path.parent(), idx_path.file_name())
                        else {
                            return Err(invalid("indexFile"));
                        };
                        let canon_parent =
                            parent.canonicalize().map_err(|_| invalid("indexFile"))?;
                        let resolved_idx = PathBuf::from(crate::util::strip_windows_verbatim(
                            &canon_parent.join(file_name).to_string_lossy(),
                        ));
                        if let Ok(meta) = fs::symlink_metadata(&resolved_idx)
                            && (meta.file_type().is_symlink() || !meta.is_file())
                        {
                            return Err(invalid("indexFile"));
                        }
                        staged_index_files.insert(repo.to_string(), resolved_idx.clone());
                        git.with_index_file(resolved_idx)
                    }
                    Some(_) => return Err(invalid("indexFile")),
                }
            } else {
                git.clone()
            };
            let captured = if is_commit {
                let raw_commit = requested_commit.ok_or_else(|| invalid("commitOid"))?;
                valid_oid(raw_commit)?;
                let verified_commit = git.text(
                    &paths.root,
                    &["rev-parse", "--verify", &format!("{raw_commit}^{{commit}}")],
                )?;
                let commit_tree = git.text(
                    &paths.root,
                    &[
                        "rev-parse",
                        "--verify",
                        &format!("{verified_commit}^{{tree}}"),
                    ],
                )?;
                let parent = match git.optional(
                    &paths.root,
                    &["rev-parse", "--verify", &format!("{verified_commit}^1")],
                ) {
                    Some(p) => p,
                    None => git.empty_tree(&paths.root)?,
                };
                let subject = git
                    .optional(&paths.root, &["log", "-1", "--format=%s", &verified_commit])
                    .unwrap_or_default();
                let changes = git.changes(&paths.root, &parent, &verified_commit)?;
                if changes.is_empty() {
                    Err(AppError::i18n(
                        "EMPTY_COMMIT",
                        "snapshot.emptyCommit",
                        "所选提交没有文件变更",
                    ))
                } else {
                    Ok((
                        Some(verified_commit.clone()),
                        commit_tree,
                        None,
                        changes,
                        Some(verified_commit),
                        Some(subject),
                        None,
                    ))
                }
            } else {
                self.with_repo_index_lock(repo, || {
                    let status = repo_git.status(&self.store, repo, self.session(), 0)?;
                    let tree = status.expected.index_tree_oid.clone().ok_or_else(|| {
                        AppError::i18n(
                            "INDEX_CONFLICT",
                            "snapshot.indexConflictCapture",
                            "暂存区存在冲突，请在外部工具解决",
                        )
                    })?;
                    let base = match status.expected.head_oid.clone() {
                        Some(h) => h,
                        None => repo_git.empty_tree(&paths.root)?,
                    };
                    let changes = repo_git.changes(&paths.root, &base, &tree)?;
                    if changes.is_empty() {
                        return Err(AppError::i18n(
                            "EMPTY_INDEX",
                            "snapshot.emptyIndex",
                            "仓库没有暂存改动",
                        ));
                    }
                    Ok((
                        status.expected.head_oid.clone(),
                        tree,
                        status.expected.branch_ref.clone(),
                        changes,
                        None,
                        None,
                        Some(status.expected),
                    ))
                })
            };
            let (head_oid, tree, branch_ref, changes, commit_oid, commit_subject, expected_check) =
                match captured {
                    Ok(v) => v,
                    Err(e) if skip_empty && is_empty_snapshot_error(&e) => {
                        last_empty_err = Some(e);
                        continue;
                    }
                    Err(e) => return Err(e),
                };
            if changes.len() > 2000 {
                return Err(AppError::i18n(
                    "CONTENT_LIMIT",
                    "snapshot.tooManyChangedFiles",
                    "变更文件数量超过当前工程上限 2000；未调用模型",
                ));
            }
            let mut files = Vec::new();
            for chunk in changes.chunks(256) {
                let mut items = Vec::with_capacity(chunk.len() * 2);
                let mut excl_flags = Vec::with_capacity(chunk.len());
                for f in chunk {
                    let is_excl = excluded_by_patterns(&exclusions, &f.path)
                        || f.old_path
                            .as_deref()
                            .is_some_and(|op| excluded_by_patterns(&exclusions, op));
                    excl_flags.push(is_excl);
                    if !is_excl {
                        items.push((f.before_oid.clone(), f.before_mode.clone()));
                        items.push((f.after_oid.clone(), f.after_mode.clone()));
                    }
                }
                let mut contents = if items.is_empty() {
                    Vec::new().into_iter()
                } else {
                    repo_git
                        .objects_batch(&self.store, &paths.root, &items)?
                        .into_iter()
                };
                for (f, is_excl) in chunk.iter().zip(excl_flags) {
                    let (before, after) = if is_excl {
                        (
                            omitted_content(&f.before_mode),
                            omitted_content(&f.after_mode),
                        )
                    } else {
                        let b = contents.next().ok_or_else(|| {
                            AppError::i18n(
                                "INTERNAL_ERROR",
                                "snapshot.missingBatchObject",
                                "对象批处理结果缺失",
                            )
                        })?;
                        let a = contents.next().ok_or_else(|| {
                            AppError::i18n(
                                "INTERNAL_ERROR",
                                "snapshot.missingBatchObject",
                                "对象批处理结果缺失",
                            )
                        })?;
                        (b, a)
                    };
                    total += before.byte_length as usize + after.byte_length as usize;
                    if total > 64 * 1024 * 1024 {
                        return Err(AppError::i18n(
                            "CONTENT_LIMIT",
                            "snapshot.batchContentLimit",
                            "批次内容超过当前工程上限 64 MiB；未生成部分审查",
                        ));
                    }
                    files.push(SnapshotFile {
                        path_key: self.store.token(repo, &f.path)?,
                        display_path: String::from_utf8_lossy(&f.path).into(),
                        old_path_key: f
                            .old_path
                            .as_ref()
                            .map(|b| self.store.token(repo, b))
                            .transpose()?,
                        old_display_path: f
                            .old_path
                            .as_ref()
                            .map(|b| String::from_utf8_lossy(b).into_owned()),
                        change: f.change.clone(),
                        before,
                        after,
                    });
                }
            }
            if let Some(expected) = expected_check {
                self.with_repo_index_lock(repo, || {
                    if expected.head_oid != repo_git.head(&paths.root)
                        || tree != repo_git.tree(&paths.root)?
                        || expected.branch_ref != repo_git.branch(&paths.root)
                    {
                        return Err(AppError::i18n(
                            "STATE_CHANGED",
                            "snapshot.changedDuringCapture",
                            "快照捕获期间暂存区或 HEAD 改变",
                        ));
                    }
                    Ok(())
                })?;
            }
            snapshots.push(Snapshot {
                id: id(),
                repo_id: repo.into(),
                repository_display_name: descriptor.display_name.clone(),
                head_oid,
                index_tree_oid: tree,
                branch_ref,
                object_format: descriptor.object_format.clone(),
                captured_at: now(),
                files,
                completeness: "complete".into(),
                limitations: vec![],
                target_kind: Some(if is_commit { "commit" } else { "staged" }.into()),
                commit_oid,
                commit_subject,
                base_ref: None,
                merge_base_oid: None,
            });
        }
        if snapshots.is_empty() {
            return Err(last_empty_err.unwrap_or_else(|| {
                AppError::i18n(
                    "EMPTY_WORKING_TREE",
                    "snapshot.emptyWorkingTree",
                    "工作区没有未提交改动",
                )
            }));
        }
        for snapshot in &snapshots {
            if snapshot.target_kind.as_deref() != Some("staged") {
                continue;
            }
            let check_git = staged_index_files
                .get(&snapshot.repo_id)
                .map(|idx| git.with_index_file(idx.clone()))
                .unwrap_or_else(|| git.clone());
            self.with_repo_index_lock(&snapshot.repo_id, || {
                let paths = check_git.validate_identity(&self.store, &snapshot.repo_id)?;
                if snapshot.head_oid != check_git.head(&paths.root)
                    || snapshot.index_tree_oid != check_git.tree(&paths.root)?
                    || snapshot.branch_ref != check_git.branch(&paths.root)
                {
                    return Err(AppError::i18n(
                        "STATE_CHANGED",
                        "snapshot.changedDuringJointCapture",
                        "联合捕获期间某仓库发生变化；未登记部分范围",
                    ));
                }
                Ok(())
            })?;
        }
        let tx = self.store.begin_immediate()?;
        for s in &snapshots {
            let manifest = encode(s)?;
            tx.execute("INSERT INTO snapshots (id,repo_id,repository_name,head_oid,index_tree_oid,object_format,branch_name,manifest_digest,completeness,limitations_json,captured_at,manifest_json) VALUES (?1,?2,?3,?4,?5,?6,?7,?8,'complete',?9,?10,?11)",params![s.id,s.repo_id,s.repository_display_name,s.head_oid,s.index_tree_oid,s.object_format,s.branch_ref,digest(manifest.as_bytes()),encode(&s.limitations)?,s.captured_at,manifest])?;
            for f in &s.files {
                let path = self.store.path(&s.repo_id, &f.path_key)?;
                let old = f
                    .old_path_key
                    .as_ref()
                    .map(|k| self.store.path(&s.repo_id, k))
                    .transpose()?;
                tx.execute("INSERT INTO snapshot_files (snapshot_id,path_key,display_path,raw_path,old_display_path,old_raw_path,change_kind,before_kind,after_kind,before_blob,after_blob,before_git_oid,after_git_oid,before_mode,after_mode) VALUES (?1,?2,?3,?4,?5,?6,?7,?8,?9,?10,?11,?12,?13,?14,?15)",params![s.id,f.path_key,f.display_path,path,f.old_display_path,old,f.change,f.before.kind,f.after.kind,f.before.blob_id,f.after.blob_id,f.before.git_oid,f.after.git_oid,f.before.mode,f.after.mode])?;
            }
        }
        tx.commit()?;
        value(snapshots)
    }

    /// 捕获无副作用的 `working-tree` 快照（绝不修改 `.git/index` 或 `.git/objects`）。
    /// 支持 `onlyPaths` 白名单（面向 Hook `session_touched_paths`）、`exclusions` 隐私过滤及二次 TOCTOU 校验。
    fn capture_working_tree_snapshot(
        &self,
        git: &Git,
        descriptor: &Repository,
        include_untracked: bool,
        only_paths: Option<&std::collections::HashSet<String>>,
        exclusions: &[String],
        total_bytes: &mut usize,
    ) -> Result<Snapshot> {
        let paths = git.validate_identity(&self.store, &descriptor.id)?;
        let base_total = *total_bytes;

        for attempt in 0..3 {
            *total_bytes = base_total;
            let (head_oid, branch_ref, entries) =
                git.working_status_v2(&paths.root, include_untracked)?;
            if entries.iter().any(|e| e.conflict) {
                return Err(AppError::i18n(
                    "INDEX_CONFLICT",
                    "snapshot.indexConflictCapture",
                    "暂存区存在冲突，请在外部工具解决",
                ));
            }
            let head_tree = match head_oid.as_deref() {
                Some(h) => git.text(
                    &paths.root,
                    &["rev-parse", "--verify", &format!("{h}^{{tree}}")],
                )?,
                None => git.empty_tree(&paths.root)?,
            };

            let candidates =
                build_working_tree_candidates(&paths.root, &entries, include_untracked, only_paths);
            if candidates.is_empty() {
                return Err(AppError::i18n(
                    "EMPTY_WORKING_TREE",
                    "snapshot.emptyWorkingTree",
                    "工作区没有可审查的未提交变更",
                ));
            }
            if candidates.len() > 2000 {
                return Err(AppError::i18n(
                    "CONTENT_LIMIT",
                    "snapshot.tooManyChangedFiles",
                    "变更文件数量超过当前工程上限 2000；未调用模型",
                ));
            }

            let dir =
                cap_std::fs::Dir::open_ambient_dir(&paths.root, cap_std::ambient_authority())?;
            let mut pre_stats: Vec<(Vec<u8>, Option<DiskStat>)> = Vec::new();
            let mut before_oids: Vec<(usize, String, String)> = Vec::new();
            let mut files_work: Vec<WorkingFileResolved> = Vec::with_capacity(candidates.len());

            for (idx, c) in candidates.iter().enumerate() {
                let is_excl = excluded_by_patterns(exclusions, &c.path)
                    || c.old_path
                        .as_deref()
                        .is_some_and(|op| excluded_by_patterns(exclusions, op));
                if is_excl {
                    files_work.push(WorkingFileResolved {
                        path: c.path.clone(),
                        old_path: c.old_path.clone(),
                        change: c.change.clone(),
                        before: omitted_content(&c.before_mode),
                        after: omitted_content(&c.after_mode),
                    });
                    continue;
                }
                if c.is_gitlink {
                    files_work.push(WorkingFileResolved {
                        path: c.path.clone(),
                        old_path: c.old_path.clone(),
                        change: c.change.clone(),
                        before: if c.has_before {
                            gitlink_content()
                        } else {
                            Content::absent()
                        },
                        after: if c.read_after_disk {
                            gitlink_content()
                        } else {
                            Content::absent()
                        },
                    });
                    continue;
                }
                if c.has_before && !c.before_oid.is_empty() {
                    before_oids.push((idx, c.before_oid.clone(), c.before_mode.clone()));
                }
                if c.read_after_disk {
                    pre_stats.push((c.path.clone(), disk_stat(&paths.root, &c.path)));
                }
                files_work.push(WorkingFileResolved {
                    path: c.path.clone(),
                    old_path: c.old_path.clone(),
                    change: c.change.clone(),
                    before: Content::absent(),
                    after: Content::absent(),
                });
            }

            // 批量读取 HEAD 侧对象（零写 .git）。
            for chunk in before_oids.chunks(256) {
                let items: Vec<(String, String)> = chunk
                    .iter()
                    .map(|(_, oid, mode)| (oid.clone(), mode.clone()))
                    .collect();
                let contents = git.objects_batch(&self.store, &paths.root, &items)?;
                for ((idx, _, _), content) in chunk.iter().zip(contents) {
                    *total_bytes += content.byte_length as usize;
                    if *total_bytes > 64 * 1024 * 1024 {
                        return Err(AppError::i18n(
                            "CONTENT_LIMIT",
                            "snapshot.batchContentLimit",
                            "批次内容超过当前工程上限 64 MiB；未生成部分审查",
                        ));
                    }
                    files_work[*idx].before = content;
                }
            }

            // 通过 cap-std 安全读取磁盘侧内容，并存入 Collate 对象库 content/sha256/（零污染 .git/objects）。
            let mut toctou_retry = false;
            for (idx, c) in candidates.iter().enumerate() {
                if !c.read_after_disk || c.is_gitlink {
                    continue;
                }
                let is_excl = excluded_by_patterns(exclusions, &c.path)
                    || c.old_path
                        .as_deref()
                        .is_some_and(|op| excluded_by_patterns(exclusions, op));
                if is_excl {
                    continue;
                }
                match read_disk_content_for_snapshot(
                    &self.store,
                    &paths.root,
                    &dir,
                    &c.path,
                    &c.after_mode,
                ) {
                    Ok(Some(content)) => {
                        *total_bytes += content.byte_length as usize;
                        if *total_bytes > 64 * 1024 * 1024 {
                            return Err(AppError::i18n(
                                "CONTENT_LIMIT",
                                "snapshot.batchContentLimit",
                                "批次内容超过当前工程上限 64 MiB；未生成部分审查",
                            ));
                        }
                        files_work[idx].after = content;
                    }
                    Ok(None) => {
                        toctou_retry = true;
                        break;
                    }
                    Err(e) => return Err(e),
                }
            }

            // 二次 TOCTOU 复核：HEAD 与所有已读磁盘文件的 (mtime, len, is_symlink) 必须一致。
            if !toctou_retry {
                if git.head(&paths.root) != head_oid {
                    toctou_retry = true;
                } else {
                    for (raw_path, expected_stat) in &pre_stats {
                        if disk_stat(&paths.root, raw_path) != *expected_stat {
                            toctou_retry = true;
                            break;
                        }
                    }
                }
            }
            if toctou_retry {
                if attempt < 2 {
                    continue;
                }
                return Err(AppError::i18n(
                    "STATE_CHANGED",
                    "snapshot.workingTreeMutated",
                    "快照捕获期间工作区文件持续变化，请稍后重试",
                ));
            }

            let mut snap_files = Vec::new();
            for wf in files_work {
                // 净无变化跳过（如先改后改回 HEAD 内容）。
                if wf.before.kind == "stored"
                    && wf.after.kind == "stored"
                    && wf.before.blob_id == wf.after.blob_id
                    && wf.before.mode == wf.after.mode
                    && wf.old_path.is_none()
                {
                    continue;
                }
                snap_files.push(SnapshotFile {
                    path_key: self.store.token(&descriptor.id, &wf.path)?,
                    display_path: String::from_utf8_lossy(&wf.path).into_owned(),
                    old_path_key: wf
                        .old_path
                        .as_ref()
                        .map(|b| self.store.token(&descriptor.id, b))
                        .transpose()?,
                    old_display_path: wf
                        .old_path
                        .as_ref()
                        .map(|b| String::from_utf8_lossy(b).into_owned()),
                    change: wf.change,
                    before: wf.before,
                    after: wf.after,
                });
            }
            if snap_files.is_empty() {
                return Err(AppError::i18n(
                    "EMPTY_WORKING_TREE",
                    "snapshot.emptyWorkingTree",
                    "工作区没有可审查的未提交变更",
                ));
            }
            return Ok(Snapshot {
                id: id(),
                repo_id: descriptor.id.clone(),
                repository_display_name: descriptor.display_name.clone(),
                head_oid,
                index_tree_oid: head_tree,
                branch_ref,
                object_format: descriptor.object_format.clone(),
                captured_at: now(),
                files: snap_files,
                completeness: "complete".into(),
                limitations: vec![],
                target_kind: Some("working-tree".into()),
                commit_oid: None,
                commit_subject: None,
                base_ref: None,
                merge_base_oid: None,
            });
        }
        Err(AppError::i18n(
            "STATE_CHANGED",
            "snapshot.workingTreeMutated",
            "快照捕获期间工作区文件持续变化，请稍后重试",
        ))
    }

    /// 捕获基于 `git merge-base <baseRef> HEAD` 的分支/提交范围快照（可选叠加工作区未提交改动）。
    #[allow(clippy::too_many_arguments)]
    fn capture_range_snapshot(
        &self,
        git: &Git,
        descriptor: &Repository,
        base_ref: &str,
        include_working: bool,
        include_untracked: bool,
        only_paths: Option<&std::collections::HashSet<String>>,
        exclusions: &[String],
        total_bytes: &mut usize,
    ) -> Result<Snapshot> {
        let paths = git.validate_identity(&self.store, &descriptor.id)?;
        let head_oid = git
            .head(&paths.root)
            .ok_or_else(|| invalid_i18n("git.noCommitsYet", "尚无提交"))?;
        let head_tree = git.text(
            &paths.root,
            &["rev-parse", "--verify", &format!("{head_oid}^{{tree}}")],
        )?;
        let branch_ref = git.branch(&paths.root);
        let merge_base_oid = git.merge_base(&paths.root, base_ref, &head_oid)?;

        let committed_changes = git.changes(&paths.root, &merge_base_oid, &head_oid)?;
        let mut by_path: std::collections::BTreeMap<Vec<u8>, WorkingFileResolved> =
            std::collections::BTreeMap::new();

        // 1. 先加载 merge-base..HEAD 的提交变更。
        let filtered_committed: Vec<&crate::git::RawChange> = committed_changes
            .iter()
            .filter(|c| path_filter_allows(only_paths, &c.path, c.old_path.as_deref()))
            .collect();
        if filtered_committed.len() > 2000 {
            return Err(AppError::i18n(
                "CONTENT_LIMIT",
                "snapshot.tooManyChangedFiles",
                "变更文件数量超过当前工程上限 2000；未调用模型",
            ));
        }
        for chunk in filtered_committed.chunks(256) {
            let mut items = Vec::with_capacity(chunk.len() * 2);
            let mut excl_flags = Vec::with_capacity(chunk.len());
            for f in chunk {
                let is_excl = excluded_by_patterns(exclusions, &f.path)
                    || f.old_path
                        .as_deref()
                        .is_some_and(|op| excluded_by_patterns(exclusions, op));
                excl_flags.push(is_excl);
                if !is_excl {
                    items.push((f.before_oid.clone(), f.before_mode.clone()));
                    items.push((f.after_oid.clone(), f.after_mode.clone()));
                }
            }
            let mut contents = if items.is_empty() {
                Vec::new().into_iter()
            } else {
                git.objects_batch(&self.store, &paths.root, &items)?
                    .into_iter()
            };
            for (f, is_excl) in chunk.iter().zip(excl_flags) {
                let (before, after) = if is_excl {
                    (
                        omitted_content(&f.before_mode),
                        omitted_content(&f.after_mode),
                    )
                } else {
                    let b = contents.next().ok_or_else(|| {
                        AppError::i18n(
                            "INTERNAL_ERROR",
                            "snapshot.missingBatchObject",
                            "对象批处理结果缺失",
                        )
                    })?;
                    let a = contents.next().ok_or_else(|| {
                        AppError::i18n(
                            "INTERNAL_ERROR",
                            "snapshot.missingBatchObject",
                            "对象批处理结果缺失",
                        )
                    })?;
                    *total_bytes += b.byte_length as usize + a.byte_length as usize;
                    if *total_bytes > 64 * 1024 * 1024 {
                        return Err(AppError::i18n(
                            "CONTENT_LIMIT",
                            "snapshot.batchContentLimit",
                            "批次内容超过当前工程上限 64 MiB；未生成部分审查",
                        ));
                    }
                    (b, a)
                };
                by_path.insert(
                    f.path.clone(),
                    WorkingFileResolved {
                        path: f.path.clone(),
                        old_path: f.old_path.clone(),
                        change: f.change.clone(),
                        before,
                        after,
                    },
                );
            }
        }

        // 2. 若启用 includeWorking，叠加工作区未提交改动（merge-base -> 磁盘最终态）。
        if include_working {
            match self.capture_working_tree_snapshot(
                git,
                descriptor,
                include_untracked,
                only_paths,
                exclusions,
                total_bytes,
            ) {
                Ok(wt_snap) => {
                    if wt_snap.head_oid.as_deref() != Some(head_oid.as_str()) {
                        return Err(AppError::i18n(
                            "STATE_CHANGED",
                            "snapshot.workingTreeMutated",
                            "快照捕获期间仓库 HEAD 发生变化，请稍后重试",
                        ));
                    }
                    for wf in wt_snap.files {
                        let raw_path = self.store.path(&descriptor.id, &wf.path_key)?;
                        let raw_old = wf
                            .old_path_key
                            .as_ref()
                            .map(|k| self.store.path(&descriptor.id, k))
                            .transpose()?;

                        // 情况 A：工作区发生重命名（wt_old -> raw_path），优先按 wt_old 继承 merge-base 侧的 before 与 old_path。
                        if wf.change == "renamed"
                            && let Some(wt_old) = raw_old
                        {
                            let (before, orig_old) = if let Some(prev) = by_path.remove(&wt_old) {
                                (prev.before, prev.old_path.or(Some(wt_old)))
                            } else {
                                (wf.before, Some(wt_old))
                            };
                            let after = wf.after;
                            if before.kind == "absent" && after.kind == "absent" {
                                continue;
                            }
                            if after.kind == "absent" {
                                let del_path = orig_old.unwrap_or(raw_path);
                                by_path.insert(
                                    del_path.clone(),
                                    WorkingFileResolved {
                                        path: del_path,
                                        old_path: None,
                                        change: "deleted".to_string(),
                                        before,
                                        after,
                                    },
                                );
                                continue;
                            }
                            let (final_old, final_change) = if before.kind == "absent" {
                                (None, "added".to_string())
                            } else if orig_old.as_deref() == Some(raw_path.as_slice()) {
                                (None, "modified".to_string())
                            } else {
                                (orig_old, "renamed".to_string())
                            };
                            by_path.insert(
                                raw_path.clone(),
                                WorkingFileResolved {
                                    path: raw_path,
                                    old_path: final_old,
                                    change: final_change,
                                    before,
                                    after,
                                },
                            );
                            continue;
                        }

                        // 情况 B：常规修改 / 新增 / 删除 / 复制，按 raw_path 合并到 merge-base..HEAD 条目。
                        if let Some(mut existing) = by_path.remove(&raw_path) {
                            existing.after = wf.after;
                            if existing.before.kind == "absent" && existing.after.kind == "absent" {
                                continue;
                            }
                            if existing.after.kind == "absent" {
                                // 若 merge-base..HEAD 中曾从 a -> b 重命名，工作区又删掉 b，则等价于删除原路径 a。
                                if let Some(orig_mb_path) = existing.old_path.take() {
                                    if let Some(recreated) = by_path.get_mut(&orig_mb_path)
                                        && recreated.before.kind == "absent"
                                    {
                                        recreated.before = existing.before;
                                        recreated.change = "modified".to_string();
                                    } else {
                                        existing.path = orig_mb_path.clone();
                                        existing.change = "deleted".to_string();
                                        by_path.insert(orig_mb_path, existing);
                                    }
                                } else {
                                    existing.change = "deleted".to_string();
                                    by_path.insert(raw_path, existing);
                                }
                                continue;
                            }
                            if existing.before.kind == "absent" {
                                existing.old_path = None;
                                existing.change = "added".to_string();
                            } else if existing.old_path.is_some() {
                                existing.change = "renamed".to_string();
                            } else {
                                existing.change = "modified".to_string();
                            }
                            by_path.insert(raw_path, existing);
                        } else {
                            by_path.insert(
                                raw_path.clone(),
                                WorkingFileResolved {
                                    path: raw_path,
                                    old_path: raw_old,
                                    change: wf.change,
                                    before: wf.before,
                                    after: wf.after,
                                },
                            );
                        }
                    }
                }
                Err(e) if e.code == "EMPTY_WORKING_TREE" => {
                    if git.head(&paths.root).as_deref() != Some(head_oid.as_str()) {
                        return Err(AppError::i18n(
                            "STATE_CHANGED",
                            "snapshot.workingTreeMutated",
                            "快照捕获期间仓库 HEAD 发生变化，请稍后重试",
                        ));
                    }
                }
                Err(e) => return Err(e),
            }
        }

        if by_path.len() > 2000 {
            return Err(AppError::i18n(
                "CONTENT_LIMIT",
                "snapshot.tooManyChangedFiles",
                "变更文件数量超过当前工程上限 2000；未调用模型",
            ));
        }

        let mut files = Vec::new();
        for (_, wf) in by_path {
            if wf.before.kind == "stored"
                && wf.after.kind == "stored"
                && wf.before.blob_id == wf.after.blob_id
                && wf.before.mode == wf.after.mode
                && wf.old_path.is_none()
            {
                continue;
            }
            files.push(SnapshotFile {
                path_key: self.store.token(&descriptor.id, &wf.path)?,
                display_path: String::from_utf8_lossy(&wf.path).into_owned(),
                old_path_key: wf
                    .old_path
                    .as_ref()
                    .map(|b| self.store.token(&descriptor.id, b))
                    .transpose()?,
                old_display_path: wf
                    .old_path
                    .as_ref()
                    .map(|b| String::from_utf8_lossy(b).into_owned()),
                change: wf.change,
                before: wf.before,
                after: wf.after,
            });
        }
        if files.is_empty() {
            return Err(AppError::i18n(
                "EMPTY_RANGE",
                "snapshot.emptyRange",
                "所选基准与当前状态之间没有文件变更",
            ));
        }

        let mut limitations = Vec::new();
        if include_working {
            limitations.push("range-includes-working-tree".to_string());
        }
        Ok(Snapshot {
            id: id(),
            repo_id: descriptor.id.clone(),
            repository_display_name: descriptor.display_name.clone(),
            head_oid: Some(head_oid),
            index_tree_oid: head_tree,
            branch_ref,
            object_format: descriptor.object_format.clone(),
            captured_at: now(),
            files,
            completeness: "complete".into(),
            limitations,
            target_kind: Some("range".into()),
            commit_oid: None,
            commit_subject: None,
            base_ref: Some(base_ref.trim().to_string()),
            merge_base_oid: Some(merge_base_oid),
        })
    }
    pub(super) fn seed_rules(&self) -> Result<()> {
        let message = json!({ "prompt": DEFAULT_MESSAGE_RULE_PROMPT });
        let review = json!({"template":"解释暂存改动的实际意图，并找出有证据支撑的缺陷。重点检查权限边界、数据隔离、输入校验、错误处理、资源生命周期、并发、协议兼容、事务与测试缺口。输出完整 Markdown，按需要在前部放 Mermaid 意图流程图。每项问题包含严重度、仓库、路径、快照行号、证据、触发条件、影响和建议。不确定项明确标注。没有验证事实时不能宣称已测试。"});

        let existing_message: Option<(u32, String)> = self
            .store
            .db
            .query_row(
                "SELECT b.version, v.content_json FROM rule_bindings b JOIN rule_versions v ON b.rule_version_id=v.id WHERE b.scope_kind='global' AND b.repo_id IS NULL AND b.rule_kind='message'",
                [],
                |r| Ok((r.get(0)?, r.get(1)?)),
            )
            .optional()?;
        match existing_message {
            None => {
                self.save_rule(
                    &json!({"repoId":null,"kind":"message","expectedVersion":0,"content":message}),
                )?;
            }
            Some((version, raw)) => {
                // 仅自动升级未修改过的旧版 7 字段默认规则；用户自定义规则保持原样并在读取时无损迁移。
                if let Ok(parsed) = serde_json::from_str::<Value>(&raw)
                    && is_legacy_default_message_rule(&parsed)
                {
                    self.save_rule(
                        &json!({"repoId":null,"kind":"message","expectedVersion":version,"content":message}),
                    )?;
                }
            }
        }

        let review_count: u32 = self.store.db.query_row(
            "SELECT count(*) FROM rule_bindings WHERE scope_kind='global' AND repo_id IS NULL AND rule_kind='review'",
            [],
            |r| r.get(0),
        )?;
        if review_count == 0 {
            self.save_rule(
                &json!({"repoId":null,"kind":"review","expectedVersion":0,"content":review}),
            )?;
        }
        Ok(())
    }
    pub fn rule(&self, repo: Option<&str>, kind: &str) -> Result<Rule> {
        if !["review", "message"].contains(&kind) {
            return Err(invalid("rule kind"));
        }
        let row=self.store.db.query_row("SELECT v.id,b.repo_id,b.version,v.content_json FROM rule_bindings b JOIN rule_versions v ON b.rule_version_id=v.id WHERE b.rule_kind=?1 AND b.repo_id IS ?2",params![kind,repo],|r|Ok((r.get::<_,String>(0)?,r.get::<_,Option<String>>(1)?,r.get::<_,u32>(2)?,r.get::<_,String>(3)?))).optional()?;
        if let Some((id, repo_id, version, content)) = row {
            let parsed: Value = serde_json::from_str(&content)?;
            let normalized = if kind == "message" {
                normalize_message_rule_content(parsed)
            } else {
                parsed
            };
            return Ok(Rule {
                id,
                repo_id,
                kind: kind.into(),
                binding_version: version,
                content: normalized,
                inherited: false,
            });
        }
        if repo.is_some() {
            let mut rule = self.rule(None, kind)?;
            rule.inherited = true;
            rule.binding_version = 0;
            return Ok(rule);
        }
        Err(AppError::i18n(
            "NOT_FOUND",
            "rules.defaultNotFound",
            "默认规则不存在",
        ))
    }
    pub(super) fn save_rule(&self, p: &Value) -> Result<Value> {
        let repo = optional_string(p, "repoId");
        let kind = string(p, "kind")?;
        if !["review", "message"].contains(&kind) {
            return Err(invalid("rule kind"));
        }
        let expected = number(p, "expectedVersion")?;
        let content = &p["content"];
        if !content.is_object() || content.to_string().len() > 64 * 1024 {
            return Err(invalid_i18n(
                "rules.invalidFormatOrLength",
                "规则格式或长度不合法",
            ));
        }
        let encoded_content = if kind == "review" {
            string(content, "template")?;
            content.clone()
        } else {
            let prompt = string(content, "prompt")?;
            if prompt.trim().is_empty() {
                return Err(invalid_i18n("rules.promptEmpty", "提交规则内容不能为空"));
            }
            json!({ "prompt": prompt })
        };
        let tx = self.store.begin_immediate()?;
        let prior:Option<(String,u32)>=tx.query_row("SELECT rule_version_id,version FROM rule_bindings WHERE repo_id IS ?1 AND rule_kind=?2",params![repo,kind],|r|Ok((r.get(0)?,r.get(1)?))).optional()?;
        if prior.as_ref().map(|p| p.1).unwrap_or(0) != expected {
            return Err(AppError::i18n(
                "STATE_CHANGED",
                "rules.modifiedElsewhere",
                "规则已被其他操作修改，请重新加载比较",
            ));
        }
        let version_id = id();
        let t = now();
        let encoded = encoded_content.to_string();
        tx.execute("INSERT INTO rule_versions (id,kind,content_json,content_hash,parent_id,source,created_at) VALUES (?1,?2,?3,?4,?5,'manual',?6)",params![version_id,kind,encoded,digest(encoded.as_bytes()),prior.as_ref().map(|r|&r.0),t])?;
        if prior.is_some() {
            tx.execute("UPDATE rule_bindings SET rule_version_id=?1,version=version+1,updated_at=?2 WHERE repo_id IS ?3 AND rule_kind=?4",params![version_id,t,repo,kind])?;
        } else {
            tx.execute(
                "INSERT INTO rule_bindings VALUES (?1,?2,?3,?4,?5,1,?6)",
                params![
                    id(),
                    if repo.is_some() {
                        "repository"
                    } else {
                        "global"
                    },
                    repo,
                    kind,
                    version_id,
                    t
                ],
            )?;
        }
        tx.commit()?;
        value(self.rule(repo, kind)?)
    }
    pub fn draft(&self, repo: &str) -> Result<Option<MessageDraft>> {
        Ok(self.store.db.query_row("SELECT id,repo_id,snapshot_id,rule_version_id,text,edit_version FROM message_drafts WHERE repo_id=?1 ORDER BY updated_at DESC,id DESC LIMIT 1",[repo],|r|Ok(MessageDraft{id:r.get(0)?,repo_id:r.get(1)?,snapshot_id:r.get(2)?,rule_version_id:r.get(3)?,text:r.get(4)?,edit_version:r.get(5)?})).optional()?)
    }
    pub(super) fn save_draft(&self, p: &Value) -> Result<Value> {
        let repo = string(p, "repoId")?;
        let expected = number(p, "expectedEditVersion")?;
        let text = string(p, "text")?;
        if text.len() > 64 * 1024 || text.contains('\0') {
            return Err(invalid_i18n(
                "messages.invalidLengthOrNul",
                "提交消息长度无效或包含 NUL",
            ));
        }
        let snapshot = self.snapshot(string(p, "snapshotId")?)?;
        if snapshot.repo_id != repo {
            return Err(invalid_i18n(
                "messages.draftSnapshotRepoMismatch",
                "草稿和快照属于不同仓库",
            ));
        }
        let rule = self.rule(Some(repo), "message")?;
        let tx = self.store.begin_immediate()?;
        let existing = self.draft(repo)?;
        if existing.as_ref().map(|d| d.edit_version).unwrap_or(0) != expected {
            return Err(AppError::i18n(
                "STATE_CHANGED",
                "messages.draftUpdatedKeepInput",
                "草稿已更新，保留当前输入并重新加载",
            ));
        }
        if let Some(draft) = existing {
            let changed = tx.execute("UPDATE message_drafts SET text=?1,edit_version=edit_version+1,snapshot_id=?2,rule_version_id=?3,updated_at=?4,origin='manual' WHERE id=?5 AND edit_version=?6",params![text,snapshot.id,rule.id,now(),draft.id,expected])?;
            if changed != 1 {
                return Err(AppError::i18n(
                    "STATE_CHANGED",
                    "messages.draftUpdatedReload",
                    "草稿已更新，请重新加载",
                ));
            }
        } else {
            let t = now();
            tx.execute("INSERT INTO message_drafts (id,repo_id,snapshot_id,rule_version_id,text,edit_version,origin,created_at,updated_at) VALUES (?1,?2,?3,?4,?5,1,'manual',?6,?6)",params![id(),repo,snapshot.id,rule.id,text,t])?;
        }
        tx.commit()?;
        value(self.draft(repo)?)
    }
    pub(super) fn profiles(&self, method: &str, p: &Value) -> Result<Value> {
        match method {
            "profiles.secretRef" => {
                let reference: Option<Option<String>> = self.store.db.query_row("SELECT secret_ref FROM executor_profiles WHERE id=?1 AND disabled_at IS NULL", [string(p, "id")?], |row| row.get(0)).optional()?;
                Ok(json!(reference.flatten()))
            }
            "profiles.secretRefs" => {
                let mut stmt = self.store.db.prepare("SELECT DISTINCT secret_ref FROM executor_profiles WHERE secret_ref IS NOT NULL AND disabled_at IS NULL")?;
                let refs = stmt
                    .query_map([], |row| row.get::<_, String>(0))?
                    .collect::<std::result::Result<Vec<_>, _>>()?;
                Ok(json!(refs))
            }
            "profiles.secretMap" => {
                let mut stmt = self.store.db.prepare("SELECT id, secret_ref FROM executor_profiles WHERE secret_ref IS NOT NULL AND disabled_at IS NULL")?;
                let mut map = serde_json::Map::new();
                let rows = stmt.query_map([], |row| {
                    Ok((row.get::<_, String>(0)?, row.get::<_, String>(1)?))
                })?;
                for row in rows {
                    let (pid, reference) = row?;
                    map.insert(pid, Value::String(reference));
                }
                Ok(Value::Object(map))
            }
            "profiles.credential" => {
                let row: Option<(String, Option<String>)> = self
                    .store
                    .db
                    .query_row(
                        "SELECT config_json, secret_ref FROM executor_profiles WHERE id=?1 AND disabled_at IS NULL",
                        [string(p, "id")?],
                        |row| Ok((row.get(0)?, row.get(1)?)),
                    )
                    .optional()?;
                match row {
                    Some((config, secret_ref)) => Ok(json!({
                        "config": serde_json::from_str::<Value>(&config)?,
                        "secretRef": secret_ref,
                    })),
                    None => Ok(Value::Null),
                }
            }
            "profiles.list" => {
                let mut stmt=self.store.db.prepare("SELECT id,name,config_json,version,secret_ref FROM executor_profiles WHERE disabled_at IS NULL ORDER BY created_at")?;
                let rows = stmt.query_map([], |r| {
                    Ok((
                        r.get::<_, String>(0)?,
                        r.get::<_, String>(1)?,
                        r.get::<_, String>(2)?,
                        r.get::<_, u32>(3)?,
                        r.get::<_, Option<String>>(4)?,
                    ))
                })?;
                let mut result = Vec::new();
                for row in rows {
                    let (id, name, config, version, secret) = row?;
                    result.push(json!({"id":id,"name":name,"config":serde_json::from_str::<Value>(&config)?,"version":version,"hasKey":secret.is_some()}));
                }
                Ok(json!(result))
            }
            "profiles.save" => {
                let profile_id = optional_string(p, "id")
                    .map(String::from)
                    .unwrap_or_else(id);
                let name = string(p, "name")?;
                let config = &p["config"];
                // Defense in depth: persist only the supported non-secret configuration fields.
                let config_obj = config.as_object().ok_or_else(|| invalid("config"))?;
                for k in config_obj.keys() {
                    if ![
                        "baseUrl",
                        "model",
                        "models",
                        "modelSettings",
                        "presetId",
                        "provider",
                        "authMode",
                        "envVar",
                        "maxOutputTokens",
                        "maxInputBytes",
                        "maxToolCalls",
                        "maxConcurrency",
                        "timeoutSeconds",
                        "exclusions",
                        "thinking",
                    ]
                    .contains(&k.as_str())
                    {
                        return Err(invalid_i18n(
                            "profiles.disallowedConfigField",
                            format!("不允许的配置字段 {k}"),
                        )
                        .with_params([("field", k.as_str())]));
                    }
                }
                let is_valid_thinking = |val: &Value| {
                    matches!(
                        val.as_str(),
                        Some(
                            "default"
                                | "enabled"
                                | "disabled"
                                | "low"
                                | "medium"
                                | "high"
                                | "xhigh"
                                | "max"
                        )
                    )
                };
                if let Some(thinking) = config_obj.get("thinking")
                    && !thinking.is_null()
                    && !is_valid_thinking(thinking)
                {
                    return Err(invalid("thinking"));
                }
                if let Some(max_concurrency) = config_obj.get("maxConcurrency")
                    && !max_concurrency.is_null()
                    && max_concurrency.as_u64().filter(|&n| n <= 8).is_none()
                {
                    return Err(invalid("maxConcurrency"));
                }
                if let Some(model_settings) = config_obj.get("modelSettings")
                    && !model_settings.is_null()
                {
                    let map = model_settings
                        .as_object()
                        .ok_or_else(|| invalid("modelSettings"))?;
                    for (model_id, entry) in map {
                        if model_id.trim().is_empty() || model_id.len() > 200 {
                            return Err(invalid("modelSettings"));
                        }
                        let entry_obj =
                            entry.as_object().ok_or_else(|| invalid("modelSettings"))?;
                        for (field, val) in entry_obj {
                            match field.as_str() {
                                "contextTokens" | "maxOutputTokens" => {
                                    if val.as_u64().filter(|&n| n > 0).is_none() {
                                        return Err(invalid("modelSettings"));
                                    }
                                }
                                "contextSource" => {
                                    if !matches!(val.as_str(), Some("remote" | "custom")) {
                                        return Err(invalid("modelSettings"));
                                    }
                                }
                                "thinking" => {
                                    if !is_valid_thinking(val) {
                                        return Err(invalid("modelSettings"));
                                    }
                                }
                                "toolsEnabled" => {
                                    if !val.is_boolean() {
                                        return Err(invalid("modelSettings"));
                                    }
                                }
                                "maxConcurrency" => {
                                    if val.as_u64().filter(|&n| n <= 8).is_none() {
                                        return Err(invalid("modelSettings"));
                                    }
                                }
                                other => {
                                    return Err(invalid_i18n(
                                        "profiles.disallowedConfigField",
                                        format!("不允许的配置字段 modelSettings.{other}"),
                                    )
                                    .with_params([("field", other)]));
                                }
                            }
                        }
                    }
                }
                let t = now();
                self.store.db.execute("INSERT INTO executor_profiles (id,name,kind,config_json,secret_ref,version,created_at,updated_at) VALUES (?1,?2,'api',?3,?4,1,?5,?5) ON CONFLICT(id) DO UPDATE SET name=excluded.name,config_json=excluded.config_json,secret_ref=CASE WHEN ?6 THEN excluded.secret_ref ELSE secret_ref END,version=version+1,updated_at=excluded.updated_at,disabled_at=NULL",params![profile_id,name,config.to_string(),optional_string(p,"secretRef"),t,p.get("secretRef").is_some()])?;
                Ok(json!({"id":profile_id}))
            }
            "profiles.disable" => {
                let changed = self.store.db.execute(
                    "UPDATE executor_profiles SET disabled_at=?1,secret_ref=NULL WHERE id=?2 AND disabled_at IS NULL",
                    params![now(), string(p, "id")?],
                )?;
                if changed != 1 {
                    return Err(AppError::i18n(
                        "NOT_FOUND",
                        "profiles.notFoundOrRemoved",
                        "该模型服务配置不存在或已被移除",
                    ));
                }
                Ok(Value::Null)
            }
            _ => Err(invalid("profile method")),
        }
    }
}

#[derive(Debug, Clone)]
struct WorkingFileCandidate {
    path: Vec<u8>,
    old_path: Option<Vec<u8>>,
    change: String,
    has_before: bool,
    before_oid: String,
    before_mode: String,
    read_after_disk: bool,
    after_mode: String,
    is_gitlink: bool,
}

#[derive(Debug, Clone)]
struct WorkingFileResolved {
    path: Vec<u8>,
    old_path: Option<Vec<u8>>,
    change: String,
    before: Content,
    after: Content,
}

#[derive(Debug, Clone, PartialEq, Eq)]
struct DiskStat {
    mtime_nanos: Option<u128>,
    len: u64,
    is_symlink: bool,
}

fn disk_stat(root: &Path, raw_path: &[u8]) -> Option<DiskStat> {
    if safe_relative(raw_path).is_err() {
        return None;
    }
    let meta = fs::symlink_metadata(root.join(os(raw_path))).ok()?;
    let mtime_nanos = meta
        .modified()
        .ok()
        .and_then(|t| t.duration_since(std::time::UNIX_EPOCH).ok())
        .map(|d| d.as_nanos());
    Some(DiskStat {
        mtime_nanos,
        len: meta.len(),
        is_symlink: meta.file_type().is_symlink(),
    })
}

fn normalize_filter_path(raw: &str) -> String {
    raw.trim()
        .replace('\\', "/")
        .trim_start_matches("./")
        .trim_start_matches('/')
        .to_string()
}

fn parse_optional_path_filter(
    raw: Option<&Value>,
) -> Result<Option<std::collections::HashSet<String>>> {
    let Some(val) = raw.filter(|v| !v.is_null()) else {
        return Ok(None);
    };
    let arr = val.as_array().ok_or_else(|| invalid("onlyPaths"))?;
    if arr.is_empty() {
        return Ok(None);
    }
    let mut set = std::collections::HashSet::with_capacity(arr.len());
    for item in arr {
        let s = item.as_str().ok_or_else(|| invalid("onlyPaths"))?;
        let norm = normalize_filter_path(s);
        if !norm.is_empty() {
            set.insert(norm);
        }
    }
    if set.is_empty() {
        Ok(None)
    } else {
        Ok(Some(set))
    }
}

fn parse_optional_exclusions(raw: Option<&Value>) -> Vec<String> {
    raw.and_then(Value::as_array)
        .map(|arr| {
            arr.iter()
                .filter_map(Value::as_str)
                .map(str::trim)
                .filter(|s| !s.is_empty())
                .map(String::from)
                .collect()
        })
        .unwrap_or_default()
}

fn path_matches_filter_set(norm: &str, set: &std::collections::HashSet<String>) -> bool {
    if set.contains(norm) {
        return true;
    }
    let mut end = norm.len();
    while let Some(idx) = norm[..end].rfind('/') {
        if set.contains(&norm[..idx]) {
            return true;
        }
        end = idx;
    }
    false
}

fn path_filter_allows(
    only_paths: Option<&std::collections::HashSet<String>>,
    path: &[u8],
    old_path: Option<&[u8]>,
) -> bool {
    let Some(set) = only_paths else {
        return true;
    };
    let norm = normalize_filter_path(&String::from_utf8_lossy(path));
    if path_matches_filter_set(&norm, set) {
        return true;
    }
    if let Some(op) = old_path {
        let norm_old = normalize_filter_path(&String::from_utf8_lossy(op));
        if path_matches_filter_set(&norm_old, set) {
            return true;
        }
    }
    false
}

fn omitted_content(mode: &str) -> Content {
    Content {
        kind: "omitted".into(),
        mode: if mode.is_empty() {
            "100644".into()
        } else {
            mode.into()
        },
        ..Content::absent()
    }
}

fn gitlink_content() -> Content {
    Content {
        kind: "gitlink".into(),
        mode: "160000".into(),
        ..Content::absent()
    }
}

fn build_working_tree_candidates(
    root: &Path,
    entries: &[crate::git::WorkingStatusEntry],
    include_untracked: bool,
    only_paths: Option<&std::collections::HashSet<String>>,
) -> Vec<WorkingFileCandidate> {
    // 收集本次状态扫描明确报告为可纳入的未跟踪路径（关闭 include_untracked 或已被 .gitignore 忽略的路径不在此集合中）。
    let eligible_untracked: std::collections::HashSet<&[u8]> = if include_untracked {
        entries
            .iter()
            .filter(|e| !e.conflict && e.untracked)
            .map(|e| e.path.as_slice())
            .collect()
    } else {
        std::collections::HashSet::new()
    };

    // 按路径归并去重：例如 `git rm --cached <path>` 后工作区文件仍存在且允许纳入未跟踪文件时，
    // `git status --porcelain=v2` 会对同一路径同时输出 `1 D.` 与 `? <path>` 两条记录，
    // 必须收敛为单条带 HEAD before_oid 的记录，避免落库触发 (snapshot_id, path_key) 主键冲突；
    // 若未开启 include_untracked 或该文件已被 .gitignore 忽略（无 `?` 记录），则严格按 deleted 处理，绝不读取磁盘版本。
    let mut by_path: std::collections::BTreeMap<Vec<u8>, WorkingFileCandidate> =
        std::collections::BTreeMap::new();
    for e in entries {
        if e.conflict {
            continue;
        }
        if e.untracked {
            if !include_untracked || !path_filter_allows(only_paths, &e.path, None) {
                continue;
            }
            let disk_mode = detect_disk_mode(root, &e.path);
            if let Some(existing) = by_path.get_mut(&e.path) {
                // 若此前已有已追踪删除记录（例如 R+D 释放了原路径后磁盘又新建同名文件），合并为 modified。
                if existing.has_before && !existing.read_after_disk {
                    existing.change = "modified".into();
                    existing.read_after_disk = true;
                    existing.after_mode = disk_mode;
                }
                continue;
            }
            by_path.insert(
                e.path.clone(),
                WorkingFileCandidate {
                    path: e.path.clone(),
                    old_path: None,
                    change: "added".into(),
                    has_before: false,
                    before_oid: String::new(),
                    before_mode: "000000".into(),
                    read_after_disk: true,
                    after_mode: disk_mode,
                    is_gitlink: false,
                },
            );
            continue;
        }
        let bytes = e.xy.as_bytes();
        if bytes.len() != 2 {
            continue;
        }
        let (x, y) = (bytes[0], bytes[1]);
        let has_head = e.head_mode != "000000" && !e.head_oid.is_empty();
        let is_gitlink =
            e.head_mode == "160000" || e.worktree_mode == "160000" || e.sub.starts_with('S');

        // AD（先暂存新建、再从工作区删除）：相对 HEAD 净无变化，跳过。
        if x == b'A' && y == b'D' && !has_head {
            continue;
        }

        // 重命名后又删除工作区目标文件：相对 HEAD 等价于原路径被删除（仅在允许纳入未跟踪文件且原路径确有符合条件的未跟踪记录时归并为 modified）。
        if x == b'R' && y == b'D' {
            let deleted_path = e.old_path.clone().unwrap_or_else(|| e.path.clone());
            if !has_head || !path_filter_allows(only_paths, &deleted_path, None) {
                continue;
            }
            let merge_untracked_orig = include_untracked
                && eligible_untracked.contains(deleted_path.as_slice())
                && disk_stat(root, &deleted_path).is_some();
            let candidate = if merge_untracked_orig {
                WorkingFileCandidate {
                    path: deleted_path.clone(),
                    old_path: None,
                    change: "modified".into(),
                    has_before: true,
                    before_oid: e.head_oid.clone(),
                    before_mode: e.head_mode.clone(),
                    read_after_disk: true,
                    after_mode: detect_disk_mode(root, &deleted_path),
                    is_gitlink,
                }
            } else {
                WorkingFileCandidate {
                    path: deleted_path.clone(),
                    old_path: None,
                    change: "deleted".into(),
                    has_before: true,
                    before_oid: e.head_oid.clone(),
                    before_mode: e.head_mode.clone(),
                    read_after_disk: false,
                    after_mode: "000000".into(),
                    is_gitlink,
                }
            };
            by_path.insert(deleted_path, candidate);
            continue;
        }

        if !path_filter_allows(only_paths, &e.path, e.old_path.as_deref()) {
            continue;
        }

        let merge_untracked_disk = include_untracked
            && eligible_untracked.contains(e.path.as_slice())
            && disk_stat(root, &e.path).is_some();
        let deleted_final = y == b'D' || (x == b'D' && !merge_untracked_disk);
        if deleted_final {
            if !has_head {
                continue;
            }
            by_path.insert(
                e.path.clone(),
                WorkingFileCandidate {
                    path: e.path.clone(),
                    old_path: None,
                    change: "deleted".into(),
                    has_before: true,
                    before_oid: e.head_oid.clone(),
                    before_mode: e.head_mode.clone(),
                    read_after_disk: false,
                    after_mode: "000000".into(),
                    is_gitlink,
                },
            );
            continue;
        }

        let after_mode = if e.worktree_mode != "000000" {
            e.worktree_mode.clone()
        } else {
            detect_disk_mode(root, &e.path)
        };
        let change = if !has_head {
            "added"
        } else if x == b'R' {
            "renamed"
        } else if x == b'C' {
            "copied"
        } else if x == b'T' || y == b'T' {
            "typechanged"
        } else {
            "modified"
        };

        by_path.insert(
            e.path.clone(),
            WorkingFileCandidate {
                path: e.path.clone(),
                old_path: e.old_path.clone(),
                change: change.into(),
                has_before: has_head,
                before_oid: if has_head {
                    e.head_oid.clone()
                } else {
                    String::new()
                },
                before_mode: if has_head {
                    e.head_mode.clone()
                } else {
                    "000000".into()
                },
                read_after_disk: true,
                after_mode,
                is_gitlink,
            },
        );
    }
    by_path.into_values().collect()
}

fn detect_disk_mode(root: &Path, raw_path: &[u8]) -> String {
    if safe_relative(raw_path).is_err() {
        return "100644".into();
    }
    let Ok(meta) = fs::symlink_metadata(root.join(os(raw_path))) else {
        return "100644".into();
    };
    if meta.file_type().is_symlink() {
        return "120000".into();
    }
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        if meta.permissions().mode() & 0o111 != 0 {
            return "100755".into();
        }
    }
    "100644".into()
}

fn read_disk_content_for_snapshot(
    store: &Store,
    root: &Path,
    dir: &cap_std::fs::Dir,
    raw_path: &[u8],
    mode: &str,
) -> Result<Option<Content>> {
    let rel = safe_relative(raw_path)?;
    let full = root.join(rel);
    let meta = match fs::symlink_metadata(&full) {
        Ok(m) => m,
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok(None),
        Err(e) => return Err(e.into()),
    };
    if meta.file_type().is_symlink() {
        // 符号链接存字面目标路径，绝不跟随指向外部文件系统。
        let target = link_beneath_dir(dir, raw_path)?;
        let target_bytes = raw(target.as_os_str());
        return Ok(Some(store.put_blob(&target_bytes, None, "120000")?));
    }
    if meta.is_dir() {
        return Ok(Some(gitlink_content()));
    }
    let bytes = match read_beneath_dir(dir, raw_path, crate::git::MAX_BLOB) {
        Ok(b) => b,
        Err(e) if e.code == "FORBIDDEN_PATH" && !full.exists() => return Ok(None),
        Err(e) => return Err(e),
    };
    Ok(Some(store.put_blob(&bytes, None, mode)?))
}

fn is_empty_snapshot_error(err: &AppError) -> bool {
    matches!(
        err.code.as_str(),
        "EMPTY_WORKING_TREE" | "EMPTY_INDEX" | "EMPTY_RANGE" | "EMPTY_COMMIT"
    )
}
