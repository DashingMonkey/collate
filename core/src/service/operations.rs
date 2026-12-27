use super::*;
use crate::git::git_error;

impl Service {
    pub fn operation(&self, id: &str) -> Result<GitOperation> {
        let row=self.store.db.query_row("SELECT id,repo_id,kind,state,actual_commit_oid,actual_tree_oid,actual_message,error_json,updated_at,remote_name,target_ref FROM git_operations WHERE id=?1",[id],|r|Ok((GitOperation{id:r.get(0)?,repo_id:r.get(1)?,kind:r.get(2)?,state:r.get(3)?,actual_commit_oid:r.get(4)?,actual_tree_oid:r.get(5)?,actual_message:r.get(6)?,error:None,updated_at:r.get(8)?,remote_name:r.get(9)?,target_ref:r.get(10)?},r.get::<_,Option<String>>(7)?))).optional()?.ok_or_else(||AppError::i18n("NOT_FOUND","git.operationNotFound","操作记录不存在"))?;
        let (mut op, error) = row;
        op.error = error.map(|s| serde_json::from_str(&s)).transpose()?;
        Ok(op)
    }
    fn begin_operation(&self, p: &Value, kind: &str, repo: &str) -> Result<(String, bool)> {
        let op = string(p, "operationId")?;
        if uuid::Uuid::parse_str(op).is_err() {
            return Err(invalid_i18n(
                "git.operationIdUuid",
                "operationId 必须是 UUID",
            ));
        }
        let hash = digest(encode(&json!({"kind":kind,"params":p}))?.as_bytes());
        let existing: Option<String> = self
            .store
            .db
            .query_row(
                "SELECT request_hash FROM git_operations WHERE id=?1",
                [op],
                |r| r.get(0),
            )
            .optional()?;
        if let Some(old) = existing {
            if old != hash {
                return Err(invalid_i18n(
                    "git.operationIdReused",
                    "operationId 已用于另一组参数",
                ));
            }
            return Ok((op.into(), false));
        }
        let t = now();
        self.store.db.execute("INSERT INTO git_operations (id,repo_id,kind,state,request_hash,request_json,owner_session,created_at,updated_at) VALUES (?1,?2,?3,'prepared',?4,?5,?6,?7,?7)",params![op,repo,kind,hash,p.to_string(),self.session(),t])?;
        Ok((op.into(), true))
    }
    fn op_state(&self, op: &str, state: &str, error: Option<&AppError>) -> Result<()> {
        self.store.db.execute("UPDATE git_operations SET state=?1,error_json=?2,version=version+1,updated_at=?3 WHERE id=?4",params![state,error.map(encode).transpose()?,now(),op])?;
        Ok(())
    }
    pub(super) fn stage_operation(&self, p: &Value, unstage: bool) -> Result<Value> {
        let repo = string(p, "repoId")?;
        self.with_repo_index_lock(repo, || {
            let mut files: Vec<(String, Option<String>)> = Vec::new();
            for item in p["files"].as_array().map(Vec::as_slice).unwrap_or_default() {
                files.push((
                    string(item, "pathKey")?.to_string(),
                    optional_string(item, "oldPathKey").map(str::to_string),
                ));
            }
            let (op, fresh) =
                self.begin_operation(p, if unstage { "unstage" } else { "stage" }, repo)?;
            if fresh {
                self.op_state(&op, "executing", None)?;
                let outcome = self
                    .git()
                    .and_then(|git| git.stage(&self.store, repo, &files, unstage));
                match outcome {
                    Ok(()) => self.op_state(&op, "completed", None)?,
                    Err(e) => self.op_state(&op, "failed", Some(&e))?,
                }
            }
            value(self.operation(&op)?)
        })
    }
    pub(super) fn list_operations(&self, repo: Option<&str>) -> Result<Value> {
        let mut stmt = self.store.db.prepare(
            "SELECT id,repo_id,kind,state,actual_commit_oid,actual_tree_oid,actual_message,error_json,updated_at,remote_name,target_ref FROM git_operations WHERE (?1 IS NULL OR repo_id=?1) ORDER BY updated_at DESC LIMIT 100",
        )?;
        let rows = stmt.query_map([repo], |r| {
            Ok((
                GitOperation {
                    id: r.get(0)?,
                    repo_id: r.get(1)?,
                    kind: r.get(2)?,
                    state: r.get(3)?,
                    actual_commit_oid: r.get(4)?,
                    actual_tree_oid: r.get(5)?,
                    actual_message: r.get(6)?,
                    error: None,
                    updated_at: r.get(8)?,
                    remote_name: r.get(9)?,
                    target_ref: r.get(10)?,
                },
                r.get::<_, Option<String>>(7)?,
            ))
        })?;
        let mut ops = Vec::new();
        for row in rows {
            let (mut op, error) = row?;
            op.error = error.map(|s| serde_json::from_str(&s)).transpose()?;
            ops.push(op);
        }
        value(ops)
    }
    pub(super) fn prepare_commit(&self, p: &Value) -> Result<Value> {
        let repo = string(p, "repoId")?;
        self.with_repo_index_lock(repo, || self.prepare_commit_locked(p, repo))
    }
    fn prepare_commit_locked(&self, p: &Value, repo: &str) -> Result<Value> {
        let snap = self.snapshot(string(p, "snapshotId")?)?;
        if snap.repo_id != repo {
            return Err(invalid_i18n("git.snapshotRepoMismatch", "快照不属于此仓库"));
        }
        let draft = self
            .draft(repo)?
            .ok_or_else(|| invalid_i18n("git.enterCommitMessage", "请填写提交消息"))?;
        if draft.edit_version != number(p, "draftVersion")? || draft.snapshot_id != snap.id {
            return Err(AppError::i18n(
                "STATE_CHANGED",
                "git.draftOrSnapshotChanged",
                "草稿版本或快照已改变",
            ));
        }
        if draft.text.trim().is_empty() {
            return Err(invalid_i18n("git.commitMessageEmpty", "提交消息不能为空"));
        }
        let git = self.git()?;
        let paths = git.validate_identity(&self.store, repo)?;
        let status = git.status(&self.store, repo, self.session(), 0)?;
        if status.index_conflict {
            return Err(AppError::i18n(
                "INDEX_CONFLICT",
                "git.indexConflictExternal",
                "请在外部工具解决冲突",
            ));
        }
        if snap.head_oid != status.expected.head_oid
            || Some(&snap.index_tree_oid) != status.expected.index_tree_oid.as_ref()
            || snap.branch_ref != status.expected.branch_ref
        {
            return Err(AppError::i18n(
                "STATE_CHANGED",
                "git.stateChangedBeforeCommit",
                "暂存区或 HEAD 已改变，请刷新后重新提交",
            ));
        }
        if snap.files.is_empty() {
            return Err(AppError::i18n(
                "EMPTY_INDEX",
                "git.noStagedChanges",
                "没有暂存改动",
            ));
        }
        // High-level operations in an in-progress merge/rebase require a separate UX.
        for marker in [
            "MERGE_HEAD",
            "CHERRY_PICK_HEAD",
            "REVERT_HEAD",
            "rebase-merge",
            "rebase-apply",
        ] {
            if paths.git_dir.join(marker).exists() {
                return Err(AppError::i18n(
                    "UNSUPPORTED_CAPABILITY",
                    "git.repoInProgressOp",
                    "仓库正在合并、变基或拣选，请先在外部 Git 工具完成",
                ));
            }
        }
        let push = if p["push"] == true {
            Some(status.upstream.ok_or_else(|| {
                AppError::i18n(
                    "UPSTREAM_REQUIRED",
                    "git.upstreamRequired",
                    "未配置 upstream，请在外部 Git 工具设置后重试",
                )
            })?)
        } else {
            None
        };
        let plan = json!({"id":id(),"repoId":repo,"snapshotId":snap.id,"expectedHeadOid":snap.head_oid,"expectedIndexTreeOid":snap.index_tree_oid,"branchRef":snap.branch_ref,"messageText":draft.text,"draftId":draft.id,"draftVersion":draft.edit_version,"pushTarget":push,"createdAt":now(),"consistencyMode":"normal-verify"});
        self.store.db.execute(
            "INSERT INTO commit_plans VALUES (?1,?2,?3,?4)",
            params![string(&plan, "id")?, repo, plan.to_string(), now()],
        )?;
        Ok(plan)
    }
    pub(super) fn execute_commit(&self, p: &Value) -> Result<Value> {
        let plan: Value = self.store.get_json(
            "SELECT value_json FROM commit_plans WHERE id=?1",
            string(p, "planId")?,
        )?;
        let repo = string(&plan, "repoId")?;
        let sync_lock = (!plan["pushTarget"].is_null()).then(|| self.repo_sync_lock(repo));
        let _sync_guard = sync_lock
            .as_ref()
            .map(|l| l.lock().unwrap_or_else(|e| e.into_inner()));
        let (op, fresh) = self.begin_operation(p, "commit", repo)?;
        if !fresh {
            return value(self.operation(&op)?);
        }
        // D05 confirmed 2026-11-02: normal git commit with before/after verification.
        if self.store.setting("consistencyMode")? != "normal-verify" {
            self.op_state(
                &op,
                "rejected_before_commit",
                Some(&AppError::i18n(
                    "POLICY_REQUIRED",
                    "git.policyRequired",
                    "请在设置中确认常规提交并前后核对的并发策略（D05）",
                )),
            )?;
            return value(self.operation(&op)?);
        }
        match self.commit_inner(&op, &plan) {
            Ok(()) => {}
            Err(e) => {
                let current = self.operation(&op)?;
                let state = match current.state.as_str() {
                    "prepared" | "validating" => "rejected_before_commit",
                    "committing" => "commit_outcome_unknown",
                    "committed" => "committed_push_failed",
                    "pushing" => "push_outcome_unknown",
                    _ => "failed",
                };
                self.op_state(&op, state, Some(&e))?;
            }
        }
        value(self.operation(&op)?)
    }
    fn commit_inner(&self, op: &str, plan: &Value) -> Result<()> {
        let repo = string(plan, "repoId")?;
        let actual_to_push = self.with_repo_index_lock(repo, || {
            self.op_state(op, "validating", None)?;
            let git = self.git()?;
            let paths = git.validate_identity(&self.store, repo)?;
            let head = git.head(&paths.root);
            let tree = git.tree(&paths.root)?;
            let expected_head = optional_string(plan, "expectedHeadOid");
            let expected_tree = string(plan, "expectedIndexTreeOid")?;
            if head.as_deref() != expected_head
                || tree != expected_tree
                || git.branch(&paths.root).as_deref() != optional_string(plan, "branchRef")
            {
                return Err(AppError::i18n(
                    "STATE_CHANGED",
                    "git.stateChangedBeforeCommitInner",
                    "提交前暂存区、分支或 HEAD 已改变",
                ));
            }
            let draft = self
                .draft(repo)?
                .ok_or_else(|| invalid_i18n("git.draftNotFound", "草稿不存在"))?;
            if draft.id != string(plan, "draftId")?
                || draft.edit_version != number(plan, "draftVersion")?
            {
                return Err(AppError::i18n(
                    "STATE_CHANGED",
                    "git.commitMessageChanged",
                    "提交消息已改变，请重新发起",
                ));
            }
            self.store.db.execute("UPDATE git_operations SET snapshot_id=?1,expected_head_oid=?2,expected_index_tree_oid=?3,requested_message=?4,remote_name=?5,target_ref=?6 WHERE id=?7",params![string(plan,"snapshotId")?,expected_head,expected_tree,string(plan,"messageText")?,optional_string(&plan["pushTarget"],"remote"),optional_string(&plan["pushTarget"],"targetRef"),op])?;
            self.op_state(op, "committing", None)?;
            let out = git.run(
                &paths.root,
                &["commit", "--file=-"],
                Some(string(plan, "messageText")?.as_bytes()),
                true,
            )?;
            let actual = git.head(&paths.root);
            if actual == head {
                let error = if out.success {
                    AppError::i18n(
                        "OUTCOME_UNKNOWN",
                        "git.commitNoNewHead",
                        "Git 返回成功但未观察到新提交，请核对",
                    )
                } else {
                    git_error(&out.stderr)
                };
                self.op_state(
                    op,
                    if out.success {
                        "commit_outcome_unknown"
                    } else {
                        "commit_failed"
                    },
                    Some(&error),
                )?;
                return Ok(None);
            }
            let Some(actual) = actual else {
                return Err(AppError::i18n(
                    "OUTCOME_UNKNOWN",
                    "git.headUnavailableAfterCommit",
                    "提交后 HEAD 不可用",
                ));
            };
            let actual_tree =
                git.text(&paths.root, &["show", "-s", "--format=%T", &actual, "--"])?;
            let parents = git.text(&paths.root, &["show", "-s", "--format=%P", &actual, "--"])?;
            let message = git.text(&paths.root, &["show", "-s", "--format=%B", &actual, "--"])?;
            self.store.db.execute("UPDATE git_operations SET actual_commit_oid=?1,actual_tree_oid=?2,actual_message=?3,updated_at=?4 WHERE id=?5",params![actual,actual_tree,message,now(),op])?;
            if !out.success
                || actual_tree != expected_tree
                || parents != expected_head.unwrap_or("")
                || git.branch(&paths.root).as_deref() != optional_string(plan, "branchRef")
                || git.head(&paths.root).as_deref() != Some(actual.as_str())
            {
                self.op_state(op,"committed_unverified",Some(&AppError::i18n("STATE_CHANGED","git.committedUnverified","本地提交已创建，但内容或分支状态与提交计划不一致，已停止自动推送。请核对实际 commit；不会自动回滚或重复提交。")))?;
                return Ok(None);
            }
            self.op_state(op, "committed", None)?;
            self.store.db.execute(
                "UPDATE message_drafts SET text='',edit_version=edit_version+1,updated_at=?1 WHERE id=?2 AND edit_version=?3",
                params![now(), draft.id, draft.edit_version],
            )?;
            Ok(Some(actual))
        })?;
        let Some(actual_to_push) = actual_to_push else {
            return Ok(());
        };
        // 本地提交完成后已释放 index 锁，网络推送阶段不再阻塞本仓的 status/diff 查询。
        if !plan["pushTarget"].is_null() {
            self.op_state(op, "pushing", None)?;
            self.push_oid(
                op,
                repo,
                &actual_to_push,
                string(&plan["pushTarget"], "remote")?,
                string(&plan["pushTarget"], "targetRef")?,
                true,
            )?;
        } else {
            self.op_state(op, "completed", None)?;
        }
        Ok(())
    }
    fn push_oid(
        &self,
        op: &str,
        repo: &str,
        oid: &str,
        remote: &str,
        target: &str,
        after_commit: bool,
    ) -> Result<()> {
        valid_oid(oid)?;
        let git = self.git()?;
        let root = Git::paths(&self.store, repo)?.root;
        if !target.starts_with("refs/heads/")
            || target.contains(char::is_whitespace)
            || remote.starts_with('-')
            || remote.is_empty()
        {
            return Err(invalid_i18n("git.invalidPushTarget", "推送目标无效"));
        }
        let remotes = git.text(&root, &["remote"])?;
        if !remotes.lines().any(|r| r == remote) {
            return Err(invalid_i18n("git.remoteNotConfigured", "远端未配置"));
        }
        self.store.db.execute("UPDATE git_operations SET actual_commit_oid=?1,remote_name=?2,target_ref=?3 WHERE id=?4",params![oid,remote,target,op])?;
        let out = git.run(
            &root,
            &[
                "push",
                "--porcelain",
                "--",
                remote,
                &format!("{oid}:{target}"),
            ],
            None,
            true,
        )?;
        if out.success {
            self.op_state(op, "completed", None)?;
        } else {
            // A failed transport may still have delivered the update. Reconcile before retry.
            let observed = git.optional(&root, &["ls-remote", "--refs", "--", remote, target]);
            if observed.as_ref().and_then(|s| s.split_whitespace().next()) == Some(oid) {
                self.op_state(op, "completed", None)?;
            } else {
                let error = git_error(&out.stderr);
                let state = if observed.is_none() {
                    "push_outcome_unknown"
                } else if after_commit {
                    "committed_push_failed"
                } else {
                    "failed"
                };
                self.op_state(op, state, Some(&error))?;
            }
        }
        Ok(())
    }
    pub(super) fn sync_operation(&self, method: &str, p: &Value) -> Result<Value> {
        let repo = string(p, "repoId")?;
        let sync_lock = self.repo_sync_lock(repo);
        let _sync_guard = sync_lock.lock().unwrap_or_else(|e| e.into_inner());
        let kind = method.trim_start_matches("git.");
        let (op, fresh) = self.begin_operation(p, kind, repo)?;
        if fresh {
            self.op_state(&op, "validating", None)?;
            if let Err(e) = self.sync_inner(&op, kind, repo, p) {
                let current = self.operation(&op)?;
                self.op_state(
                    &op,
                    if current.state == "pushing" {
                        "push_outcome_unknown"
                    } else {
                        "failed"
                    },
                    Some(&e),
                )?;
            }
        }
        value(self.operation(&op)?)
    }
    fn sync_inner(&self, op: &str, kind: &str, repo: &str, p: &Value) -> Result<()> {
        let git = self.git()?;
        let paths = git.validate_identity(&self.store, repo)?;
        if kind == "pull"
            && [
                "MERGE_HEAD",
                "CHERRY_PICK_HEAD",
                "REVERT_HEAD",
                "rebase-merge",
                "rebase-apply",
            ]
            .iter()
            .any(|marker| paths.git_dir.join(marker).exists())
        {
            return Err(AppError::i18n(
                "UNSUPPORTED_CAPABILITY",
                "git.repoInProgressOp",
                "仓库正在合并、变基或拣选，请先在外部 Git 工具完成",
            ));
        }
        if kind == "push" {
            let (oid, remote, target) =
                if let Some(previous) = optional_string(p, "retryOperationId") {
                    let original = self.operation(previous)?;
                    if original.repo_id != repo
                        || !["committed_push_failed", "push_outcome_unknown", "failed"]
                            .contains(&original.state.as_str())
                    {
                        return Err(invalid_i18n("git.cannotRetryPush", "该操作不能重试推送"));
                    }
                    let oid = original.actual_commit_oid.ok_or_else(|| {
                        invalid_i18n("git.noCommitOnOriginalOp", "原操作没有明确提交")
                    })?;
                    let (remote, target): (String, String) = self.store.db.query_row(
                        "SELECT remote_name,target_ref FROM git_operations WHERE id=?1",
                        [previous],
                        |r| Ok((r.get(0)?, r.get(1)?)),
                    )?;
                    (oid, remote, target)
                } else {
                    self.with_repo_index_lock(repo, || {
                        let status = git.status(&self.store, repo, self.session(), 0)?;
                        let upstream = status.upstream.ok_or_else(|| {
                            AppError::i18n(
                                "UPSTREAM_REQUIRED",
                                "git.noUpstreamForPush",
                                "没有明确 upstream，请先在外部 Git 工具配置",
                            )
                        })?;
                        Ok((
                            status
                                .expected
                                .head_oid
                                .ok_or_else(|| invalid_i18n("git.noCommitsYet", "尚无提交"))?,
                            upstream.remote,
                            upstream.target_ref,
                        ))
                    })?
                };
            self.op_state(op, "pushing", None)?;
            return self.push_oid(op, repo, &oid, &remote, &target, false);
        }
        if kind == "fetch" {
            let remote = git
                .upstream(&paths.root)
                .map(|u| u.remote)
                .or_else(|| {
                    git.optional(&paths.root, &["remote"])
                        .filter(|s| s.lines().count() == 1)
                })
                .ok_or_else(|| {
                    AppError::i18n(
                        "UPSTREAM_REQUIRED",
                        "git.noUniqueRemoteOrUpstream",
                        "没有唯一远端或 upstream，请先配置",
                    )
                })?;
            self.op_state(op, "executing", None)?;
            let out = git.run(&paths.root, &["fetch", "--", &remote], None, true)?;
            if !out.success {
                return Err(git_error(&out.stderr));
            }
            self.op_state(op, "completed", None)?;
            return Ok(());
        }
        // 不再提前拦截已暂存改动（对齐 VS Code 与 dsh-git-panel）：
        // 若已暂存文件与远端改动无冲突，git pull 可直接拉取并保留暂存区；
        // 若确实冲突或策略要求干净 index，由 git 自身安全拒绝且绝不自动 stash。
        let status =
            self.with_repo_index_lock(repo, || git.status(&self.store, repo, self.session(), 0))?;
        let upstream = status.upstream.ok_or_else(|| {
            AppError::i18n(
                "UPSTREAM_REQUIRED",
                "git.noUpstreamForPull",
                "未配置 upstream",
            )
        })?;
        let branch = git.branch(&paths.root).ok_or_else(|| {
            AppError::i18n(
                "UNSUPPORTED_CAPABILITY",
                "git.detachedHeadNoPull",
                "detached HEAD 不支持 Pull",
            )
        })?;
        let name = branch.trim_start_matches("refs/heads/");
        if ["rebase.autoStash", "merge.autoStash"].iter().any(|key| {
            git.optional(&paths.root, &["config", "--bool", key])
                .as_deref()
                == Some("true")
        }) {
            return Err(AppError::i18n(
                "AUTOSTASH_CONFIGURED",
                "git.autoStashConfigured",
                "仓库配置了自动 stash，请先在外部明确处理该策略",
            ));
        }
        let strategy = optional_string(p, "strategy");
        if strategy.is_some_and(|s| !["ff-only", "merge", "rebase"].contains(&s)) {
            return Err(invalid_i18n("git.invalidPullStrategy", "Pull 策略"));
        }
        let configured = git
            .optional(
                &paths.root,
                &["config", "--get", &format!("branch.{name}.rebase")],
            )
            .or_else(|| git.optional(&paths.root, &["config", "--get", "pull.rebase"]))
            .or_else(|| git.optional(&paths.root, &["config", "--get", "pull.ff"]));
        // Fetch first to make a divergence decision using real remote refs.
        self.op_state(op, "executing", None)?;
        let fetched = git.run(&paths.root, &["fetch", "--", &upstream.remote], None, true)?;
        if !fetched.success {
            return Err(git_error(&fetched.stderr));
        }
        self.with_repo_index_lock(repo, || {
            let after = git.status(&self.store, repo, self.session(), 0)?;
            // 未暂存 / 未跟踪文件在 Fetch 前后本来就可能存在，不再作为"状态变化"；
            // HEAD、index tree 与分支仍是冻结基准，任一变化即中止。
            if after.expected.head_oid != status.expected.head_oid
                || after.expected.index_tree_oid != status.expected.index_tree_oid
                || after.expected.branch_ref != status.expected.branch_ref
            {
                return Err(AppError::i18n(
                    "STATE_CHANGED",
                    "git.worktreeChangedDuringFetch",
                    "Fetch 期间工作区发生变化，未执行 Pull",
                ));
            }
            if configured.is_none()
                && strategy.is_none()
                && after
                    .upstream
                    .as_ref()
                    .is_some_and(|u| u.ahead > 0 && u.behind > 0)
            {
                return Err(AppError::i18n(
                    "PULL_STRATEGY_REQUIRED",
                    "git.pullStrategyRequired",
                    "本地与远端已分叉且未配置 Pull 策略，请选择 merge、rebase 或 ff-only",
                ));
            }
            let mut args = vec!["pull"];
            match strategy {
                Some("merge") => args.push("--no-rebase"),
                Some("rebase") => args.push("--rebase"),
                Some("ff-only") => args.push("--ff-only"),
                _ if configured.is_none() => args.push("--ff-only"),
                _ => {}
            }
            let out = git.run(&paths.root, &args, None, true)?;
            if !out.success {
                return Err(git_error(&out.stderr));
            }
            self.op_state(op, "completed", None)?;
            Ok(())
        })
    }
    /// 生成一次性重置计划：记录分支引用、HEAD、目标父提交、索引树、待丢弃已跟踪改动内容指纹，
    /// 以及 Hard Reset 会撞上的未跟踪/被忽略文件冲突列表，供确认弹窗展示并在执行前严格复核。
    pub(super) fn prepare_reset(&self, p: &Value) -> Result<Value> {
        let repo = string(p, "repoId")?;
        let mode = string(p, "mode")?;
        if !["soft", "hard"].contains(&mode) {
            return Err(invalid_i18n(
                "git.invalidResetMode",
                "Reset 模式仅支持 soft 或 hard",
            ));
        }
        self.with_repo_index_lock(repo, || {
            let git = self.git()?;
            let paths = git.validate_identity(&self.store, repo)?;
            if [
                "MERGE_HEAD",
                "CHERRY_PICK_HEAD",
                "REVERT_HEAD",
                "rebase-merge",
                "rebase-apply",
            ]
            .iter()
            .any(|marker| paths.git_dir.join(marker).exists())
            {
                return Err(AppError::i18n(
                    "UNSUPPORTED_CAPABILITY",
                    "git.repoInProgressOp",
                    "仓库正在合并、变基或拣选，请先在外部 Git 工具完成",
                ));
            }
            let head_oid = git.head(&paths.root).ok_or_else(|| {
                AppError::i18n(
                    "NO_PARENT_COMMIT",
                    "git.noParentCommit",
                    "没有上一个提交可以回退（这是仓库的第一个提交）",
                )
            })?;
            let target_oid = git
                .optional(
                    &paths.root,
                    &["rev-parse", "-q", "--verify", "HEAD~1^{commit}"],
                )
                .ok_or_else(|| {
                    AppError::i18n(
                        "NO_PARENT_COMMIT",
                        "git.noParentCommit",
                        "没有上一个提交可以回退（这是仓库的第一个提交）",
                    )
                })?;
            let branch_ref = git.branch(&paths.root);
            let branch_name = branch_ref
                .as_deref()
                .map(|b| b.trim_start_matches("refs/heads/").to_string())
                .unwrap_or_else(|| "detached HEAD".to_string());
            let index_tree_oid = git.tree(&paths.root).ok();
            let (dirty_paths, dirty_digest, untracked_conflicts) = if mode == "hard" {
                let (dirty, digest) = git.dirty_tracked_snapshot(&paths.root)?;
                let conflicts = git.reset_hard_untracked_conflicts(&paths.root, &target_oid)?;
                (dirty, digest, conflicts)
            } else {
                (Vec::new(), String::new(), Vec::new())
            };

            let plan_id = id();
            {
                let mut state = self
                    .shared
                    .reset_plans
                    .lock()
                    .unwrap_or_else(|e| e.into_inner());
                state.seq = state.seq.saturating_add(1);
                let seq = state.seq;
                state.entries.insert(
                    plan_id.clone(),
                    ResetPlan {
                        repo_id: repo.to_string(),
                        mode: mode.to_string(),
                        branch_ref: branch_ref.clone(),
                        head_oid: head_oid.clone(),
                        target_oid: target_oid.clone(),
                        index_tree_oid: index_tree_oid.clone(),
                        dirty_paths: dirty_paths.clone(),
                        dirty_digest,
                        seq,
                    },
                );
                if state.entries.len() > 64 {
                    let mut by_seq: Vec<(u64, String)> = state
                        .entries
                        .iter()
                        .map(|(k, v)| (v.seq, k.clone()))
                        .collect();
                    by_seq.sort_by_key(|(s, _)| *s);
                    let drop_count = state.entries.len().saturating_sub(64);
                    for (_, key) in by_seq.into_iter().take(drop_count) {
                        state.entries.remove(&key);
                    }
                }
            }

            Ok(json!({
                "planId": plan_id,
                "repoId": repo,
                "mode": mode,
                "branchName": branch_name,
                "branchRef": branch_ref,
                "headOid": head_oid,
                "targetOid": target_oid,
                "indexTreeOid": index_tree_oid,
                "discardPaths": dirty_paths,
                "untrackedConflicts": untracked_conflicts,
            }))
        })
    }

    /// 执行 `git reset --soft/--hard HEAD~1`：强制复核 expectedHeadOid、一次性重置计划（分支、目标父提交、
    /// 索引树与待丢弃内容指纹）及 Hard Reset 未跟踪/忽略文件冲突，避免误撤或覆盖本地数据。
    pub(super) fn reset_operation(&self, p: &Value) -> Result<Value> {
        let repo = string(p, "repoId")?;
        self.with_repo_index_lock(repo, || {
            let (op, fresh) = self.begin_operation(p, "reset", repo)?;
            if fresh {
                self.op_state(&op, "validating", None)?;
                if let Err(e) = self.reset_inner(&op, repo, p) {
                    self.op_state(&op, "failed", Some(&e))?;
                }
            }
            value(self.operation(&op)?)
        })
    }
    fn reset_inner(&self, op: &str, repo: &str, p: &Value) -> Result<()> {
        let mode = string(p, "mode")?;
        if !["soft", "hard"].contains(&mode) {
            return Err(invalid_i18n(
                "git.invalidResetMode",
                "Reset 模式仅支持 soft 或 hard",
            ));
        }
        let expected_head = string(p, "expectedHeadOid")?;
        valid_oid(expected_head)?;
        let plan_id = match p.get("planId") {
            None | Some(Value::Null) => None,
            Some(Value::String(s)) if !s.trim().is_empty() => Some(s.trim()),
            _ => return Err(invalid("planId")),
        };
        // 若携带 planId，一次性取出并作废，防止旧确认在状态变化后被重复使用。
        let consumed_plan = if let Some(pid) = plan_id {
            let plan = self
                .shared
                .reset_plans
                .lock()
                .unwrap_or_else(|e| e.into_inner())
                .entries
                .remove(pid)
                .ok_or_else(|| {
                    AppError::i18n(
                        "STATE_CHANGED",
                        "git.resetPlanExpired",
                        "重置确认计划已失效或已使用，请重新预览并确认",
                    )
                })?;
            if plan.repo_id != repo || plan.mode != mode || plan.head_oid != expected_head {
                return Err(AppError::i18n(
                    "STATE_CHANGED",
                    "git.resetPlanExpired",
                    "重置确认计划已失效或已使用，请重新预览并确认",
                ));
            }
            Some(plan)
        } else {
            None
        };

        let git = self.git()?;
        let paths = git.validate_identity(&self.store, repo)?;
        if [
            "MERGE_HEAD",
            "CHERRY_PICK_HEAD",
            "REVERT_HEAD",
            "rebase-merge",
            "rebase-apply",
        ]
        .iter()
        .any(|marker| paths.git_dir.join(marker).exists())
        {
            return Err(AppError::i18n(
                "UNSUPPORTED_CAPABILITY",
                "git.repoInProgressOp",
                "仓库正在合并、变基或拣选，请先在外部 Git 工具完成",
            ));
        }
        let current_head = git.head(&paths.root);
        if current_head.as_deref() != Some(expected_head) {
            let cur_short = current_head
                .as_deref()
                .map(|s| &s[..s.len().min(8)])
                .unwrap_or("none");
            let want_short = &expected_head[..expected_head.len().min(8)];
            return Err(AppError::i18n(
                "STATE_CHANGED",
                "git.headMovedBeforeReset",
                format!(
                    "HEAD 已不在目标提交上（当前 {cur_short}，期望 {want_short}），已取消撤销以免误撤其他提交"
                ),
            )
            .with_params([("current", cur_short), ("expected", want_short)]));
        }
        let target_oid = git
            .optional(
                &paths.root,
                &["rev-parse", "-q", "--verify", "HEAD~1^{commit}"],
            )
            .ok_or_else(|| {
                AppError::i18n(
                    "NO_PARENT_COMMIT",
                    "git.noParentCommit",
                    "没有上一个提交可以回退（这是仓库的第一个提交）",
                )
            })?;

        let current_branch = git.branch(&paths.root);
        if let Some(ref plan) = consumed_plan {
            let current_index_tree = git.tree(&paths.root).ok();
            if current_branch != plan.branch_ref
                || target_oid != plan.target_oid
                || current_index_tree != plan.index_tree_oid
            {
                return Err(AppError::i18n(
                    "STATE_CHANGED",
                    "git.resetStateChanged",
                    "分支、暂存区或待丢弃改动已发生变化，已取消执行；请刷新预览后重新确认",
                ));
            }
        } else if let Some(raw_branch) = p.get("expectedBranchRef") {
            let expected_branch = match raw_branch {
                Value::Null => None,
                Value::String(s) if !s.trim().is_empty() => Some(s.trim().to_string()),
                Value::String(_) => None,
                _ => return Err(invalid("expectedBranchRef")),
            };
            if current_branch != expected_branch {
                return Err(AppError::i18n(
                    "STATE_CHANGED",
                    "git.resetStateChanged",
                    "分支、暂存区或待丢弃改动已发生变化，已取消执行；请刷新预览后重新确认",
                ));
            }
        }

        // Hard Reset 会覆盖挡路的未跟踪/忽略文件，并清空已跟踪文件的未提交修改（均不在 reflog 里）。
        if mode == "hard" {
            let conflicts = git.reset_hard_untracked_conflicts(&paths.root, &target_oid)?;
            if !conflicts.is_empty() {
                let count = conflicts.len().to_string();
                let preview = if conflicts.len() <= 3 {
                    conflicts.join(", ")
                } else {
                    format!(
                        "{}, … (+{})",
                        conflicts[..3].join(", "),
                        conflicts.len() - 3
                    )
                };
                return Err(AppError::i18n(
                    "UNTRACKED_CONFLICT",
                    "git.hardResetUntrackedConflict",
                    format!(
                        "目标提交将写入以下 {count} 个路径，与本地未跟踪或被忽略的文件/目录冲突（{preview}），已中止 Hard Reset 以保护本地数据"
                    ),
                )
                .with_params([("count", count), ("paths", preview)]));
            }

            let confirmed = p
                .get("confirmDiscard")
                .and_then(Value::as_bool)
                .unwrap_or(false);
            if let Some(ref plan) = consumed_plan {
                let (current_dirty, current_digest) = git.dirty_tracked_snapshot(&paths.root)?;
                if current_dirty != plan.dirty_paths || current_digest != plan.dirty_digest {
                    return Err(AppError::i18n(
                        "STATE_CHANGED",
                        "git.resetStateChanged",
                        "分支、暂存区或待丢弃改动已发生变化，已取消执行；请刷新预览后重新确认",
                    ));
                }
                if !current_dirty.is_empty() && !confirmed {
                    let count = current_dirty.len().to_string();
                    return Err(AppError::i18n(
                        "WORKTREE_DIRTY",
                        "git.hardResetDirty",
                        format!(
                            "工作区有 {count} 个已跟踪文件存在未提交修改，Hard Reset 会一并丢弃，已取消执行"
                        ),
                    )
                    .with_params([("count", count)]));
                }
            } else {
                let dirty = git.dirty_tracked(&paths.root)?;
                // 前端确认时看到的文件数；实际更多说明状态快照已过期，按未确认处理。
                let confirmed_count = p.get("confirmDiscardCount").and_then(Value::as_u64);
                let under_confirmed =
                    confirmed_count.is_some_and(|count| dirty.len() as u64 > count);
                if !dirty.is_empty() && (!confirmed || under_confirmed) {
                    let count = dirty.len().to_string();
                    return Err(AppError::i18n(
                        "WORKTREE_DIRTY",
                        "git.hardResetDirty",
                        format!(
                            "工作区有 {count} 个已跟踪文件存在未提交修改，Hard Reset 会一并丢弃，已取消执行"
                        ),
                    )
                    .with_params([("count", count)]));
                }
            }
        }
        self.store.db.execute(
            "UPDATE git_operations SET expected_head_oid=?1,updated_at=?2 WHERE id=?3",
            params![expected_head, now(), op],
        )?;
        self.op_state(op, "executing", None)?;
        let flag = if mode == "hard" { "--hard" } else { "--soft" };
        let out = git.run(&paths.root, &["reset", flag, &target_oid], None, true)?;
        if !out.success {
            return Err(git_error(&out.stderr));
        }
        let actual_head = git.head(&paths.root);
        let actual_tree = git.tree(&paths.root).ok();
        self.store.db.execute(
            "UPDATE git_operations SET actual_commit_oid=?1,actual_tree_oid=?2,updated_at=?3 WHERE id=?4",
            params![actual_head, actual_tree, now(), op],
        )?;
        self.op_state(op, "completed", None)?;
        Ok(())
    }
    pub(super) fn reconcile(&self, p: &Value) -> Result<Value> {
        let operation = self.operation(string(p, "operationId")?)?;
        let git = self.git()?;
        let root = Git::paths(&self.store, &operation.repo_id)?.root;
        let current_tree =
            self.with_repo_index_lock(&operation.repo_id, || Ok(git.tree(&root).ok()))?;
        let mut facts = json!({"currentHead":git.head(&root),"currentTree":current_tree,"automaticReplay":false});
        if let Some(oid) = &operation.actual_commit_oid {
            let target:Option<(String,String)>=self.store.db.query_row("SELECT remote_name,target_ref FROM git_operations WHERE id=?1 AND remote_name IS NOT NULL AND target_ref IS NOT NULL",[&operation.id],|r|Ok((r.get(0)?,r.get(1)?))).optional()?;
            if let Some((remote, target)) = target {
                let observed =
                    git.optional(&root, &["ls-remote", "--refs", "--", &remote, &target]);
                let remote_oid = observed.as_ref().and_then(|s| s.split_whitespace().next());
                facts["remoteOid"] = json!(remote_oid);
                if remote_oid == Some(oid)
                    && ["push_outcome_unknown", "committed_push_failed"]
                        .contains(&operation.state.as_str())
                {
                    self.op_state(&operation.id, "completed", None)?;
                }
            }
        }
        // HEAD similarity after a crash cannot prove which process created a commit.
        Ok(json!({"operation":self.operation(&operation.id)?,"facts":facts}))
    }
}
