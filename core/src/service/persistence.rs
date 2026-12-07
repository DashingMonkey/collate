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
        let git = self.git()?;
        let mut snapshots = Vec::new();
        let mut seen = std::collections::HashSet::new();
        let mut total = 0usize;
        let mut commit_mode: Option<bool> = None;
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
            let is_commit = requested_commit.is_some();
            if let Some(prev) = commit_mode {
                if prev != is_commit {
                    return Err(invalid_i18n(
                        "snapshot.mixedBatchModes",
                        "单次批次不能混用暂存区与历史提交快照",
                    ));
                }
            } else {
                commit_mode = Some(is_commit);
            }
            let paths = git.validate_identity(&self.store, repo)?;
            let (head_oid, tree, branch_ref, changes, commit_oid, commit_subject, expected_check) =
                if let Some(raw_commit) = requested_commit {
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
                        return Err(AppError::i18n(
                            "EMPTY_COMMIT",
                            "snapshot.emptyCommit",
                            "所选提交没有文件变更",
                        ));
                    }
                    (
                        Some(verified_commit.clone()),
                        commit_tree,
                        None,
                        changes,
                        Some(verified_commit),
                        Some(subject),
                        None,
                    )
                } else {
                    let index_lock = self.repo_index_lock(repo);
                    let _index_guard = index_lock.lock().unwrap_or_else(|e| e.into_inner());
                    let status = git.status(&self.store, repo, self.session(), 0)?;
                    let tree = status.expected.index_tree_oid.clone().ok_or_else(|| {
                        AppError::i18n(
                            "INDEX_CONFLICT",
                            "snapshot.indexConflictCapture",
                            "暂存区存在冲突，请在外部工具解决",
                        )
                    })?;
                    let base = match status.expected.head_oid.clone() {
                        Some(h) => h,
                        None => git.empty_tree(&paths.root)?,
                    };
                    let changes = git.changes(&paths.root, &base, &tree)?;
                    if changes.is_empty() {
                        return Err(AppError::i18n(
                            "EMPTY_INDEX",
                            "snapshot.emptyIndex",
                            "仓库没有暂存改动",
                        ));
                    }
                    (
                        status.expected.head_oid.clone(),
                        tree,
                        status.expected.branch_ref.clone(),
                        changes,
                        None,
                        None,
                        Some(status.expected),
                    )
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
                for f in chunk {
                    items.push((f.before_oid.clone(), f.before_mode.clone()));
                    items.push((f.after_oid.clone(), f.after_mode.clone()));
                }
                let mut contents = git
                    .objects_batch(&self.store, &paths.root, &items)?
                    .into_iter();
                for f in chunk {
                    let before = contents.next().ok_or_else(|| {
                        AppError::i18n(
                            "INTERNAL_ERROR",
                            "snapshot.missingBatchObject",
                            "对象批处理结果缺失",
                        )
                    })?;
                    let after = contents.next().ok_or_else(|| {
                        AppError::i18n(
                            "INTERNAL_ERROR",
                            "snapshot.missingBatchObject",
                            "对象批处理结果缺失",
                        )
                    })?;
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
                let index_lock = self.repo_index_lock(repo);
                let _index_guard = index_lock.lock().unwrap_or_else(|e| e.into_inner());
                if expected.head_oid != git.head(&paths.root)
                    || tree != git.tree(&paths.root)?
                    || expected.branch_ref != git.branch(&paths.root)
                {
                    return Err(AppError::i18n(
                        "STATE_CHANGED",
                        "snapshot.changedDuringCapture",
                        "快照捕获期间暂存区或 HEAD 改变",
                    ));
                }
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
            });
        }
        for snapshot in &snapshots {
            if snapshot.target_kind.as_deref() == Some("commit") {
                continue;
            }
            let index_lock = self.repo_index_lock(&snapshot.repo_id);
            let _index_guard = index_lock.lock().unwrap_or_else(|e| e.into_inner());
            let paths = git.validate_identity(&self.store, &snapshot.repo_id)?;
            if snapshot.head_oid != git.head(&paths.root)
                || snapshot.index_tree_oid != git.tree(&paths.root)?
                || snapshot.branch_ref != git.branch(&paths.root)
            {
                return Err(AppError::i18n(
                    "STATE_CHANGED",
                    "snapshot.changedDuringJointCapture",
                    "联合捕获期间某仓库发生变化；未登记部分范围",
                ));
            }
        }
        let tx = self.store.begin_immediate()?;
        for s in &snapshots {
            let manifest = encode(s)?;
            tx.execute("INSERT INTO snapshots (id,repo_id,repository_name,head_oid,index_tree_oid,object_format,branch_name,manifest_digest,completeness,limitations_json,captured_at,manifest_json) VALUES (?1,?2,?3,?4,?5,?6,?7,?8,'complete','[]',?9,?10)",params![s.id,s.repo_id,s.repository_display_name,s.head_oid,s.index_tree_oid,s.object_format,s.branch_ref,digest(manifest.as_bytes()),s.captured_at,manifest])?;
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
