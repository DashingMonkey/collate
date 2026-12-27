use crate::{
    error::{AppError, Result, invalid, invalid_i18n},
    git::{DIFF_PREVIEW_BYTES, Git, git_error, valid_oid},
    lease::{NamedFileLock, SessionLease},
    model::*,
    store::{GC_GRACE_SECONDS, GC_RETENTION_DAYS, OpenMode, SCHEMA_VERSION, Store, encode},
    util::*,
};
use rusqlite::{OptionalExtension, params};
use serde_json::{Value, json};
use std::{
    collections::{HashMap, VecDeque},
    fs,
    path::{Path, PathBuf},
    sync::{
        Arc, Mutex, RwLock,
        atomic::{AtomicU32, Ordering},
    },
    time::{Duration, Instant},
};

mod operations;
mod persistence;
mod reviews;

struct HistoryState {
    entries: HashMap<String, HistoryCursor>,
    seq: u64,
}

pub(crate) struct ResetPlan {
    pub(crate) repo_id: String,
    pub(crate) mode: String,
    pub(crate) branch_ref: Option<String>,
    pub(crate) head_oid: String,
    pub(crate) target_oid: String,
    pub(crate) index_tree_oid: Option<String>,
    pub(crate) dirty_paths: Vec<String>,
    pub(crate) dirty_digest: String,
    pub(crate) seq: u64,
}

pub(crate) struct ResetPlanState {
    pub(crate) entries: HashMap<String, ResetPlan>,
    pub(crate) seq: u64,
}

/// 跨并发工作连接共享的只读/细粒度协调状态：
/// - `git` 用 `RwLock` 保护，所有读操作与 Git 子进程并发无阻塞，仅 `git.configure` 短暂写锁；
/// - `repo_index_locks` 按仓库粒度串行化会接触 `.git/index`（含 `git write-tree`）的操作，防止同仓并发撞上 `.git/index.lock`；
/// - `repo_sync_locks` 按仓库粒度串行化网络同步（`push`/`fetch`/`pull`），不阻塞同仓的 `status`/`diff` 与其他仓库的一切操作；
/// - 严格加锁顺序：`repo_sync_lock` 永远先于 `repo_index_lock`（杜绝死锁）；
/// - `histories` 仅在存取分页游标时微秒级持锁，绝不跨 `git log` 子进程。
pub struct SharedCoreState {
    pub root: PathBuf,
    pub session: String,
    _session_lease: SessionLease,
    git: RwLock<(Option<Git>, Option<AppError>)>,
    revision: AtomicU32,
    histories: Mutex<HistoryState>,
    reset_plans: Mutex<ResetPlanState>,
    repo_index_locks: Mutex<HashMap<String, Arc<Mutex<()>>>>,
    repo_sync_locks: Mutex<HashMap<String, Arc<Mutex<()>>>>,
}

impl SharedCoreState {
    pub fn git_executable(&self) -> Option<PathBuf> {
        self.git
            .read()
            .unwrap_or_else(|e| e.into_inner())
            .0
            .as_ref()
            .map(|g| g.executable.clone())
    }

    pub(crate) fn repo_index_lock(&self, repo_id: &str) -> Arc<Mutex<()>> {
        let mut guard = self
            .repo_index_locks
            .lock()
            .unwrap_or_else(|e| e.into_inner());
        Arc::clone(
            guard
                .entry(repo_id.to_string())
                .or_insert_with(|| Arc::new(Mutex::new(()))),
        )
    }

    pub(crate) fn repo_sync_lock(&self, repo_id: &str) -> Arc<Mutex<()>> {
        let mut guard = self
            .repo_sync_locks
            .lock()
            .unwrap_or_else(|e| e.into_inner());
        Arc::clone(
            guard
                .entry(repo_id.to_string())
                .or_insert_with(|| Arc::new(Mutex::new(()))),
        )
    }
}

pub struct Service {
    pub store: Store,
    shared: Arc<SharedCoreState>,
}

struct HistoryCursor {
    repo: String,
    tips: Vec<String>,
    offset: usize,
    generation: u32,
    seq: u64,
}
pub fn string<'a>(v: &'a Value, key: &str) -> Result<&'a str> {
    v.get(key)
        .and_then(Value::as_str)
        .filter(|s| s.len() < 1024 * 1024)
        .ok_or_else(|| {
            invalid_i18n(
                "generic.missingOrInvalidParam",
                format!("缺少或无效参数 {key}"),
            )
            .with_params([("key", key)])
        })
}
pub fn strings(v: &Value, key: &str) -> Result<Vec<String>> {
    v.get(key)
        .and_then(Value::as_array)
        .filter(|a| a.len() <= 10000)
        .ok_or_else(|| invalid(key))?
        .iter()
        .map(|s| s.as_str().map(String::from).ok_or_else(|| invalid(key)))
        .collect()
}
pub fn number(v: &Value, key: &str) -> Result<u32> {
    v.get(key)
        .and_then(Value::as_u64)
        .and_then(|n| u32::try_from(n).ok())
        .ok_or_else(|| invalid(key))
}
pub fn optional_string<'a>(v: &'a Value, key: &str) -> Option<&'a str> {
    v.get(key).and_then(Value::as_str)
}
pub fn value<T: serde::Serialize>(v: T) -> Result<Value> {
    Ok(serde_json::to_value(v)?)
}

impl Service {
    pub fn open(root: &Path) -> Result<Self> {
        Self::open_with_mode(root, OpenMode::Desktop)
    }

    /// 按模式打开 Core 服务：
    /// 1. 先持有跨进程会话租约锁 `.locks/session-<id>.lock` 再碰数据库；
    /// 2. 串行建表/迁移后按模式执行定向僵尸会话回收（`Cli` 永不触碰 `owner_session IS NULL`）；
    /// 3. 仅 `Desktop` 模式在启动时触发 GC，`Cli` 模式跳过启动 GC 以保证低延迟。
    pub fn open_with_mode(root: &Path, mode: OpenMode) -> Result<Self> {
        if !root.is_absolute() {
            return Err(AppError::i18n(
                "INVALID_ARGUMENT",
                "storage.dataRootAbsolute",
                "应用数据目录必须是绝对路径",
            ));
        }
        fs::create_dir_all(root)?;
        let session = id();
        let session_lease = SessionLease::acquire(root, &session)?;
        let store = Store::open_schema(root)?;
        store.recover_stale_sessions(mode)?;
        let setting = store.setting("gitPath")?;
        let (git, git_error) = match Git::locate(setting.as_str()) {
            Ok(g) => (Some(g), None),
            Err(e) => (None, Some(e)),
        };
        let shared = Arc::new(SharedCoreState {
            root: root.to_path_buf(),
            session,
            _session_lease: session_lease,
            git: RwLock::new((git, git_error)),
            revision: AtomicU32::new(0),
            histories: Mutex::new(HistoryState {
                entries: HashMap::new(),
                seq: 0,
            }),
            reset_plans: Mutex::new(ResetPlanState {
                entries: HashMap::new(),
                seq: 0,
            }),
            repo_index_locks: Mutex::new(HashMap::new()),
            repo_sync_locks: Mutex::new(HashMap::new()),
        });
        let service = Self { store, shared };
        service.seed_rules()?;
        if service.store.setting("consistencyMode")?.is_null() {
            service
                .store
                .set_setting("consistencyMode", &json!("normal-verify"))?;
        }
        if mode == OpenMode::Desktop {
            // 启动时尽力回收一次；失败不阻塞打开工作区。
            let _ = service.store.gc(GC_RETENTION_DAYS, GC_GRACE_SECONDS);
        }
        Ok(service)
    }
    /// 基于已初始化的共享核心状态打开并发工作实例（独立 SQLite WAL 连接，共享 Git 配置、游标与按仓写锁）。
    pub fn from_shared(shared: Arc<SharedCoreState>) -> Result<Self> {
        let store = Store::open_worker(&shared.root)?;
        Ok(Self { store, shared })
    }
    pub fn shared(&self) -> Arc<SharedCoreState> {
        Arc::clone(&self.shared)
    }
    pub fn open_worker(&self) -> Result<Self> {
        Self::from_shared(self.shared())
    }
    pub fn session(&self) -> &str {
        &self.shared.session
    }
    pub(crate) fn with_repo_index_lock<T>(
        &self,
        repo_id: &str,
        f: impl FnOnce() -> Result<T>,
    ) -> Result<T> {
        let mem_lock = self.shared.repo_index_lock(repo_id);
        let _mem_guard = mem_lock.lock().unwrap_or_else(|e| e.into_inner());
        let _file_guard = NamedFileLock::lock_repo_index(&self.shared.root, repo_id)?;
        f()
    }
    pub(crate) fn repo_sync_lock(&self, repo_id: &str) -> Arc<Mutex<()>> {
        self.shared.repo_sync_lock(repo_id)
    }
    pub fn git(&self) -> Result<Git> {
        let guard = self.shared.git.read().unwrap_or_else(|e| e.into_inner());
        guard.0.clone().ok_or_else(|| {
            guard
                .1
                .clone()
                .unwrap_or_else(|| AppError::i18n("GIT_NOT_FOUND", "git.unavailable", "Git 不可用"))
        })
    }
    fn git_optional(&self) -> Option<Git> {
        self.shared
            .git
            .read()
            .unwrap_or_else(|e| e.into_inner())
            .0
            .clone()
    }
    fn git_snapshot(&self) -> (Option<Git>, Option<AppError>) {
        self.shared
            .git
            .read()
            .unwrap_or_else(|e| e.into_inner())
            .clone()
    }
    pub fn handle(&mut self, method: &str, p: Value) -> Result<Value> {
        if !p.is_object() {
            return Err(invalid_i18n("core.paramsMustBeObject", "params 必须是对象"));
        }
        match method {
            "core.hello" => {
                if p["protocolMajor"] != 1 {
                    return Err(AppError::i18n(
                        "PROTOCOL_MISMATCH",
                        "core.protocolMajorMismatch",
                        "Core 协议主版本不兼容",
                    ));
                }
                Ok(
                    json!({"protocolMajor":1,"protocolMinor":0,"coreSessionId":self.session(),"coreBuildId":env!("CARGO_PKG_VERSION"),"dbSchemaVersion":SCHEMA_VERSION,"platform":std::env::consts::OS,"supportedMethods":METHODS,"limits":{"maxFrameBytes":1048576,"maxResponseFrameBytes":33554432,"maxChunkBytes":196608,"maxPageSize":100}}),
                )
            }
            "app.capabilities" => {
                let (git, git_error) = self.git_snapshot();
                Ok(
                    json!({"git":git.as_ref().map(|g|json!({"path":display_path(&g.executable),"version":g.version})),"gitError":git_error,"platform":std::env::consts::OS,"version":env!("CARGO_PKG_VERSION")}),
                )
            }
            "settings.get" => self.store.setting(string(&p, "key")?),
            "settings.set" => {
                let key = string(&p, "key")?;
                if key == "gitPath" {
                    return Err(AppError::i18n(
                        "FORBIDDEN_IPC",
                        "settings.forbiddenKey",
                        "不允许直接读写该设置项",
                    ));
                }
                self.store.set_setting(key, &p["value"])?;
                Ok(Value::Null)
            }
            "git.configure" => {
                let custom = optional_string(&p, "path").filter(|s| !s.is_empty());
                self.store.set_setting("gitPath", &json!(custom))?;
                let next = match Git::locate(custom) {
                    Ok(g) => (Some(g), None),
                    Err(e) => (None, Some(e)),
                };
                *self.shared.git.write().unwrap_or_else(|e| e.into_inner()) = next;
                self.handle("app.capabilities", json!({}))
            }
            "workspace.open" => self.open_workspace(string(&p, "path")?),
            "workspace.list" => value(self.workspaces()?),
            "workspace.pin" => {
                let ws_id = string(&p, "workspaceId")?;
                let changed = self.store.db.execute(
                    "UPDATE workspaces SET origin='user', forgotten_at=NULL, updated_at=?1 WHERE id=?2",
                    params![now(), ws_id],
                )?;
                if changed != 1 {
                    return Err(AppError::i18n(
                        "NOT_FOUND",
                        "workspace.notFound",
                        "工作空间不存在",
                    ));
                }
                Ok(Value::Null)
            }
            "workspace.resolveForPath" => self.resolve_workspace_for_path(string(&p, "path")?),
            "workspace.forget" => {
                self.store.db.execute(
                    "UPDATE workspaces SET forgotten_at=?1 WHERE id=?2",
                    params![now(), string(&p, "workspaceId")?],
                )?;
                Ok(Value::Null)
            }
            "trust.add" => self.trust_add(&p),
            "trust.revoke" => self.trust_revoke(&p),
            "trust.list" => self.trust_list(),
            "trust.check" => self.trust_check(&p),
            "repository.discover" => self.discover(string(&p, "workspaceId")?),
            "repository.list" => value(self.repositories(string(&p, "workspaceId")?)?),
            "repository.tree" => self.repository_tree(&p),
            "files.list" => self.list_files(
                string(&p, "workspaceId")?,
                optional_string(&p, "pathKey"),
                p["showIgnored"] == true,
            ),
            "files.search" => self.search_files(
                string(&p, "workspaceId")?,
                string(&p, "query")?,
                p["showIgnored"] == true,
                p.get("limit").and_then(Value::as_u64).unwrap_or(150) as usize,
            ),
            "files.read" => {
                let ws = string(&p, "workspaceId")?;
                let root = self.workspace_root(ws)?;
                let path = self.store.path(ws, string(&p, "pathKey")?)?;
                // Ordinary Explorer is also usable when Git is missing.
                value(self.read_working(&root, &path)?)
            }
            "git.status" => {
                let repo = string(&p, "repoId")?;
                self.with_repo_index_lock(repo, || {
                    let rev = self
                        .shared
                        .revision
                        .fetch_add(1, Ordering::SeqCst)
                        .wrapping_add(1);
                    value(self.git()?.status(&self.store, repo, self.session(), rev)?)
                })
            }
            "git.diff" => {
                let group = string(&p, "group")?;
                if !["index", "worktree", "untracked"].contains(&group) {
                    return Err(invalid("group"));
                }
                value(self.git()?.file_diff(
                    &self.store,
                    string(&p, "repoId")?,
                    string(&p, "pathKey")?,
                    group,
                    optional_string(&p, "oldPathKey"),
                )?)
            }
            "git.stage" | "git.unstage" => self.stage_operation(&p, method == "git.unstage"),
            "git.history" => self.history(&p),
            "git.commitSamples" => self.commit_samples(&p),
            "git.commitFiles" => {
                value(self.commit_files(string(&p, "repoId")?, string(&p, "commitOid")?)?)
            }
            "git.commitDetail" => {
                value(self.commit_detail(string(&p, "repoId")?, string(&p, "commitOid")?)?)
            }
            "git.commitDiff" => {
                let repo = string(&p, "repoId")?;
                let oid = string(&p, "commitOid")?;
                let key = string(&p, "pathKey")?;
                let files = self.commit_files(repo, oid)?;
                let file = files
                    .into_iter()
                    .find(|f| f.path_key == key)
                    .ok_or_else(|| invalid_i18n("git.fileNotInCommit", "文件不属于所选提交"))?;
                let root = Git::paths(&self.store, repo)?.root;
                let mut sides = self
                    .git()?
                    .read_sides(
                        &root,
                        &[
                            (file.before.git_oid, file.before.mode),
                            (file.after.git_oid, file.after.mode),
                        ],
                    )?
                    .into_iter();
                value(Diff {
                    before: sides.next().unwrap_or_else(Content::absent),
                    after: sides.next().unwrap_or_else(Content::absent),
                    path: file.display_path,
                    old_path: file.old_display_path,
                })
            }
            "snapshot.captureBatch" => self.capture_batch(&p),
            "snapshot.get" => value(self.snapshot(string(&p, "snapshotId")?)?),
            "snapshot.diff" => {
                let snapshot = self.snapshot(string(&p, "snapshotId")?)?;
                let file = snapshot
                    .files
                    .iter()
                    .find(|f| Some(f.path_key.as_str()) == p["pathKey"].as_str())
                    .ok_or_else(|| {
                        invalid_i18n("snapshot.fileNotInSnapshot", "快照不包含该文件")
                    })?;
                value(Diff {
                    before: self.store.hydrate_diff(&file.before, DIFF_PREVIEW_BYTES)?,
                    after: self.store.hydrate_diff(&file.after, DIFF_PREVIEW_BYTES)?,
                    path: file.display_path.clone(),
                    old_path: file.old_display_path.clone(),
                })
            }
            "rules.get" => value(self.rule(
                optional_string(&p, "repoId"),
                optional_string(&p, "kind").unwrap_or("message"),
            )?),
            "rules.save" => self.save_rule(&p),
            "rules.reset" => {
                self.store.db.execute("DELETE FROM rule_bindings WHERE repo_id=?1 AND rule_kind=?2 AND version=?3",params![string(&p,"repoId")?,string(&p,"kind")?,number(&p,"expectedVersion")?])?.eq(&1).then_some(()).ok_or_else(||AppError::i18n("STATE_CHANGED","rules.updatedReload","规则已更新，请重新加载"))?;
                Ok(Value::Null)
            }
            "messages.getDraft" => value(self.draft(string(&p, "repoId")?)?),
            "messages.saveDraft" => self.save_draft(&p),
            "profiles.list"
            | "profiles.save"
            | "profiles.disable"
            | "profiles.secretRef"
            | "profiles.secretRefs"
            | "profiles.secretMap"
            | "profiles.credential" => self.profiles(method, &p),
            "reviews.create"
            | "reviews.finish"
            | "reviews.completeWithoutReport"
            | "reviews.fail"
            | "reviews.cancel"
            | "reviews.resume"
            | "reviews.inspect"
            | "reviews.listTasks"
            | "reviews.skip"
            | "reviews.updateProgress" => self.review_method(method, &p),
            "reports.list"
            | "reports.get"
            | "reports.delete"
            | "reports.deleteBatch"
            | "reports.readFile" => self.report_method(method, &p),
            "context.list"
            | "context.read"
            | "context.search"
            | "context.collectLockfiles"
            | "context.gitLog"
            | "context.gitBlame"
            | "context.gitShow" => self.context_method(method, &p),
            "storage.gc" => value(self.store.gc(GC_RETENTION_DAYS, GC_GRACE_SECONDS)?),
            "runs.create" | "runs.finish" | "runs.get" => self.run_method(method, &p),
            "commits.prepare" => self.prepare_commit(&p),
            "commits.execute" => self.execute_commit(&p),
            "git.fetch" | "git.pull" | "git.push" => self.sync_operation(method, &p),
            "git.prepareReset" => self.prepare_reset(&p),
            "git.reset" => self.reset_operation(&p),
            "operations.inspect" => value(self.operation(string(&p, "operationId")?)?),
            "operations.list" => self.list_operations(optional_string(&p, "repoId")),
            "operations.reconcile" => self.reconcile(&p),
            _ => Err(AppError::i18n(
                "UNSUPPORTED_CAPABILITY",
                "generic.unimplementedMethod",
                format!("未实现的业务方法：{method}"),
            )
            .with_params([("method", method)])),
        }
    }
    pub fn workspace_root(&self, ws: &str) -> Result<PathBuf> {
        let bytes: Vec<u8> = self
            .store
            .db
            .query_row(
                "SELECT root_path_bytes FROM workspaces WHERE id=?1",
                [ws],
                |r| r.get(0),
            )
            .optional()?
            .ok_or_else(|| AppError::i18n("NOT_FOUND", "workspace.notFound", "工作空间不存在"))?;
        Ok(PathBuf::from(os(&bytes)))
    }
    pub(super) fn workspace_display_name(&self, ws: &str) -> Result<String> {
        self.store
            .db
            .query_row(
                "SELECT display_name FROM workspaces WHERE id=?1",
                [ws],
                |r| r.get(0),
            )
            .optional()?
            .ok_or_else(|| AppError::i18n("NOT_FOUND", "workspace.notFound", "工作空间不存在"))
    }
    fn open_workspace(&self, path: &str) -> Result<Value> {
        let root = Path::new(path).canonicalize()?;
        if !root.is_dir() {
            return Err(invalid_i18n("workspace.selectDirectory", "请选择目录"));
        }
        let raw_path = raw(root.as_os_str());
        let identity = digest(&raw_path);
        let existing: Option<String> = self
            .store
            .db
            .query_row(
                "SELECT id FROM workspaces WHERE root_identity=?1",
                [&identity],
                |r| r.get(0),
            )
            .optional()?;
        let ws = existing.unwrap_or_else(id);
        let t = now();
        let name = root
            .file_name()
            .unwrap_or(root.as_os_str())
            .to_string_lossy();
        let ws: String = self.store.db.query_row("INSERT INTO workspaces (id,display_name,root_display_path,root_path_bytes,root_identity,origin,created_at,updated_at) VALUES (?1,?2,?3,?4,?5,'user',?6,?6) ON CONFLICT(root_identity) DO UPDATE SET display_name=excluded.display_name,root_display_path=excluded.root_display_path,forgotten_at=NULL,origin='user',availability='available',updated_at=excluded.updated_at RETURNING id",params![ws,name,display_path(&root),raw_path,identity,t],|r|r.get(0))?;
        let discovery = self.discover(&ws);
        Ok(json!({"workspaceId":ws,"discovery":discovery.as_ref().ok(),"error":discovery.err()}))
    }

    /// 按目录或仓库路径解析归属工作空间与仓库列表（供无头 CLI / Hook / MCP 使用，支持单仓、多仓父目录与无 Git 文件夹）：
    /// 1. 若路径位于 Git 仓库内：
    ///    - 优先匹配已包含该仓库（或在其两层发现深度内）的活跃用户工作空间（`origin='user' AND forgotten_at IS NULL`，按 `updated_at DESC` 取最新）；
    ///    - 其次复用已包含该仓库的活跃 `origin='cli'` 工作空间（避免多仓工作空间下再拆出碎片工作空间）；
    ///    - 否则以仓库根目录原子新建/恢复 `origin='cli'` 工作空间（绝不把已遗忘目录复活回主侧栏）。
    /// 2. 若路径不是 Git 仓库（多仓父目录或无 Git 普通文件夹）：
    ///    - 优先精确命中同根活跃工作空间并轻量同步其子仓库；
    ///    - 若自身不含子 `.git` 仓库且落在已有活跃用户工作空间内，归属到最深匹配的用户工作空间并返回相对 `subpath`；
    ///    - 否则以该目录原子新建/恢复 `origin='cli'` 工作空间并自动发现其中 0 / 1 / N 个 Git 仓库。
    fn resolve_workspace_for_path(&self, path: &str) -> Result<Value> {
        let raw_input = Path::new(path);
        let probe = if raw_input.is_file() {
            raw_input.parent().unwrap_or(raw_input)
        } else {
            raw_input
        };
        let canonical_probe = probe.canonicalize()?;
        if !canonical_probe.is_dir() {
            return Err(invalid_i18n("workspace.selectDirectory", "请选择目录"));
        }

        let git_identity = self.git_optional().and_then(|git| {
            git.identity(&canonical_probe)
                .ok()
                .map(|(paths, _)| (git, paths))
        });

        if let Some((git, paths)) = git_identity {
            let worktree_identity = digest(&raw(paths.root.as_os_str()));
            let common_dir_identity = digest(&raw(paths.common_dir.as_os_str()));

            // 1. 优先命中活跃用户工作空间（已登记或处于其两层自动发现范围内，按 updated_at DESC 取最新）。
            if let Some((ws_id, repo_id)) = self.find_active_workspace_for_git_repo(
                "user",
                &git,
                &paths.root,
                &worktree_identity,
            )? {
                return self.build_resolved_workspace_payload(
                    &ws_id,
                    "user",
                    false,
                    Some((repo_id, paths.root, worktree_identity, common_dir_identity)),
                    None,
                );
            }

            // 2. 若已存在包含该仓库的活跃 CLI 工作空间（如此前按多仓父目录创建），直接归并复用。
            if let Some((ws_id, repo_id)) = self.find_active_workspace_for_git_repo(
                "cli",
                &git,
                &paths.root,
                &worktree_identity,
            )? {
                return self.build_resolved_workspace_payload(
                    &ws_id,
                    "cli",
                    false,
                    Some((repo_id, paths.root, worktree_identity, common_dir_identity)),
                    None,
                );
            }

            // 3. 兜底以仓库根目录原子新建/恢复 `origin='cli'` 工作空间。
            let (ws_id, origin, created) = self.upsert_cli_workspace(&paths.root)?;
            let repo_id = self
                .register_repository(&ws_id, &git, &paths.root, &paths.root, 0)?
                .ok_or_else(|| {
                    AppError::i18n(
                        "NOT_A_REPOSITORY",
                        "git.notRepository",
                        "所选路径不是有效的 Git 仓库",
                    )
                })?;
            return self.build_resolved_workspace_payload(
                &ws_id,
                &origin,
                created,
                Some((repo_id, paths.root, worktree_identity, common_dir_identity)),
                None,
            );
        }

        // 非 Git 路径：可能是多仓父目录，或无 Git 普通文件夹。
        let root_raw = raw(canonical_probe.as_os_str());
        let root_identity = digest(&root_raw);

        // 1. 精确命中活跃工作空间根路径。
        let exact_active: Option<(String, String)> = self
            .store
            .db
            .query_row(
                "SELECT id, origin FROM workspaces WHERE root_identity=?1 AND forgotten_at IS NULL LIMIT 1",
                [&root_identity],
                |r| Ok((r.get(0)?, r.get(1)?)),
            )
            .optional()?;
        if let Some((ws_id, origin)) = exact_active {
            return self.build_resolved_workspace_payload(&ws_id, &origin, false, None, None);
        }

        // 2. 若自身不直接包含子 `.git` 仓库，检查是否属于某个活跃用户工作空间下的普通子目录。
        if !directory_has_child_git_repo(&canonical_probe) {
            let mut stmt = self.store.db.prepare(
                "SELECT id, root_path_bytes FROM workspaces \
                 WHERE origin='user' AND forgotten_at IS NULL \
                 ORDER BY updated_at DESC, id DESC",
            )?;
            let rows = stmt
                .query_map([], |r| {
                    Ok((r.get::<_, String>(0)?, r.get::<_, Vec<u8>>(1)?))
                })?
                .collect::<std::result::Result<Vec<_>, _>>()?;
            drop(stmt);

            let mut best: Option<(usize, String, String)> = None;
            for (ws_id, root_bytes) in rows {
                let Ok(ws_root) = PathBuf::from(os(&root_bytes)).canonicalize() else {
                    continue;
                };
                if canonical_probe == ws_root || !canonical_probe.starts_with(&ws_root) {
                    continue;
                }
                let Ok(rel) = canonical_probe.strip_prefix(&ws_root) else {
                    continue;
                };
                let subpath = rel
                    .to_string_lossy()
                    .replace('\\', "/")
                    .trim_matches('/')
                    .to_string();
                if subpath.is_empty() {
                    continue;
                }
                let depth = ws_root.components().count();
                if best
                    .as_ref()
                    .is_none_or(|(best_depth, _, _)| depth > *best_depth)
                {
                    best = Some((depth, ws_id, subpath));
                }
            }
            if let Some((_, ws_id, subpath)) = best {
                return self.build_resolved_workspace_payload(
                    &ws_id,
                    "user",
                    false,
                    None,
                    Some(subpath),
                );
            }
        }

        // 3. 原子新建/恢复以该目录为根的 `origin='cli'` 工作空间（支持 0 仓文件夹与多仓父目录）。
        let (ws_id, origin, created) = self.upsert_cli_workspace(&canonical_probe)?;
        self.build_resolved_workspace_payload(&ws_id, &origin, created, None, None)
    }

    fn find_active_workspace_for_git_repo(
        &self,
        origin_filter: &str,
        git: &Git,
        repo_root: &Path,
        worktree_identity: &str,
    ) -> Result<Option<(String, String)>> {
        let mut stmt = self.store.db.prepare(
            "SELECT w.id, w.root_path_bytes, \
                    (SELECT r.id FROM repositories r \
                     JOIN workspace_repositories wr ON wr.repo_id = r.id \
                     WHERE wr.workspace_id = w.id AND r.worktree_identity = ?1 \
                     LIMIT 1) AS matched_repo_id \
             FROM workspaces w \
             WHERE w.origin = ?2 AND w.forgotten_at IS NULL \
             ORDER BY w.updated_at DESC, w.id DESC",
        )?;
        let rows = stmt
            .query_map(params![worktree_identity, origin_filter], |r| {
                Ok((
                    r.get::<_, String>(0)?,
                    r.get::<_, Vec<u8>>(1)?,
                    r.get::<_, Option<String>>(2)?,
                ))
            })?
            .collect::<std::result::Result<Vec<_>, _>>()?;
        drop(stmt);

        for (ws_id, root_bytes, matched_repo_id) in rows {
            if let Some(repo_id) = matched_repo_id {
                return Ok(Some((ws_id, repo_id)));
            }
            let Ok(ws_root) = PathBuf::from(os(&root_bytes)).canonicalize() else {
                continue;
            };
            if repo_root.starts_with(&ws_root) && within_default_scan_depth(&ws_root, repo_root) {
                let next_order: usize = self
                    .store
                    .db
                    .query_row(
                        "SELECT COALESCE(MAX(sort_order) + 1, 0) FROM workspace_repositories WHERE workspace_id=?1",
                        [&ws_id],
                        |r| r.get::<_, i64>(0),
                    )
                    .unwrap_or(0)
                    .max(0) as usize;
                if let Ok(Some(repo_id)) =
                    self.register_repository(&ws_id, git, &ws_root, repo_root, next_order)
                {
                    return Ok(Some((ws_id, repo_id)));
                }
            }
        }
        Ok(None)
    }

    fn upsert_cli_workspace(&self, root: &Path) -> Result<(String, String, bool)> {
        let root_raw = raw(root.as_os_str());
        let root_identity = digest(&root_raw);
        let t = now();
        let name = root
            .file_name()
            .unwrap_or(root.as_os_str())
            .to_string_lossy()
            .into_owned();
        let new_ws = id();
        // 使用单条原子 UPSERT，避免多进程（Hook + MCP / 并发 CLI）同时首次解析同一目录时撞 UNIQUE(root_identity)。
        let (ws_id, origin): (String, String) = self.store.db.query_row(
            "INSERT INTO workspaces (id,display_name,root_display_path,root_path_bytes,root_identity,origin,created_at,updated_at) \
             VALUES (?1,?2,?3,?4,?5,'cli',?6,?6) \
             ON CONFLICT(root_identity) DO UPDATE SET \
               display_name=excluded.display_name, \
               root_display_path=excluded.root_display_path, \
               origin=CASE WHEN workspaces.forgotten_at IS NOT NULL THEN 'cli' ELSE workspaces.origin END, \
               forgotten_at=NULL, \
               availability='available', \
               updated_at=excluded.updated_at \
             RETURNING id, origin",
            params![&new_ws, &name, display_path(root), &root_raw, &root_identity, &t],
            |r| Ok((r.get(0)?, r.get(1)?)),
        )?;
        let created = ws_id == new_ws;
        Ok((ws_id, origin, created))
    }

    fn build_resolved_workspace_payload(
        &self,
        ws_id: &str,
        origin: &str,
        created: bool,
        focused_repo: Option<(String, PathBuf, String, String)>,
        subpath: Option<String>,
    ) -> Result<Value> {
        let ws_root = self.workspace_root(ws_id)?;
        let ws_name = self.workspace_display_name(ws_id)?;
        let repos = self.repositories(ws_id)?;
        let kind = if focused_repo.is_some() {
            "repository"
        } else if subpath.is_some() || repos.is_empty() {
            "folder"
        } else if repos.len() > 1 {
            "multi-repo"
        } else {
            "workspace"
        };
        let repos_json: Vec<Value> = repos
            .iter()
            .map(|r| {
                json!({
                    "id": r.id,
                    "displayName": r.display_name,
                    "rootDisplayPath": r.root_display_path,
                    "commonDirIdentity": r.common_directory_identity,
                })
            })
            .collect();
        let (repo_id, repo_root, worktree_identity, common_dir_identity) = match focused_repo {
            Some((rid, rroot, wt, cd)) => (
                json!(rid),
                json!(display_path(&rroot)),
                json!(wt),
                json!(cd),
            ),
            None => (Value::Null, Value::Null, Value::Null, Value::Null),
        };
        Ok(json!({
            "workspaceId": ws_id,
            "workspaceRoot": display_path(&ws_root),
            "workspaceName": ws_name,
            "origin": origin,
            "created": created,
            "kind": kind,
            "repoId": repo_id,
            "repoRoot": repo_root,
            "worktreeIdentity": worktree_identity,
            "commonDirIdentity": common_dir_identity,
            "subpath": subpath,
            "repositories": repos_json,
        }))
    }

    fn trust_add(&self, p: &Value) -> Result<Value> {
        let identity = string(p, "commonDirIdentity")?;
        let display = string(p, "displayPath")?;
        let source = optional_string(p, "source").unwrap_or("cli-trust");
        if !["cli-trust", "project-integrate", "desktop"].contains(&source) {
            return Err(invalid("source"));
        }
        let t = now();
        self.store.db.execute(
            "INSERT INTO trusted_repositories (common_dir_identity, display_path, source, created_at) \
             VALUES (?1, ?2, ?3, ?4) \
             ON CONFLICT(common_dir_identity) DO UPDATE SET display_path=excluded.display_path, source=excluded.source",
            params![identity, display, source, t],
        )?;
        Ok(json!({
            "commonDirIdentity": identity,
            "displayPath": display,
            "source": source,
            "createdAt": t,
        }))
    }

    fn trust_revoke(&self, p: &Value) -> Result<Value> {
        let identity = string(p, "commonDirIdentity")?;
        let deleted = self.store.db.execute(
            "DELETE FROM trusted_repositories WHERE common_dir_identity=?1",
            [identity],
        )?;
        Ok(json!({ "revoked": deleted > 0 }))
    }

    fn trust_list(&self) -> Result<Value> {
        let mut stmt = self.store.db.prepare(
            "SELECT common_dir_identity, display_path, source, created_at FROM trusted_repositories ORDER BY created_at DESC",
        )?;
        let rows = stmt
            .query_map([], |r| {
                Ok(json!({
                    "commonDirIdentity": r.get::<_, String>(0)?,
                    "displayPath": strip_windows_verbatim(&r.get::<_, String>(1)?),
                    "source": r.get::<_, String>(2)?,
                    "createdAt": r.get::<_, String>(3)?,
                }))
            })?
            .collect::<std::result::Result<Vec<_>, _>>()?;
        Ok(Value::Array(rows))
    }

    fn trust_check(&self, p: &Value) -> Result<Value> {
        let identity = string(p, "commonDirIdentity")?;
        let row: Option<(String, String, String)> = self
            .store
            .db
            .query_row(
                "SELECT display_path, source, created_at FROM trusted_repositories WHERE common_dir_identity=?1",
                [identity],
                |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?)),
            )
            .optional()?;
        match row {
            Some((display, source, created_at)) => Ok(json!({
                "trusted": true,
                "entry": {
                    "commonDirIdentity": identity,
                    "displayPath": strip_windows_verbatim(&display),
                    "source": source,
                    "createdAt": created_at,
                }
            })),
            None => Ok(json!({ "trusted": false, "entry": Value::Null })),
        }
    }
    fn register_repository(
        &self,
        ws: &str,
        git: &Git,
        ws_root: &Path,
        dir: &Path,
        sort_order: usize,
    ) -> Result<Option<String>> {
        let (paths, format) = git.identity(dir)?;
        if !paths.root.starts_with(ws_root) || !within_default_scan_depth(ws_root, &paths.root) {
            return Ok(None);
        }
        let identity = digest(&raw(paths.root.as_os_str()));
        let existing: Option<String> = self
            .store
            .db
            .query_row(
                "SELECT id FROM repositories WHERE worktree_identity=?1",
                [&identity],
                |r| r.get(0),
            )
            .optional()?;
        let repo = existing.unwrap_or_else(id);
        let mut unsupported = Vec::new();
        if git
            .optional(&paths.root, &["config", "--bool", "core.sparseCheckout"])
            .as_deref()
            == Some("true")
        {
            unsupported.push("sparse-checkout");
        }
        if paths.root.join(".gitmodules").exists() {
            unsupported.push("submodule");
        }
        let t = now();
        let repo: String = self.store.db.query_row(
            "INSERT INTO repositories VALUES (?1,?2,?3,?4,?5,?6,?7,?8,?9,?10,?11,?11) ON CONFLICT(worktree_identity) DO UPDATE SET display_name=excluded.display_name,root_display_path=excluded.root_display_path,git_dir_bytes=excluded.git_dir_bytes,common_dir_identity=excluded.common_dir_identity,common_dir_bytes=excluded.common_dir_bytes,capabilities_json=excluded.capabilities_json,updated_at=excluded.updated_at RETURNING id",
            params![
                repo,
                paths.root.file_name().unwrap_or_default().to_string_lossy(),
                display_path(&paths.root),
                raw(paths.root.as_os_str()),
                identity,
                raw(paths.git_dir.as_os_str()),
                digest(&raw(paths.common_dir.as_os_str())),
                raw(paths.common_dir.as_os_str()),
                format,
                json!({"unsupportedFeatures":unsupported}).to_string(),
                t
            ],
            |r| r.get(0),
        )?;
        let sort_order = i64::try_from(sort_order)
            .map_err(|e| AppError::new("INVALID_ARGUMENT", e.to_string()))?;
        self.store.db.execute(
            "INSERT INTO workspace_repositories VALUES (?1,?2,?3) ON CONFLICT(workspace_id,repo_id) DO UPDATE SET sort_order=excluded.sort_order",
            params![ws, repo, sort_order],
        )?;
        Ok(Some(repo))
    }
    fn prune_missing_repositories(&self, ws: &str) -> Result<usize> {
        let Some(ws_dir) = self
            .workspace_root(ws)
            .ok()
            .and_then(|p| p.canonicalize().ok())
            .filter(|p| p.is_dir())
        else {
            // 工作空间根目录当前不可达（如外接盘或网络盘未挂载），禁止误判为仓库已删而清空绑定。
            return Ok(0);
        };
        let mut stmt = self.store.db.prepare(
            "SELECT r.id, r.root_path_bytes, r.git_dir_bytes \
             FROM repositories r \
             JOIN workspace_repositories w ON w.repo_id = r.id \
             WHERE w.workspace_id = ?1",
        )?;
        let rows = stmt
            .query_map([ws], |r| {
                Ok((
                    r.get::<_, String>(0)?,
                    r.get::<_, Vec<u8>>(1)?,
                    r.get::<_, Vec<u8>>(2)?,
                ))
            })?
            .collect::<std::result::Result<Vec<_>, _>>()?;
        drop(stmt);
        let mut removed = 0usize;
        for (repo_id, root_bytes, git_dir_bytes) in rows {
            let root = PathBuf::from(os(&root_bytes));
            let git_dir = PathBuf::from(os(&git_dir_bytes));
            let out_of_depth = !within_default_scan_depth(&ws_dir, &root);
            if repository_is_missing_on_disk(&root, &git_dir) || out_of_depth {
                removed += self.store.db.execute(
                    "DELETE FROM workspace_repositories WHERE workspace_id = ?1 AND repo_id = ?2",
                    params![ws, repo_id],
                )?;
            }
        }
        Ok(removed)
    }
    /// 与磁盘上两层目录（工作空间根 + 直接子目录）轻量同步仓库列表：
    /// 1. 仅当工作空间根目录可达时，移除已删除（或已删 `.git` / 超出默认两层深度）的仓库绑定；
    /// 2. 仅对磁盘上新出现的 `.git` 目录调用 Git 身份校验并登记，已有仓库零 Git 子进程开销。
    fn sync_workspace_repositories(&self, ws: &str) -> Result<()> {
        let Some(ws_dir) = self
            .workspace_root(ws)?
            .canonicalize()
            .ok()
            .filter(|p| p.is_dir())
        else {
            // 工作空间根目录当前不可达（如外接盘或网络盘未挂载），保留已有仓库绑定。
            return Ok(());
        };
        let mut stmt = self.store.db.prepare(
            "SELECT r.id, r.root_path_bytes, r.git_dir_bytes, w.sort_order \
             FROM repositories r \
             JOIN workspace_repositories w ON w.repo_id = r.id \
             WHERE w.workspace_id = ?1 \
             ORDER BY w.sort_order, r.display_name",
        )?;
        let rows = stmt
            .query_map([ws], |r| {
                Ok((
                    r.get::<_, String>(0)?,
                    r.get::<_, Vec<u8>>(1)?,
                    r.get::<_, Vec<u8>>(2)?,
                    r.get::<_, i64>(3)?,
                ))
            })?
            .collect::<std::result::Result<Vec<_>, _>>()?;
        drop(stmt);

        let mut known_roots = std::collections::HashSet::new();
        let mut next_order = 0usize;
        for (repo_id, root_bytes, git_dir_bytes, sort_order) in rows {
            let root = PathBuf::from(os(&root_bytes));
            let git_dir = PathBuf::from(os(&git_dir_bytes));
            let out_of_depth = !within_default_scan_depth(&ws_dir, &root);
            if repository_is_missing_on_disk(&root, &git_dir) || out_of_depth {
                self.store.db.execute(
                    "DELETE FROM workspace_repositories WHERE workspace_id = ?1 AND repo_id = ?2",
                    params![ws, repo_id],
                )?;
                continue;
            }
            known_roots.insert(root_bytes);
            if let Ok(order) = usize::try_from(sort_order) {
                next_order = next_order.max(order.saturating_add(1));
            }
        }

        let Some(git) = self.git_optional() else {
            return Ok(());
        };
        let mut candidates = Vec::new();
        if ws_dir.join(".git").exists() {
            candidates.push(ws_dir.clone());
        }
        if let Ok(entries) = fs::read_dir(&ws_dir) {
            let mut children = Vec::new();
            for entry in entries.flatten() {
                let Ok(ty) = entry.file_type() else {
                    continue;
                };
                if !ty.is_dir() || ty.is_symlink() || should_skip_scan_dir(&entry.file_name()) {
                    continue;
                }
                let child = entry.path();
                if child.join(".git").exists() {
                    children.push(child);
                }
            }
            children.sort();
            candidates.extend(children);
        }
        for candidate in candidates {
            let Ok(canon) = candidate.canonicalize() else {
                continue;
            };
            let raw_bytes = raw(canon.as_os_str());
            if known_roots.contains(&raw_bytes) {
                continue;
            }
            if let Ok(Some(_)) = self.register_repository(ws, &git, &ws_dir, &canon, next_order) {
                known_roots.insert(raw_bytes);
                next_order += 1;
            }
        }
        Ok(())
    }
    fn workspaces(&self) -> Result<Vec<Workspace>> {
        let mut stmt=self.store.db.prepare("SELECT id,display_name,root_display_path,created_at,forgotten_at,origin FROM workspaces ORDER BY updated_at DESC")?;
        let rows = stmt
            .query_map([], |r| {
                Ok((
                    r.get::<_, String>(0)?,
                    r.get::<_, String>(1)?,
                    r.get::<_, String>(2)?,
                    r.get::<_, String>(3)?,
                    r.get::<_, Option<String>>(4)?,
                    r.get::<_, String>(5)?,
                ))
            })?
            .collect::<std::result::Result<Vec<_>, _>>()?;
        drop(stmt);
        let mut all = Vec::new();
        for (id, name, path, created, forgotten, origin) in rows {
            if forgotten.is_none() {
                self.prune_missing_repositories(&id)?;
            }
            let mut ids=self.store.db.prepare("SELECT repo_id FROM workspace_repositories WHERE workspace_id=?1 ORDER BY sort_order,repo_id")?;
            all.push(Workspace {
                id: id.clone(),
                display_name: name,
                availability: if self.workspace_root(&id)?.exists() {
                    "available"
                } else {
                    "missing"
                }
                .into(),
                root_display_path: strip_windows_verbatim(&path),
                repository_ids: ids
                    .query_map([&id], |r| r.get(0))?
                    .collect::<std::result::Result<_, _>>()?,
                created_at: created,
                forgotten: forgotten.is_some(),
                origin,
            });
        }
        Ok(all)
    }
    pub fn repositories(&self, ws: &str) -> Result<Vec<Repository>> {
        self.sync_workspace_repositories(ws)?;
        let mut stmt=self.store.db.prepare("SELECT r.id,r.display_name,r.root_display_path,r.common_dir_identity,r.object_format,r.capabilities_json FROM repositories r JOIN workspace_repositories w ON w.repo_id=r.id WHERE w.workspace_id=?1 ORDER BY w.sort_order,r.display_name")?;
        let rows = stmt.query_map([ws], |r| {
            Ok(Repository {
                id: r.get(0)?,
                display_name: r.get(1)?,
                root_display_path: strip_windows_verbatim(&r.get::<_, String>(2)?),
                common_directory_identity: r.get(3)?,
                object_format: r.get(4)?,
                unsupported_features: serde_json::from_str::<Value>(&r.get::<_, String>(5)?)
                    .ok()
                    .and_then(|v| serde_json::from_value(v["unsupportedFeatures"].clone()).ok())
                    .unwrap_or_default(),
            })
        })?;
        Ok(rows.collect::<std::result::Result<_, _>>()?)
    }
    fn discover(&self, ws: &str) -> Result<Value> {
        let git = self.git()?;
        let root = self.workspace_root(ws)?.canonicalize()?;
        let mut queue = VecDeque::from([(root.clone(), 0usize)]);
        let mut count = 0;
        let start = Instant::now();
        let mut limitations = Vec::new();
        let mut found = Vec::new();
        while let Some((dir, depth)) = queue.pop_front() {
            count += 1;
            if count > 10000 || start.elapsed() > Duration::from_secs(8) {
                limitations.push("扫描达到工程限制，可重新扫描或打开更小目录".to_string());
                break;
            }
            if dir == root || dir.join(".git").exists() {
                match self.register_repository(ws, &git, &root, &dir, found.len()) {
                    Ok(Some(repo)) => {
                        if !found.contains(&repo) {
                            found.push(repo);
                        }
                    }
                    Ok(None) => limitations
                        .push("当前目录位于外部仓库内部；请打开仓库根目录，未扩大访问范围".into()),
                    Err(e) if dir.join(".git").exists() => limitations.push(e.message),
                    Err(_) => {}
                }
            }
            if depth >= DEFAULT_SCAN_MAX_DEPTH {
                continue;
            }
            let entries = match fs::read_dir(&dir) {
                Ok(e) => e,
                Err(_) => {
                    limitations.push(format!("无法读取目录：{}", display_path(&dir)));
                    continue;
                }
            };
            let mut children = Vec::new();
            for entry in entries.flatten() {
                let ty = match entry.file_type() {
                    Ok(ty) => ty,
                    Err(_) => {
                        limitations
                            .push(format!("无法读取目录条目：{}", display_path(&entry.path())));
                        continue;
                    }
                };
                if !ty.is_dir() || ty.is_symlink() || should_skip_scan_dir(&entry.file_name()) {
                    continue;
                }
                children.push(entry.path());
            }
            children.sort();
            for child in children {
                queue.push_back((child, depth + 1));
            }
        }
        // 同步清理已不在当前工作空间两层范围内的仓库绑定（保留 repositories 主表以维系历史报告与快照）。
        if limitations.is_empty() {
            let found_set: std::collections::HashSet<&str> =
                found.iter().map(String::as_str).collect();
            let mut stmt = self
                .store
                .db
                .prepare("SELECT repo_id FROM workspace_repositories WHERE workspace_id=?1")?;
            let existing_ids = stmt
                .query_map([ws], |r| r.get::<_, String>(0))?
                .collect::<std::result::Result<Vec<_>, _>>()?;
            drop(stmt);
            for old_id in existing_ids {
                if !found_set.contains(old_id.as_str()) {
                    self.store.db.execute(
                        "DELETE FROM workspace_repositories WHERE workspace_id=?1 AND repo_id=?2",
                        params![ws, old_id],
                    )?;
                }
            }
        } else {
            self.prune_missing_repositories(ws)?;
        }
        Ok(
            json!({"repositoryIds":found,"complete":limitations.is_empty(),"limitations":limitations,"directoriesScanned":count}),
        )
    }
    fn annotate_git_ignored(
        &self,
        root: &Path,
        repo_roots: &[PathBuf],
        raw_rels: &[Vec<u8>],
    ) -> Vec<bool> {
        let mut flags = vec![false; raw_rels.len()];
        if raw_rels.is_empty() {
            return flags;
        }
        let git_opt = self.git_optional();
        let mut groups = std::collections::HashMap::<PathBuf, Vec<(usize, Vec<u8>)>>::new();
        for (index, raw_rel) in raw_rels.iter().enumerate() {
            let rel_path = PathBuf::from(os(raw_rel));
            let path = root.join(&rel_path);
            let matched_repo = if git_opt.is_some() {
                repo_roots
                    .iter()
                    .filter(|repo_root| path.starts_with(repo_root))
                    .max_by_key(|repo_root| repo_root.as_os_str().len())
            } else {
                None
            };
            if let Some(repo_root) = matched_repo {
                let Ok(relative) = path.strip_prefix(repo_root) else {
                    continue;
                };
                if relative.as_os_str().is_empty() {
                    continue;
                }
                groups
                    .entry(repo_root.clone())
                    .or_default()
                    .push((index, raw(relative.as_os_str())));
            } else if path_has_heavy_cache_dir(&path, &rel_path) {
                // 无 Git 或位于仓库外的目录：将重型依赖/构建缓存目录标注为 ignored，
                // 与无 Git 代码审查遍历和 files.search 保持一致，避免误将 node_modules 加入审查范围。
                flags[index] = true;
            }
        }
        let Some(git) = git_opt else {
            return flags;
        };
        for (repo, paths) in groups {
            let mut input = Vec::new();
            for (_, path) in &paths {
                input.extend_from_slice(path);
                input.push(0);
            }
            // 按仓库容错降级：单个仓库 git check-ignore 失败时仅该仓保持 false，
            // 不影响其他正常仓库的标注，也不阻断文件浏览器列目录。
            let Ok(out) = git.run(
                &repo,
                &["check-ignore", "--stdin", "-z"],
                Some(&input),
                false,
            ) else {
                continue;
            };
            if !out.success && !out.stderr.trim().is_empty() {
                continue;
            }
            let ignored: std::collections::HashSet<_> = out
                .stdout
                .split(|byte| *byte == 0)
                .filter(|path| !path.is_empty())
                .collect();
            for (index, path) in paths {
                flags[index] = ignored.contains(path.as_slice());
            }
        }
        flags
    }
    fn list_files(&self, ws: &str, key: Option<&str>, show_ignored: bool) -> Result<Value> {
        let root = self.workspace_root(ws)?;
        let dir = if let Some(key) = key {
            let path = checked_path(&root, &self.store.path(ws, key)?)?;
            if fs::symlink_metadata(&path)?.file_type().is_symlink() {
                return Err(AppError::i18n(
                    "FORBIDDEN_PATH",
                    "workspace.symlinkDirForbidden",
                    "不遍历链接目录",
                ));
            }
            path
        } else {
            root.clone()
        };
        let repos = self.repositories(ws)?;
        let repo_roots: Vec<PathBuf> = repos
            .iter()
            .filter_map(|repo| Git::paths(&self.store, &repo.id).ok().map(|p| p.root))
            .collect();
        let mut pending: Vec<(Vec<u8>, String, String, bool, bool)> = Vec::new();
        let capability = cap_std::fs::Dir::open_ambient_dir(&root, cap_std::ambient_authority())?;
        let relative_directory = dir.strip_prefix(&root).unwrap_or(Path::new("."));
        let relative_directory = if relative_directory.as_os_str().is_empty() {
            Path::new(".")
        } else {
            relative_directory
        };
        for entry in capability.read_dir(relative_directory)? {
            let entry = entry?;
            if is_vcs_metadata_dir(&entry.file_name()) {
                continue;
            }
            if pending.len() >= 10000 {
                return Err(AppError::i18n(
                    "CONTENT_LIMIT",
                    "workspace.tooManyDirEntries",
                    "目录条目过多，请缩小范围",
                ));
            }
            let path = dir.join(entry.file_name());
            let relative = path
                .strip_prefix(&root)
                .map_err(|_| invalid_i18n("workspace.pathOutOfBounds", "路径越界"))?;
            let ty = entry.file_type()?;
            pending.push((
                raw(relative.as_os_str()),
                entry.file_name().to_string_lossy().into(),
                relative.to_string_lossy().into(),
                ty.is_dir(),
                ty.is_symlink(),
            ));
        }
        // 单事务批量生成 path_tokens，并在内存中复用原始相对路径，避免逐项刷盘与二次 DB 往返。
        let raw_refs: Vec<&[u8]> = pending
            .iter()
            .map(|(raw_rel, ..)| raw_rel.as_slice())
            .collect();
        let keys = self.store.tokens(ws, &raw_refs)?;
        let raw_owned: Vec<Vec<u8>> = pending
            .iter()
            .map(|(raw_rel, ..)| raw_rel.clone())
            .collect();
        let ignored_flags = self.annotate_git_ignored(&root, &repo_roots, &raw_owned);
        let mut result: Vec<FileNode> = pending
            .iter()
            .zip(keys)
            .zip(ignored_flags)
            .map(
                |(((_, name, display_path, directory, symlink), path_key), ignored)| FileNode {
                    path_key,
                    name: name.clone(),
                    display_path: display_path.clone(),
                    directory: *directory,
                    symlink: *symlink,
                    ignored,
                },
            )
            .collect();
        result.retain(|node| show_ignored || !node.ignored);
        result.sort_by(|a, b| {
            b.directory
                .cmp(&a.directory)
                .then_with(|| a.name.to_lowercase().cmp(&b.name.to_lowercase()))
        });
        value(result)
    }
    fn search_files(
        &self,
        ws: &str,
        query: &str,
        show_ignored: bool,
        limit: usize,
    ) -> Result<Value> {
        let needle = query.trim().replace('\\', "/").to_lowercase();
        if needle.is_empty() {
            return Ok(json!({ "items": [], "truncated": false }));
        }
        let max_results = limit.clamp(1, 200);
        let candidate_cap = max_results * 4;
        const MAX_SEARCH_DIRS: usize = 2_000;
        const MAX_SEARCH_ENTRIES: usize = 25_000;
        // 有界近似时间预算：避免大目录或慢磁盘长期占用 worker。
        const SEARCH_TIMEOUT: Duration = Duration::from_millis(1500);

        let root = self.workspace_root(ws)?;
        let repos = self.repositories(ws)?;
        let repo_roots: Vec<PathBuf> = repos
            .iter()
            .filter_map(|repo| Git::paths(&self.store, &repo.id).ok().map(|p| p.root))
            .collect();
        let git_opt = self.git_optional();
        // 只要 Git 可用，所有已登记仓库均由快路径（含失败保护）负责，非仓库 BFS 绝不下钻这些子树，
        // 既避免 show_ignored=true 重复遍历大仓库挤占非仓库预算，也防止快路径失败时裸扫泄漏被忽略文件。
        let skip_bfs_repo_roots: std::collections::HashSet<PathBuf> = if git_opt.is_some() {
            repo_roots.iter().cloned().collect()
        } else {
            std::collections::HashSet::new()
        };

        let started = Instant::now();
        let mut scanned_entries = 0usize;
        let mut truncated = false;
        let mut fast_matches: Vec<(Vec<u8>, String, String, bool, bool, bool)> = Vec::new();
        let mut non_repo_matches: Vec<(Vec<u8>, String, String, bool, bool, bool)> = Vec::new();
        let mut ignored_matches: Vec<(Vec<u8>, String, String, bool, bool, bool)> = Vec::new();
        let mut seen_rel_paths: std::collections::HashSet<Vec<u8>> =
            std::collections::HashSet::new();
        let mut covered_repo_order: Vec<(PathBuf, PathBuf)> = Vec::new();

        let join_native_bytes = |repo_prefix: &Path, sub: &[u8]| -> PathBuf {
            let mut p = if repo_prefix.as_os_str().is_empty() {
                PathBuf::new()
            } else {
                repo_prefix.to_path_buf()
            };
            for seg in sub.split(|b| *b == b'/') {
                if !seg.is_empty() {
                    p.push(os(seg));
                }
            }
            p
        };

        // 1. 无论 show_ignored 是否开启，均先对工作空间内 Git 仓库走单次 `git ls-files` 快路径：
        //    源码永不被忽略目录预算挤掉，且按原始字节分段构造 PathBuf，保持非 UTF-8 文件名与 files.list 的 path_key 一致。
        if let Some(git) = git_opt.as_ref() {
            for repo_root in &repo_roots {
                if fast_matches.len() >= candidate_cap
                    || scanned_entries >= MAX_SEARCH_ENTRIES
                    || started.elapsed() > SEARCH_TIMEOUT
                {
                    truncated = true;
                    break;
                }
                let Ok(repo_prefix) = repo_root.strip_prefix(&root) else {
                    continue;
                };
                let Ok(listed_bytes) = git.bytes(
                    repo_root,
                    &[
                        "ls-files",
                        "--cached",
                        "--others",
                        "--exclude-standard",
                        "-z",
                    ],
                ) else {
                    truncated = true;
                    continue;
                };
                let Ok(deleted_bytes) = git.bytes(repo_root, &["ls-files", "--deleted", "-z"])
                else {
                    truncated = true;
                    continue;
                };
                covered_repo_order.push((repo_root.clone(), repo_prefix.to_path_buf()));
                let deleted: std::collections::HashSet<&[u8]> = deleted_bytes
                    .split(|b| *b == 0)
                    .filter(|b| !b.is_empty())
                    .collect();
                let mut seen_repo_dirs: std::collections::HashSet<Vec<u8>> =
                    std::collections::HashSet::new();
                for rel_bytes in listed_bytes
                    .split(|b| *b == 0)
                    .filter(|b| !b.is_empty() && !deleted.contains(b))
                {
                    scanned_entries += 1;
                    if scanned_entries > MAX_SEARCH_ENTRIES {
                        truncated = true;
                        break;
                    }
                    // 反向派生仓库内所有含可审文件的父目录，使其同样可被搜索命中。
                    let mut end = rel_bytes.len();
                    while let Some(slash) = rel_bytes[..end].iter().rposition(|&b| b == b'/') {
                        let dir_bytes = &rel_bytes[..slash];
                        if !dir_bytes.is_empty() && seen_repo_dirs.insert(dir_bytes.to_vec()) {
                            let ws_dir = join_native_bytes(repo_prefix, dir_bytes);
                            let raw_dir = raw(ws_dir.as_os_str());
                            if seen_rel_paths.insert(raw_dir.clone()) {
                                let display_dir = ws_dir.to_string_lossy().into_owned();
                                if display_dir
                                    .replace('\\', "/")
                                    .to_lowercase()
                                    .contains(&needle)
                                {
                                    let name_bytes = dir_bytes
                                        .rsplit(|b| *b == b'/')
                                        .next()
                                        .unwrap_or(dir_bytes);
                                    let name = String::from_utf8_lossy(name_bytes).into_owned();
                                    fast_matches.push((
                                        raw_dir,
                                        name,
                                        display_dir,
                                        true,
                                        false,
                                        false,
                                    ));
                                    if fast_matches.len() >= candidate_cap {
                                        truncated = true;
                                        break;
                                    }
                                }
                            }
                        }
                        end = slash;
                    }
                    if fast_matches.len() >= candidate_cap {
                        break;
                    }
                    let ws_file = join_native_bytes(repo_prefix, rel_bytes);
                    let raw_file = raw(ws_file.as_os_str());
                    if seen_rel_paths.insert(raw_file.clone()) {
                        let display_file = ws_file.to_string_lossy().into_owned();
                        if display_file
                            .replace('\\', "/")
                            .to_lowercase()
                            .contains(&needle)
                        {
                            let name_bytes =
                                rel_bytes.rsplit(|b| *b == b'/').next().unwrap_or(rel_bytes);
                            let name = String::from_utf8_lossy(name_bytes).into_owned();
                            fast_matches.push((raw_file, name, display_file, false, false, false));
                            if fast_matches.len() >= candidate_cap {
                                truncated = true;
                                break;
                            }
                        }
                    }
                }
            }
        }

        // 2. 非仓库区域 BFS：扫描非 Git 目录与多仓库外层目录，不下钻任何已登记仓库子树。
        //    先于阶段 3 执行，保证 show_ignored=true 时非仓库目录永不被仓库忽略项抢占预算。
        let need_non_repo_bfs = !skip_bfs_repo_roots.contains(&root);
        if need_non_repo_bfs {
            if started.elapsed() > SEARCH_TIMEOUT {
                truncated = true;
            } else {
                let capability =
                    cap_std::fs::Dir::open_ambient_dir(&root, cap_std::ambient_authority())?;
                let mut queue: VecDeque<PathBuf> = VecDeque::from([PathBuf::new()]);
                let mut visited_dirs = 0usize;
                let mut bfs_scanned = 0usize;

                while let Some(rel_dir) = queue.pop_front() {
                    if visited_dirs >= MAX_SEARCH_DIRS
                        || bfs_scanned >= MAX_SEARCH_ENTRIES
                        || (visited_dirs > 0 && started.elapsed() > SEARCH_TIMEOUT)
                    {
                        truncated = true;
                        break;
                    }
                    visited_dirs += 1;
                    let read_target = if rel_dir.as_os_str().is_empty() {
                        Path::new(".")
                    } else {
                        rel_dir.as_path()
                    };
                    let entries = match capability.read_dir(read_target) {
                        Ok(iter) => iter,
                        Err(_) => {
                            truncated = true;
                            continue;
                        }
                    };
                    let mut subdirs: Vec<PathBuf> = Vec::new();
                    for entry_res in entries {
                        let Ok(entry) = entry_res else {
                            truncated = true;
                            continue;
                        };
                        let file_name = entry.file_name();
                        if is_vcs_metadata_dir(&file_name) {
                            continue;
                        }
                        bfs_scanned += 1;
                        if bfs_scanned > MAX_SEARCH_ENTRIES {
                            truncated = true;
                            break;
                        }
                        let Ok(ty) = entry.file_type() else {
                            truncated = true;
                            continue;
                        };
                        let directory = ty.is_dir();
                        let symlink = ty.is_symlink();
                        let rel_path = if rel_dir.as_os_str().is_empty() {
                            PathBuf::from(&file_name)
                        } else {
                            rel_dir.join(&file_name)
                        };
                        let full_path = root.join(&rel_path);
                        let is_repo_dir = directory && skip_bfs_repo_roots.contains(&full_path);
                        let is_heavy_cache =
                            directory && !is_repo_dir && is_heavy_ignored_cache_dir(&file_name);
                        let skip_scan_dir = directory
                            && !is_repo_dir
                            && (should_skip_scan_dir(&file_name) || is_heavy_cache);

                        if !show_ignored && skip_scan_dir {
                            continue;
                        }

                        let raw_rel = raw(rel_path.as_os_str());
                        if seen_rel_paths.insert(raw_rel.clone()) {
                            let display_path = rel_path.to_string_lossy().into_owned();
                            if display_path
                                .replace('\\', "/")
                                .to_lowercase()
                                .contains(&needle)
                            {
                                let name = file_name.to_string_lossy().into_owned();
                                non_repo_matches.push((
                                    raw_rel,
                                    name,
                                    display_path,
                                    directory,
                                    symlink,
                                    is_heavy_cache,
                                ));
                                if non_repo_matches.len() >= candidate_cap {
                                    truncated = true;
                                    break;
                                }
                            }
                        }

                        if directory && !symlink && !is_repo_dir {
                            if is_heavy_cache {
                                // 保留重目录本身可被命中，但不深入展开数万级第三方依赖/构建缓存。
                                truncated = true;
                            } else {
                                subdirs.push(rel_path);
                            }
                        }
                    }
                    if non_repo_matches.len() >= candidate_cap || bfs_scanned > MAX_SEARCH_ENTRIES {
                        break;
                    }
                    subdirs.sort();
                    for sub in subdirs {
                        queue.push_back(sub);
                    }
                }
            }
        }

        // 3. show_ignored=true 时补充已覆盖仓库的被忽略项：
        //    通过 `git ls-files --others --ignored --exclude-standard --directory -z` 精确获取被忽略文件与顶层被忽略目录，
        //    仅对普通被忽略目录（非 node_modules/target 等重型缓存）执行有界 BFS，零重复扫描仓库已跟踪子树。
        if show_ignored
            && let Some(git) = git_opt.as_ref()
            && !covered_repo_order.is_empty()
        {
            let mut ignored_scanned = 0usize;
            let mut ignored_bfs_dirs: Vec<PathBuf> = Vec::new();
            for (repo_root, repo_prefix) in &covered_repo_order {
                if ignored_matches.len() >= candidate_cap
                    || ignored_scanned >= MAX_SEARCH_ENTRIES
                    || started.elapsed() > SEARCH_TIMEOUT
                {
                    truncated = true;
                    break;
                }
                let Ok(ignored_bytes) = git.bytes(
                    repo_root,
                    &[
                        "ls-files",
                        "--others",
                        "--ignored",
                        "--exclude-standard",
                        "--directory",
                        "-z",
                    ],
                ) else {
                    truncated = true;
                    continue;
                };
                let mut seen_repo_dirs: std::collections::HashSet<Vec<u8>> =
                    std::collections::HashSet::new();
                for entry_bytes in ignored_bytes.split(|b| *b == 0).filter(|b| !b.is_empty()) {
                    ignored_scanned += 1;
                    if ignored_scanned > MAX_SEARCH_ENTRIES {
                        truncated = true;
                        break;
                    }
                    let is_dir_entry = entry_bytes.ends_with(b"/");
                    let trimmed_bytes = entry_bytes.strip_suffix(b"/").unwrap_or(entry_bytes);
                    if trimmed_bytes.is_empty() {
                        continue;
                    }
                    // 反向派生未被整体忽略的祖先目录（例如 logs/a.log -> logs）。
                    let mut end = trimmed_bytes.len();
                    while let Some(slash) = trimmed_bytes[..end].iter().rposition(|&b| b == b'/') {
                        let dir_bytes = &trimmed_bytes[..slash];
                        if !dir_bytes.is_empty() && seen_repo_dirs.insert(dir_bytes.to_vec()) {
                            let ws_dir = join_native_bytes(repo_prefix, dir_bytes);
                            let raw_dir = raw(ws_dir.as_os_str());
                            if seen_rel_paths.insert(raw_dir.clone()) {
                                let display_dir = ws_dir.to_string_lossy().into_owned();
                                if display_dir
                                    .replace('\\', "/")
                                    .to_lowercase()
                                    .contains(&needle)
                                {
                                    let name_bytes = dir_bytes
                                        .rsplit(|b| *b == b'/')
                                        .next()
                                        .unwrap_or(dir_bytes);
                                    let name = String::from_utf8_lossy(name_bytes).into_owned();
                                    ignored_matches.push((
                                        raw_dir,
                                        name,
                                        display_dir,
                                        true,
                                        false,
                                        false,
                                    ));
                                    if ignored_matches.len() >= candidate_cap {
                                        truncated = true;
                                        break;
                                    }
                                }
                            }
                        }
                        end = slash;
                    }
                    if ignored_matches.len() >= candidate_cap {
                        break;
                    }

                    let ws_path = join_native_bytes(repo_prefix, trimmed_bytes);
                    let full_path = root.join(&ws_path);
                    // 已被独立登记的嵌套仓库由它自己的快路径负责，不作为外层被忽略目录展开或强标 ignored。
                    if is_dir_entry && skip_bfs_repo_roots.contains(&full_path) {
                        continue;
                    }
                    let raw_path = raw(ws_path.as_os_str());
                    let name_bytes = trimmed_bytes
                        .rsplit(|b| *b == b'/')
                        .next()
                        .unwrap_or(trimmed_bytes);
                    if seen_rel_paths.insert(raw_path.clone()) {
                        let display_path = ws_path.to_string_lossy().into_owned();
                        if display_path
                            .replace('\\', "/")
                            .to_lowercase()
                            .contains(&needle)
                        {
                            let name = String::from_utf8_lossy(name_bytes).into_owned();
                            ignored_matches.push((
                                raw_path,
                                name,
                                display_path,
                                is_dir_entry,
                                false,
                                true,
                            ));
                            if ignored_matches.len() >= candidate_cap {
                                truncated = true;
                                break;
                            }
                        }
                    }

                    if is_dir_entry {
                        if is_heavy_ignored_cache_dir(&os(name_bytes)) {
                            truncated = true;
                        } else {
                            match fs::symlink_metadata(&full_path) {
                                Ok(meta)
                                    if meta.file_type().is_dir()
                                        && !meta.file_type().is_symlink() =>
                                {
                                    ignored_bfs_dirs.push(ws_path);
                                }
                                Ok(_) => {}
                                Err(_) => {
                                    truncated = true;
                                }
                            }
                        }
                    }
                }
            }

            if !ignored_bfs_dirs.is_empty() {
                if ignored_matches.len() >= candidate_cap
                    || ignored_scanned >= MAX_SEARCH_ENTRIES
                    || started.elapsed() > SEARCH_TIMEOUT
                {
                    truncated = true;
                } else {
                    ignored_bfs_dirs.sort();
                    let capability =
                        cap_std::fs::Dir::open_ambient_dir(&root, cap_std::ambient_authority())?;
                    let mut queue: VecDeque<PathBuf> = ignored_bfs_dirs.into_iter().collect();
                    let mut visited_dirs = 0usize;

                    while let Some(rel_dir) = queue.pop_front() {
                        if visited_dirs >= MAX_SEARCH_DIRS
                            || ignored_scanned >= MAX_SEARCH_ENTRIES
                            || (visited_dirs > 0 && started.elapsed() > SEARCH_TIMEOUT)
                        {
                            truncated = true;
                            break;
                        }
                        visited_dirs += 1;
                        let entries = match capability.read_dir(rel_dir.as_path()) {
                            Ok(iter) => iter,
                            Err(_) => {
                                truncated = true;
                                continue;
                            }
                        };
                        let mut subdirs: Vec<PathBuf> = Vec::new();
                        for entry_res in entries {
                            let Ok(entry) = entry_res else {
                                truncated = true;
                                continue;
                            };
                            let file_name = entry.file_name();
                            if is_vcs_metadata_dir(&file_name) {
                                continue;
                            }
                            ignored_scanned += 1;
                            if ignored_scanned > MAX_SEARCH_ENTRIES {
                                truncated = true;
                                break;
                            }
                            let Ok(ty) = entry.file_type() else {
                                truncated = true;
                                continue;
                            };
                            let directory = ty.is_dir();
                            let symlink = ty.is_symlink();
                            let rel_path = rel_dir.join(&file_name);
                            let full_path = root.join(&rel_path);
                            if directory && skip_bfs_repo_roots.contains(&full_path) {
                                continue;
                            }
                            let raw_rel = raw(rel_path.as_os_str());
                            if seen_rel_paths.insert(raw_rel.clone()) {
                                let display_path = rel_path.to_string_lossy().into_owned();
                                if display_path
                                    .replace('\\', "/")
                                    .to_lowercase()
                                    .contains(&needle)
                                {
                                    let name = file_name.to_string_lossy().into_owned();
                                    ignored_matches.push((
                                        raw_rel,
                                        name,
                                        display_path,
                                        directory,
                                        symlink,
                                        true,
                                    ));
                                    if ignored_matches.len() >= candidate_cap {
                                        truncated = true;
                                        break;
                                    }
                                }
                            }
                            if directory && !symlink {
                                if is_heavy_ignored_cache_dir(&file_name) {
                                    truncated = true;
                                } else {
                                    subdirs.push(rel_path);
                                }
                            }
                        }
                        if ignored_matches.len() >= candidate_cap
                            || ignored_scanned > MAX_SEARCH_ENTRIES
                        {
                            break;
                        }
                        subdirs.sort();
                        for sub in subdirs {
                            queue.push_back(sub);
                        }
                    }
                }
            }
        }

        // `git ls-files --ignored --directory` 会把“本身未忽略但仅含被忽略文件”的目录（如仅含 *.log 的 logs/）
        // 也折叠输出，因此对最终进入 ignored_matches 的少量候选执行单次批量 check-ignore，确保 ignored 标记与 files.list 完全一致。
        if !ignored_matches.is_empty() {
            let raw_owned: Vec<Vec<u8>> = ignored_matches
                .iter()
                .map(|(raw_rel, ..)| raw_rel.clone())
                .collect();
            let ignored_flags = self.annotate_git_ignored(&root, &repo_roots, &raw_owned);
            for (item, ignored) in ignored_matches.iter_mut().zip(ignored_flags) {
                item.5 = ignored;
            }
        }

        let mut matches = fast_matches;
        matches.extend(non_repo_matches);
        matches.extend(ignored_matches);

        matches.sort_by(|a, b| {
            let rank = |name: &str, display_path: &str| -> u8 {
                let lower_name = name.to_lowercase();
                if lower_name == needle {
                    0
                } else if lower_name.starts_with(&needle) {
                    1
                } else if lower_name.contains(&needle) {
                    2
                } else if display_path
                    .replace('\\', "/")
                    .to_lowercase()
                    .contains(&needle)
                {
                    3
                } else {
                    4
                }
            };
            let ra = rank(&a.1, &a.2);
            let rb = rank(&b.1, &b.2);
            let da = a.2.matches(['/', '\\']).count();
            let db = b.2.matches(['/', '\\']).count();
            ra.cmp(&rb)
                .then_with(|| a.5.cmp(&b.5))
                .then_with(|| da.cmp(&db))
                .then_with(|| b.3.cmp(&a.3))
                .then_with(|| a.2.to_lowercase().cmp(&b.2.to_lowercase()))
        });
        if matches.len() > max_results {
            matches.truncate(max_results);
            truncated = true;
        }
        // 为快路径命中的结果补充符号链接标记（仅对最终 <=200 条命中做轻量 metadata 核验）。
        for item in &mut matches {
            if !item.4
                && let Ok(meta) = fs::symlink_metadata(root.join(os(&item.0)))
            {
                item.4 = meta.file_type().is_symlink();
            }
        }
        let raw_refs: Vec<&[u8]> = matches
            .iter()
            .map(|(raw_rel, ..)| raw_rel.as_slice())
            .collect();
        let keys = self.store.tokens(ws, &raw_refs)?;
        let items: Vec<FileNode> = matches
            .into_iter()
            .zip(keys)
            .map(
                |((_, name, display_path, directory, symlink, ignored), path_key)| FileNode {
                    path_key,
                    name,
                    display_path,
                    directory,
                    symlink,
                    ignored,
                },
            )
            .collect();
        Ok(json!({ "items": items, "truncated": truncated }))
    }
    fn read_working(&self, root: &Path, path: &[u8]) -> Result<Content> {
        // working_file 只读本地文件、不执行任何命令，Git 缺失时同样可用。
        Git::working_file(root, path)
    }
    fn history(&mut self, p: &Value) -> Result<Value> {
        let repo = string(p, "repoId")?.to_string();
        let root = Git::paths(&self.store, &repo)?.root;
        let generation = number(p, "generation")?;
        let (query, tips, offset) = if let Some(cursor) = optional_string(p, "cursor") {
            let entry = {
                let mut guard = self
                    .shared
                    .histories
                    .lock()
                    .unwrap_or_else(|e| e.into_inner());
                guard.entries.remove(cursor)
            }
            .ok_or_else(|| {
                AppError::i18n(
                    "STATE_CHANGED",
                    "git.historyCursorExpired",
                    "历史游标已失效，请刷新",
                )
            })?;
            if entry.repo != repo || entry.generation != generation {
                return Err(invalid_i18n(
                    "git.historyCursorMismatch",
                    "历史游标不属于此查询",
                ));
            }
            (id(), entry.tips, entry.offset)
        } else {
            let tips = if p["scope"] == "all" {
                let refs = self.git()?.text(
                    &root,
                    &[
                        "for-each-ref",
                        "--format=%(objectname)",
                        "refs/heads",
                        "refs/remotes",
                        "refs/tags",
                    ],
                )?;
                let mut tips: Vec<String> = refs.lines().map(String::from).collect();
                if let Some(head) = self.git()?.head(&root) {
                    tips.push(head);
                }
                tips.sort();
                tips.dedup();
                tips
            } else {
                self.git()?.head(&root).into_iter().collect()
            };
            (id(), tips, 0)
        };
        if tips.is_empty() {
            return value(HistoryPage {
                commits: vec![],
                next_cursor: None,
                generation,
            });
        }
        let args = vec![
            "log".to_string(),
            "--topo-order".into(),
            "--decorate=full".into(),
            "-z".into(),
            "--format=%H%x00%P%x00%an%x00%aI%x00%D%x00%s".into(),
            "--max-count=101".into(),
            format!("--skip={offset}"),
            "--stdin".into(),
            "--".into(),
        ];
        // 全部分支时 ref 数可达成百上千，逐条拼进 argv 会撞上 Windows 32K 命令行上限；
        // 与 `git rev-list --stdin` 一样从标准输入传入。
        let input = format!("{}\n", tips.join("\n"));
        let out = self
            .git()?
            .run(&root, &args, Some(input.as_bytes()), false)?;
        if !out.success {
            return Err(git_error(&out.stderr));
        }
        let bytes = out.stdout;
        let fields: Vec<_> = bytes.split(|b| *b == 0).collect();
        let mut commits = Vec::new();
        for group in fields.chunks(6) {
            if group.len() < 6 || group[0].is_empty() {
                continue;
            }
            let text = |i| String::from_utf8_lossy(group[i]).into_owned();
            commits.push(HistoryCommit {
                oid: text(0),
                parents: text(1).split_whitespace().map(String::from).collect(),
                author: text(2),
                time: text(3),
                refs: text(4),
                subject: text(5),
            });
        }
        let next = if commits.len() > 100 {
            commits.truncate(100);
            let mut guard = self
                .shared
                .histories
                .lock()
                .unwrap_or_else(|e| e.into_inner());
            while guard.entries.len() >= 128 {
                if let Some(oldest_key) = guard
                    .entries
                    .iter()
                    .min_by_key(|(_, entry)| entry.seq)
                    .map(|(k, _)| k.clone())
                {
                    guard.entries.remove(&oldest_key);
                } else {
                    break;
                }
            }
            guard.seq = guard.seq.wrapping_add(1);
            let seq = guard.seq;
            guard.entries.insert(
                query.clone(),
                HistoryCursor {
                    repo,
                    tips,
                    offset: offset + 100,
                    generation,
                    seq,
                },
            );
            Some(query)
        } else {
            None
        };
        value(HistoryPage {
            commits,
            next_cursor: next,
            generation,
        })
    }
    fn commit_files(&self, repo: &str, oid: &str) -> Result<Vec<SnapshotFile>> {
        valid_oid(oid)?;
        let git = self.git()?;
        let root = Git::paths(&self.store, repo)?.root;
        let parent = match git.optional(&root, &["rev-parse", "--verify", &format!("{oid}^1")]) {
            Some(p) => p,
            None => git.empty_tree(&root)?,
        };
        git.changes(&root, &parent, oid)?
            .into_iter()
            .map(|f| {
                Ok(SnapshotFile {
                    path_key: self.store.token(repo, &f.path)?,
                    display_path: String::from_utf8_lossy(&f.path).into(),
                    old_path_key: f
                        .old_path
                        .as_ref()
                        .map(|p| self.store.token(repo, p))
                        .transpose()?,
                    old_display_path: f
                        .old_path
                        .as_ref()
                        .map(|p| String::from_utf8_lossy(p).into()),
                    change: f.change,
                    before: object_metadata(&f.before_oid, &f.before_mode),
                    after: object_metadata(&f.after_oid, &f.after_mode),
                })
            })
            .collect()
    }
    fn commit_detail(&self, repo: &str, oid: &str) -> Result<CommitDetail> {
        valid_oid(oid)?;
        let git = self.git()?;
        let root = Git::paths(&self.store, repo)?.root;
        let (meta_bytes, stat_bytes) = std::thread::scope(|s| {
            let meta = s.spawn(|| {
                git.bytes(
                    &root,
                    &[
                        "log",
                        "-1",
                        "--decorate=full",
                        "-z",
                        "--format=%H%x00%an%x00%ae%x00%aI%x00%P%x00%D%x00%s%x00%B",
                        oid,
                    ],
                )
            });
            let stat = s.spawn(|| git.bytes(&root, &["show", "--stat", "--format=", oid]));
            let meta_out = meta.join().map_err(|_| {
                AppError::i18n(
                    "INTERNAL_ERROR",
                    "git.readerThreadError",
                    "Git 读取线程异常",
                )
            })??;
            let stat_out = stat.join().map_err(|_| {
                AppError::i18n(
                    "INTERNAL_ERROR",
                    "git.readerThreadError",
                    "Git 读取线程异常",
                )
            })??;
            Ok::<_, AppError>((meta_out, stat_out))
        })?;
        let fields: Vec<_> = meta_bytes.split(|b| *b == 0).collect();
        if fields.len() < 8 || fields[0].is_empty() {
            return Err(AppError::i18n(
                "GIT_PARSE_ERROR",
                "git.commitDetailParseFailed",
                "无法解析提交详情",
            ));
        }
        let field = |i: usize| String::from_utf8_lossy(fields[i]).into_owned();
        let truncate_chars =
            |text: &str, max_chars: usize| -> String { text.chars().take(max_chars).collect() };
        let message = truncate_chars(field(7).trim(), 8000);
        let stat = truncate_chars(String::from_utf8_lossy(&stat_bytes).trim(), 12000);
        Ok(CommitDetail {
            oid: field(0),
            author: field(1),
            email: field(2),
            time: field(3),
            parents: field(4).split_whitespace().map(String::from).collect(),
            refs: field(5),
            subject: field(6),
            message,
            stat,
        })
    }
    /// 采集最近若干条非合并提交的完整提交消息与改动文件路径，仅供主进程执行规则归纳。
    fn commit_samples(&self, p: &Value) -> Result<Value> {
        let repo = string(p, "repoId")?;
        let limit = p
            .get("limit")
            .and_then(Value::as_u64)
            .unwrap_or(20)
            .clamp(1, 100) as usize;
        let repo_name: String = self
            .store
            .db
            .query_row(
                "SELECT display_name FROM repositories WHERE id=?1",
                [repo],
                |r| r.get(0),
            )
            .optional()?
            .ok_or_else(|| {
                AppError::i18n(
                    "REPOSITORY_UNAVAILABLE",
                    "git.repoNotRegistered",
                    "仓库未登记",
                )
            })?;
        let git = self.git()?;
        let paths = git.validate_identity(&self.store, repo)?;
        let Some(head) = git.head(&paths.root) else {
            return Ok(json!({ "repoName": repo_name, "samples": [] }));
        };
        let max_count = format!("--max-count={limit}");
        let (msg_bytes, files_bytes) = std::thread::scope(|s| {
            let msg = s.spawn(|| {
                git.bytes(
                    &paths.root,
                    &[
                        "log",
                        "--no-merges",
                        &max_count,
                        "-z",
                        "--format=%H%x00%s%x00%B",
                        &head,
                        "--",
                    ],
                )
            });
            let files = s.spawn(|| {
                git.bytes(
                    &paths.root,
                    &[
                        "log",
                        "--no-merges",
                        &max_count,
                        "-z",
                        "--name-only",
                        "--format=%x1e%H",
                        &head,
                        "--",
                    ],
                )
            });
            let msg_out = msg.join().map_err(|_| {
                AppError::i18n(
                    "INTERNAL_ERROR",
                    "git.readerThreadError",
                    "Git 读取线程异常",
                )
            })??;
            let files_out = files.join().map_err(|_| {
                AppError::i18n(
                    "INTERNAL_ERROR",
                    "git.readerThreadError",
                    "Git 读取线程异常",
                )
            })??;
            Ok::<_, AppError>((msg_out, files_out))
        })?;

        let raw_fields: Vec<_> = msg_bytes.split(|b| *b == 0).collect();
        let mut entries: Vec<(String, String, String)> = Vec::new();
        let mut known_oids = std::collections::HashSet::new();
        for group in raw_fields.chunks(3) {
            if group.len() < 3 || group[0].is_empty() {
                continue;
            }
            let oid = String::from_utf8_lossy(group[0]).into_owned();
            let subject = String::from_utf8_lossy(group[1]).trim().to_string();
            let message: String = String::from_utf8_lossy(group[2])
                .trim()
                .chars()
                .take(2000)
                .collect();
            known_oids.insert(oid.clone());
            entries.push((oid, subject, message));
        }

        let mut files_by_oid: HashMap<String, (Vec<String>, usize)> = HashMap::new();
        let mut current_oid: Option<String> = None;
        let mut expect_first_file = false;
        for token in files_bytes.split(|b| *b == 0) {
            if token.is_empty() {
                continue;
            }
            if let Some(rest) = token.strip_prefix(&[0x1e])
                && let Ok(oid) = std::str::from_utf8(rest)
                && known_oids.contains(oid)
            {
                current_oid = Some(oid.to_string());
                expect_first_file = true;
                continue;
            }
            if let Some(oid) = current_oid.as_deref() {
                let raw_path = if expect_first_file {
                    expect_first_file = false;
                    token.strip_prefix(b"\n").unwrap_or(token)
                } else {
                    token
                };
                if raw_path.is_empty() {
                    continue;
                }
                let entry = files_by_oid.entry(oid.to_string()).or_default();
                entry.1 += 1;
                if entry.0.len() < 30 {
                    entry.0.push(String::from_utf8_lossy(raw_path).into_owned());
                }
            }
        }

        let samples: Vec<Value> = entries
            .into_iter()
            .map(|(oid, subject, message)| {
                let (files, file_count) = files_by_oid.remove(&oid).unwrap_or_default();
                json!({
                    "oid": oid,
                    "subject": subject,
                    "message": message,
                    "files": files,
                    "fileCount": file_count,
                })
            })
            .collect();
        Ok(json!({ "repoName": repo_name, "samples": samples }))
    }
}

/// 默认仓库扫描最大深度：1 表示仅扫描工作空间根目录（第 1 层）与直接子目录（第 2 层），
/// 对齐 VS Code (`git.repositoryScanMaxDepth = 1`) 与 dsh-git-panel，
/// 避免将深层嵌套的上游克隆或子目录测试仓库混入工作台。
const DEFAULT_SCAN_MAX_DEPTH: usize = 1;
const SKIP_SCAN_DIRS: &[&str] = &[
    "node_modules",
    "dist",
    "build",
    "out",
    "target",
    "coverage",
    "vendor",
    "venv",
    "__pycache__",
    "bin",
    "obj",
];

/// 始终跳过的版本控制元数据目录（文件浏览、搜索与无 Git 审查均不进入）。
/// 使用 ASCII 大小写不敏感匹配，防止在 Windows/macOS 大小写不敏感文件系统上通过 `.GIT` 等变体绕过。
pub(super) fn is_vcs_metadata_dir(name: &std::ffi::OsStr) -> bool {
    name.to_str().is_some_and(|s| {
        s.eq_ignore_ascii_case(".git")
            || s.eq_ignore_ascii_case(".hg")
            || s.eq_ignore_ascii_case(".svn")
    })
}

/// show_ignored=true 时仍不深入下钻、且无 Git 目录下默认忽略的超大第三方依赖/编译缓存目录。
const HEAVY_IGNORED_CACHE_DIRS: &[&str] = &[
    "node_modules",
    "target",
    "venv",
    ".venv",
    "__pycache__",
    ".pytest_cache",
    ".mypy_cache",
    ".ruff_cache",
    ".gradle",
    ".next",
    ".nuxt",
    ".turbo",
    ".cache",
    "Pods",
];

pub(super) fn is_heavy_ignored_cache_dir(name: &std::ffi::OsStr) -> bool {
    let text = name.to_string_lossy();
    HEAVY_IGNORED_CACHE_DIRS
        .iter()
        .any(|dir| text.eq_ignore_ascii_case(dir))
}

fn path_has_heavy_cache_dir(full_path: &Path, rel_path: &Path) -> bool {
    let comps: Vec<&std::ffi::OsStr> = rel_path
        .components()
        .filter_map(|comp| match comp {
            std::path::Component::Normal(seg) => Some(seg),
            _ => None,
        })
        .collect();
    if comps.is_empty() {
        return false;
    }
    // 任意祖先段命中重型缓存目录名直接判定忽略；末段仅当自身为目录时判定忽略，避免误伤同名普通文件。
    if comps[..comps.len() - 1]
        .iter()
        .any(|seg| is_heavy_ignored_cache_dir(seg))
    {
        return true;
    }
    let last = comps[comps.len() - 1];
    is_heavy_ignored_cache_dir(last)
        && fs::symlink_metadata(full_path).is_ok_and(|meta| meta.is_dir())
}

pub fn should_skip_scan_dir(name: &std::ffi::OsStr) -> bool {
    let text = name.to_string_lossy();
    text.starts_with('.')
        || SKIP_SCAN_DIRS
            .iter()
            .any(|dir| text.eq_ignore_ascii_case(dir))
}

/// 判断已规范化的仓库根目录是否落在工作空间根目录的两层范围内（根本身或非跳过直接子目录）。
fn within_default_scan_depth(ws_root: &Path, repo_root: &Path) -> bool {
    if repo_root == ws_root {
        return true;
    }
    repo_root.parent() == Some(ws_root)
        && repo_root
            .file_name()
            .is_some_and(|name| !should_skip_scan_dir(name))
}

/// 快速判断目录的直接子目录中是否存在 `.git` 仓库（用于识别多仓父工作空间，避免误并入上层目录）。
fn directory_has_child_git_repo(dir: &Path) -> bool {
    let Ok(entries) = fs::read_dir(dir) else {
        return false;
    };
    for entry in entries.flatten() {
        let Ok(ty) = entry.file_type() else {
            continue;
        };
        if !ty.is_dir() || ty.is_symlink() || should_skip_scan_dir(&entry.file_name()) {
            continue;
        }
        if entry.path().join(".git").exists() {
            return true;
        }
    }
    false
}

/// 仅当路径明确不存在或类型失效时返回 true；权限拒绝或临时 I/O 错误返回 false，避免误删。
fn path_is_missing(path: &Path) -> bool {
    matches!(
        fs::metadata(path),
        Err(e) if matches!(
            e.kind(),
            std::io::ErrorKind::NotFound | std::io::ErrorKind::NotADirectory
        )
    )
}

/// 判断已登记仓库在磁盘上是否已被删除或不再是有效 Git 仓库目录。
fn repository_is_missing_on_disk(root: &Path, git_dir: &Path) -> bool {
    match fs::metadata(root) {
        Ok(meta) if !meta.is_dir() => return true,
        Ok(_) => {}
        Err(e)
            if matches!(
                e.kind(),
                std::io::ErrorKind::NotFound | std::io::ErrorKind::NotADirectory
            ) =>
        {
            return true;
        }
        Err(_) => return false,
    }
    match fs::metadata(git_dir) {
        Ok(meta) if !meta.is_dir() => return true,
        Ok(_) => {}
        Err(e)
            if matches!(
                e.kind(),
                std::io::ErrorKind::NotFound | std::io::ErrorKind::NotADirectory
            ) =>
        {
            return true;
        }
        Err(_) => return false,
    }
    path_is_missing(&root.join(".git"))
}

fn object_metadata(oid: &str, mode: &str) -> Content {
    if mode == "000000" {
        return Content::absent();
    }
    Content {
        kind: if mode == "160000" {
            "gitlink"
        } else {
            "unloaded"
        }
        .into(),
        git_oid: Some(oid.into()),
        mode: mode.into(),
        ..Content::absent()
    }
}

pub const METHODS: &[&str] = &[
    "core.hello",
    "app.capabilities",
    "settings.get",
    "settings.set",
    "git.configure",
    "workspace.open",
    "workspace.list",
    "workspace.pin",
    "workspace.resolveForPath",
    "workspace.forget",
    "trust.add",
    "trust.revoke",
    "trust.list",
    "trust.check",
    "repository.discover",
    "repository.list",
    "repository.tree",
    "files.list",
    "files.search",
    "files.read",
    "git.status",
    "git.diff",
    "git.stage",
    "git.unstage",
    "git.history",
    "git.commitSamples",
    "git.commitFiles",
    "git.commitDetail",
    "git.commitDiff",
    "snapshot.captureBatch",
    "snapshot.get",
    "snapshot.diff",
    "rules.get",
    "rules.save",
    "rules.reset",
    "messages.getDraft",
    "messages.saveDraft",
    "profiles.secretRef",
    "profiles.secretRefs",
    "profiles.secretMap",
    "profiles.credential",
    "profiles.list",
    "profiles.save",
    "profiles.disable",
    "reviews.create",
    "reviews.finish",
    "reviews.completeWithoutReport",
    "reviews.fail",
    "reviews.cancel",
    "reviews.resume",
    "reviews.inspect",
    "reviews.listTasks",
    "reviews.skip",
    "reviews.updateProgress",
    "reports.list",
    "reports.get",
    "reports.delete",
    "reports.deleteBatch",
    "reports.readFile",
    "context.list",
    "context.read",
    "context.search",
    "context.collectLockfiles",
    "context.gitLog",
    "context.gitBlame",
    "context.gitShow",
    "storage.gc",
    "runs.create",
    "runs.finish",
    "runs.get",
    "commits.prepare",
    "commits.execute",
    "git.fetch",
    "git.pull",
    "git.push",
    "git.prepareReset",
    "git.reset",
    "operations.inspect",
    "operations.list",
    "operations.reconcile",
];
