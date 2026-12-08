use crate::{
    error::{AppError, Result},
    model::Content,
    util::*,
};
use rusqlite::{Connection, OptionalExtension, Transaction, TransactionBehavior, params};
use serde::{Serialize, de::DeserializeOwned};
use serde_json::{Value, json};
use std::{
    fs,
    io::Write,
    path::{Path, PathBuf},
    time::Duration,
};

pub struct Store {
    pub db: Connection,
    pub root: PathBuf,
}

/// 当前数据库结构版本，写入 `PRAGMA user_version`。
/// 1.0.0 从未写入 user_version，老库读到 0；
/// v1 为内容回收补索引；v2 放宽 `blob_metadata_immutable` 允许 `put_blob` 刷新 `created_at`；
/// v3 放宽 `context_evidence.repo_id` 外键，允许无 Git 工作空间目录审查持久化源码证据。
pub const SCHEMA_VERSION: i64 = 3;

/// 操作日志与终态会话的保留天数；对齐 Git 默认的 `gc.reflogExpire`（90 天）。
pub const GC_RETENTION_DAYS: u32 = 90;
/// 回收未引用内容前的宽限期，避免删到正在捕获、尚未绑定引用的快照。
pub const GC_GRACE_SECONDS: u32 = 3600;

#[derive(Debug, Default, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct GcStats {
    pub snapshots: usize,
    pub blobs: usize,
    pub bytes: u64,
    pub operations: usize,
    pub runs: usize,
    pub plans: usize,
    pub drafts: usize,
    pub decisions: usize,
    pub sessions: usize,
}

impl Store {
    pub fn open(root: &Path) -> Result<Self> {
        if !root.is_absolute() {
            return Err(AppError::i18n(
                "INVALID_ARGUMENT",
                "storage.dataRootAbsolute",
                "应用数据目录必须是绝对路径",
            ));
        }
        fs::create_dir_all(root)?;
        fs::create_dir_all(root.join("content/sha256"))?;
        fs::create_dir_all(root.join("staging"))?;
        restrict_dir_mode(root);
        restrict_dir_mode(&root.join("content"));
        restrict_dir_mode(&root.join("content/sha256"));
        restrict_dir_mode(&root.join("staging"));
        let db_path = root.join("state.sqlite3");
        let mut db = Connection::open(&db_path)?;
        restrict_file_mode(&db_path);
        db.busy_timeout(Duration::from_secs(10))?;
        db.execute_batch(
            "PRAGMA foreign_keys=ON; PRAGMA journal_mode=WAL; PRAGMA synchronous=FULL;",
        )?;
        restrict_file_mode(&root.join("state.sqlite3-wal"));
        restrict_file_mode(&root.join("state.sqlite3-shm"));
        // 结构版本：新库一次建到最新；老库按 user_version 增量迁移。
        let initialized: bool = db.query_row(
            "SELECT EXISTS(SELECT 1 FROM sqlite_master WHERE type='table' AND name='app_settings')",
            [],
            |row| row.get(0),
        )?;
        if !initialized {
            let tx = db.transaction()?;
            tx.execute_batch(include_str!("../schema.sql"))?;
            tx.pragma_update(None, "user_version", SCHEMA_VERSION)?;
            tx.commit()?;
        } else {
            // 1.0.0 的库没有写 user_version，0 表示“尚未版本化”，迁移到 v1。
            let current: i64 = db.pragma_query_value(None, "user_version", |row| row.get(0))?;
            if current > SCHEMA_VERSION {
                let supported = SCHEMA_VERSION.to_string();
                return Err(AppError::i18n(
                    "STORAGE_VERSION_TOO_NEW",
                    "storage.schemaTooNew",
                    format!(
                        "数据库来自更高版本（{current}），当前应用仅支持到 {SCHEMA_VERSION}，请升级 Collate"
                    ),
                )
                .with_params([("current", current.to_string()), ("supported", supported)]));
            }
            if current < SCHEMA_VERSION {
                migrate(&mut db, current)?;
            }
        }
        db.execute("UPDATE review_sessions SET state='interrupted',version=version+1,updated_at=?1,finished_at=?1 WHERE state IN ('queued','preparing','running','finalizing','cancel_requested')", [now()])?;
        db.execute("UPDATE executor_runs SET state='interrupted',finished_at=?1 WHERE state IN ('queued','running','cancel_requested')", [now()])?;
        db.execute("UPDATE git_operations SET state=CASE WHEN kind='push' OR state='pushing' THEN 'push_outcome_unknown' WHEN kind='commit' THEN 'commit_outcome_unknown' ELSE 'failed' END,updated_at=?1,error_json=?2 WHERE state IN ('prepared','queued','validating','executing','committing','pushing','cancel_requested')", params![now(), json!({"code":"OUTCOME_UNKNOWN","i18nKey":"storage.interruptedOperation","message":"上次运行中断，请核对实际 Git 状态；操作不会自动重放","retry":"reconcile-first"}).to_string()])?;
        Ok(Self {
            db,
            root: root.to_path_buf(),
        })
    }
    /// 打开共享同一状态库的并发工作连接（不重复建表、迁移或执行启动恢复）。
    pub fn open_worker(root: &Path) -> Result<Self> {
        let db_path = root.join("state.sqlite3");
        let db = Connection::open(&db_path)?;
        db.busy_timeout(Duration::from_secs(10))?;
        db.execute_batch("PRAGMA foreign_keys=ON; PRAGMA synchronous=FULL;")?;
        Ok(Self {
            db,
            root: root.to_path_buf(),
        })
    }
    /// 在多连接 WAL 模式下以 `BEGIN IMMEDIATE` 开启写事务，避免读升级写时绕过 `busy_timeout` 直接报 `SQLITE_BUSY`。
    pub fn begin_immediate(&self) -> Result<Transaction<'_>> {
        Ok(Transaction::new_unchecked(
            &self.db,
            TransactionBehavior::Immediate,
        )?)
    }
    pub fn get_json<T: DeserializeOwned>(&self, sql: &str, key: &str) -> Result<T> {
        let raw: String = self
            .db
            .query_row(sql, [key], |r| r.get(0))
            .optional()?
            .ok_or_else(|| AppError::i18n("NOT_FOUND", "storage.recordNotFound", "记录不存在"))?;
        Ok(serde_json::from_str(&raw)?)
    }
    pub fn setting(&self, key: &str) -> Result<Value> {
        let raw: Option<String> = self
            .db
            .query_row(
                "SELECT value_json FROM app_settings WHERE key=?1",
                [key],
                |r| r.get(0),
            )
            .optional()?;
        Ok(raw
            .map(|s| serde_json::from_str(&s))
            .transpose()?
            .unwrap_or(Value::Null))
    }
    pub fn set_setting(&self, key: &str, value: &Value) -> Result<()> {
        self.db.execute("INSERT INTO app_settings VALUES (?1,?2,1,?3) ON CONFLICT(key) DO UPDATE SET value_json=excluded.value_json,version=version+1,updated_at=excluded.updated_at", params![key, value.to_string(), now()])?;
        Ok(())
    }
    pub fn token(&self, owner: &str, bytes: &[u8]) -> Result<String> {
        let existing: Option<String> = self
            .db
            .query_row(
                "SELECT id FROM path_tokens WHERE owner_id=?1 AND raw_path=?2",
                params![owner, bytes],
                |r| r.get(0),
            )
            .optional()?;
        if let Some(key) = existing {
            return Ok(key);
        }
        let key = id();
        self.db.execute(
            "INSERT OR IGNORE INTO path_tokens VALUES (?1,?2,?3)",
            params![key, owner, bytes],
        )?;
        let resolved: String = self.db.query_row(
            "SELECT id FROM path_tokens WHERE owner_id=?1 AND raw_path=?2",
            params![owner, bytes],
            |r| r.get(0),
        )?;
        Ok(resolved)
    }
    /// 在单个事务内批量查询或创建 path_tokens，避免 synchronous=FULL 下每条路径单独刷盘。
    pub fn tokens(&self, owner: &str, paths: &[&[u8]]) -> Result<Vec<String>> {
        if paths.is_empty() {
            return Ok(Vec::new());
        }
        let tx = self.begin_immediate()?;
        let mut resolved = std::collections::HashMap::<&[u8], String>::with_capacity(paths.len());
        {
            let mut select_stmt =
                tx.prepare_cached("SELECT id FROM path_tokens WHERE owner_id=?1 AND raw_path=?2")?;
            let mut insert_stmt =
                tx.prepare_cached("INSERT OR IGNORE INTO path_tokens VALUES (?1,?2,?3)")?;
            for &bytes in paths {
                if resolved.contains_key(bytes) {
                    continue;
                }
                let existing: Option<String> = select_stmt
                    .query_row(params![owner, bytes], |r| r.get(0))
                    .optional()?;
                let key = match existing {
                    Some(k) => k,
                    None => {
                        let k = id();
                        insert_stmt.execute(params![&k, owner, bytes])?;
                        select_stmt.query_row(params![owner, bytes], |r| r.get(0))?
                    }
                };
                resolved.insert(bytes, key);
            }
        }
        tx.commit()?;
        Ok(paths.iter().map(|bytes| resolved[bytes].clone()).collect())
    }
    pub fn path(&self, owner: &str, key: &str) -> Result<Vec<u8>> {
        self.db
            .query_row(
                "SELECT raw_path FROM path_tokens WHERE id=?1 AND owner_id=?2",
                params![key, owner],
                |r| r.get(0),
            )
            .optional()?
            .ok_or_else(|| {
                AppError::i18n(
                    "FORBIDDEN_PATH",
                    "storage.invalidPathToken",
                    "无效的文件路径标识",
                )
            })
    }
    pub fn put_blob(&self, bytes: &[u8], oid: Option<String>, mode: &str) -> Result<Content> {
        let hash = digest(bytes);
        let rel = format!("content/sha256/{}/{}", &hash[..2], hash);
        let path = self.root.join(&rel);
        fs::create_dir_all(path.parent().unwrap())?;
        if !path.exists() {
            let mut temp = tempfile::NamedTempFile::new_in(self.root.join("staging"))?;
            temp.write_all(bytes)?;
            temp.as_file().sync_all()?;
            match temp.persist_noclobber(&path) {
                Ok(_) => {}
                Err(e) if e.error.kind() == std::io::ErrorKind::AlreadyExists => {}
                Err(e) => return Err(e.error.into()),
            }
            #[cfg(unix)]
            fs::File::open(path.parent().unwrap())?.sync_all()?;
        }
        // Existing content is verified too; corruption must never become a valid new reference.
        if digest(&fs::read(&path)?) != hash {
            return Err(AppError::i18n(
                "STORAGE_CORRUPT",
                "storage.digestMismatch",
                "内容摘要不匹配",
            ));
        }
        let binary = bytes.contains(&0) || std::str::from_utf8(bytes).is_err();
        let byte_len = i64::try_from(bytes.len())
            .map_err(|e| AppError::new("INVALID_ARGUMENT", e.to_string()))?;
        // 复用已有对象时刷新 created_at（对齐 Git loose object freshening），确保重新进入 GC 保护宽限期。
        self.db.execute(
            "INSERT INTO blobs (digest, byte_length, storage_relpath, binary, encoding, created_at) \
             VALUES (?1,?2,?3,?4,?5,?6) \
             ON CONFLICT(digest) DO UPDATE SET created_at = excluded.created_at",
            params![
                hash,
                byte_len,
                rel,
                binary,
                if binary { None } else { Some("utf-8") },
                now()
            ],
        )?;
        Ok(Content {
            kind: "stored".into(),
            blob_id: Some(hash),
            git_oid: oid,
            byte_length: bytes.len() as u32,
            binary,
            mode: mode.into(),
            text: None,
            truncated: false,
        })
    }
    pub fn read_blob(&self, hash: &str) -> Result<Vec<u8>> {
        let rel: Option<String> = self
            .db
            .query_row(
                "SELECT storage_relpath FROM blobs WHERE digest=?1",
                [hash],
                |r| r.get(0),
            )
            .optional()?;
        let rel = rel.ok_or_else(|| {
            AppError::i18n(
                "SNAPSHOT_INCOMPLETE",
                "storage.archivedContentUnavailable",
                "归档内容不可用，未替换为当前工作文件",
            )
        })?;
        if !rel.starts_with("content/sha256/") || rel.contains("..") {
            return Err(AppError::i18n(
                "STORAGE_CORRUPT",
                "storage.invalidBlobPath",
                "内容路径不合法",
            ));
        }
        let bytes = fs::read(self.root.join(rel)).map_err(|_| {
            AppError::i18n(
                "SNAPSHOT_INCOMPLETE",
                "storage.archivedContentUnavailable",
                "归档内容不可用，未替换为当前工作文件",
            )
        })?;
        if digest(&bytes) != hash {
            return Err(AppError::i18n(
                "STORAGE_CORRUPT",
                "storage.archivedDigestMismatch",
                "归档内容摘要不匹配",
            ));
        }
        Ok(bytes)
    }
    /// 回收未引用的快照、内容对象与过期操作记录。
    /// 只删除没有任何引用的数据；报告本身只由用户显式删除。
    pub fn gc(&self, retention_days: u32, grace_seconds: u32) -> Result<GcStats> {
        let now = chrono::Utc::now();
        let cutoff = (now - chrono::Duration::days(i64::from(retention_days)))
            .to_rfc3339_opts(chrono::SecondsFormat::Millis, true);
        let grace = (now - chrono::Duration::seconds(i64::from(grace_seconds)))
            .to_rfc3339_opts(chrono::SecondsFormat::Millis, true);
        let tx = self.begin_immediate()?;
        let operations = tx.execute(
            "DELETE FROM git_operations WHERE state IN ('completed','committed','rejected_before_commit','failed','commit_failed','committed_push_failed','commit_outcome_unknown','push_outcome_unknown','committed_unverified','cancelled') AND updated_at < ?1",
            [&cutoff],
        )?;
        let runs = tx.execute(
            "DELETE FROM executor_runs WHERE state IN ('completed','failed','cancelled','interrupted') AND created_at < ?1",
            [&cutoff],
        )?;
        let plans = tx.execute("DELETE FROM commit_plans WHERE created_at < ?1", [&cutoff])?;
        // 每个仓库只读取最新一条草稿；非最新且已过宽限期的都是被替换下来的历史记录。
        let drafts = tx.execute(
            "DELETE FROM message_drafts WHERE updated_at < ?1 AND EXISTS (SELECT 1 FROM message_drafts newer WHERE newer.repo_id = message_drafts.repo_id AND (newer.updated_at > message_drafts.updated_at OR (newer.updated_at = message_drafts.updated_at AND newer.id > message_drafts.id)))",
            [&grace],
        )?;
        let decisions = tx.execute(
            "DELETE FROM scope_decisions WHERE created_at < ?1",
            [&cutoff],
        )?;
        let sessions = tx.execute(
            "DELETE FROM review_sessions WHERE state IN ('cancelled','failed','interrupted','completed') AND COALESCE(finished_at, updated_at) < ?1 AND NOT EXISTS (SELECT 1 FROM reports WHERE reports.review_id = review_sessions.id)",
            [&cutoff],
        )?;
        let snapshots = tx.execute(
            "DELETE FROM snapshots WHERE captured_at < ?1 AND NOT EXISTS (SELECT 1 FROM review_snapshots WHERE snapshot_id = snapshots.id) AND NOT EXISTS (SELECT 1 FROM decision_snapshots WHERE snapshot_id = snapshots.id) AND NOT EXISTS (SELECT 1 FROM message_drafts WHERE snapshot_id = snapshots.id) AND NOT EXISTS (SELECT 1 FROM git_operations WHERE snapshot_id = snapshots.id) AND NOT EXISTS (SELECT 1 FROM commit_plans WHERE json_extract(value_json,'$.snapshotId') = snapshots.id)",
            [&grace],
        )?;
        let blobs = {
            let mut stmt = tx.prepare(
                "SELECT digest, storage_relpath, byte_length FROM blobs WHERE created_at < ?1 AND NOT EXISTS (SELECT 1 FROM snapshot_files WHERE before_blob = blobs.digest OR after_blob = blobs.digest) AND NOT EXISTS (SELECT 1 FROM context_evidence WHERE digest = blobs.digest) AND NOT EXISTS (SELECT 1 FROM executor_runs WHERE json_extract(output_manifest_json,'$.content.blobId') = blobs.digest)",
            )?;
            let rows = stmt
                .query_map([&grace], |row| {
                    Ok((
                        row.get::<_, String>(0)?,
                        row.get::<_, String>(1)?,
                        row.get::<_, i64>(2)?,
                    ))
                })?
                .collect::<rusqlite::Result<Vec<_>>>()?;
            drop(stmt);
            for (digest, _, _) in &rows {
                tx.execute("DELETE FROM blobs WHERE digest=?1", [digest])?;
            }
            rows
        };
        tx.commit()?;
        // 先提交数据库再删文件：崩溃只会留下无引用的孤儿文件，不会让库指向已删除内容。
        let mut bytes = 0u64;
        for (_, rel, len) in &blobs {
            bytes += (*len).max(0) as u64;
            if rel.starts_with("content/sha256/") && !rel.contains("..") {
                let _ = fs::remove_file(self.root.join(rel));
            }
        }
        Ok(GcStats {
            snapshots,
            blobs: blobs.len(),
            bytes,
            operations,
            runs,
            plans,
            drafts,
            decisions,
            sessions,
        })
    }
    pub fn hydrate(&self, content: &Content, limit: usize) -> Result<Content> {
        let mut result = content.clone();
        if let Some(hash) = &content.blob_id {
            let bytes = self.read_blob(hash)?;
            if !content.binary {
                let s = String::from_utf8(bytes).map_err(|_| {
                    AppError::i18n(
                        "STORAGE_CORRUPT",
                        "storage.archivedEncodingMismatch",
                        "归档编码不匹配",
                    )
                })?;
                let mut end = s.len().min(limit);
                while !s.is_char_boundary(end) {
                    end -= 1;
                }
                result.text = Some(s[..end].into());
                result.truncated = end < s.len();
            }
        }
        Ok(result)
    }
}
/// 增量迁移：只做幂等 DDL，整段在事务内执行；版本号在提交后写入，
/// 即使中途崩溃，下次打开也会从头重放（`IF NOT EXISTS` 保证可重入）。
fn migrate(db: &mut Connection, from: i64) -> Result<()> {
    let rebuild_evidence = from < 3;
    if rebuild_evidence {
        // SQLite 仅允许在事务外切换 foreign_keys；表重建结束后无论成功与否都必须立即恢复开启。
        db.execute_batch("PRAGMA foreign_keys=OFF;")?;
    }
    let migrate_result = (|| -> Result<()> {
        let tx = db.transaction()?;
        if from < 1 {
            // v1：首个带版本号的 schema，为内容回收补按时间与引用扫描的索引。
            tx.execute_batch(
                "CREATE INDEX IF NOT EXISTS blobs_created ON blobs(created_at);
                 CREATE INDEX IF NOT EXISTS snapshots_captured ON snapshots(captured_at);
                 CREATE INDEX IF NOT EXISTS review_snapshots_snapshot ON review_snapshots(snapshot_id);
                 CREATE INDEX IF NOT EXISTS decision_snapshots_snapshot ON decision_snapshots(snapshot_id);
                 CREATE INDEX IF NOT EXISTS drafts_snapshot ON message_drafts(snapshot_id);
                 CREATE INDEX IF NOT EXISTS operations_snapshot ON git_operations(snapshot_id);
                 CREATE INDEX IF NOT EXISTS context_evidence_digest ON context_evidence(digest);",
            )?;
        }
        if from < 2 {
            // v2：允许 put_blob 复用既有内容对象时刷新 created_at 以续期 GC 保护窗口，
            // 同时继续禁止修改 digest/byte_length/storage_relpath/binary/encoding。
            tx.execute_batch(
                "DROP TRIGGER IF EXISTS blob_metadata_immutable;
                 CREATE TRIGGER blob_metadata_immutable BEFORE UPDATE ON blobs
                 WHEN NEW.digest IS NOT OLD.digest
                   OR NEW.byte_length IS NOT OLD.byte_length
                   OR NEW.storage_relpath IS NOT OLD.storage_relpath
                   OR NEW.binary IS NOT OLD.binary
                   OR NEW.encoding IS NOT OLD.encoding
                 BEGIN SELECT RAISE(ABORT,'blob metadata is immutable'); END;",
            )?;
        }
        if rebuild_evidence {
            // v3：移除 context_evidence.repo_id 对 repositories(id) 的强外键，
            // 保留 review_id 与 digest 外键，使无 Git 工作空间审查复用同一套证据表与 GC 保护。
            tx.execute_batch(
                "DROP TABLE IF EXISTS context_evidence_v3;
                 CREATE TABLE context_evidence_v3 (
                   id TEXT PRIMARY KEY,
                   review_id TEXT NOT NULL REFERENCES review_sessions(id) ON DELETE CASCADE,
                   repo_id TEXT NOT NULL,
                   path_key TEXT NOT NULL,
                   source TEXT NOT NULL,
                   digest TEXT NOT NULL REFERENCES blobs(digest),
                   metadata_json TEXT NOT NULL CHECK(json_valid(metadata_json)),
                   UNIQUE(review_id, repo_id, path_key, source)
                 );
                 INSERT INTO context_evidence_v3 (id, review_id, repo_id, path_key, source, digest, metadata_json)
                   SELECT id, review_id, repo_id, path_key, source, digest, metadata_json FROM context_evidence;
                 DROP TABLE context_evidence;
                 ALTER TABLE context_evidence_v3 RENAME TO context_evidence;
                 CREATE INDEX IF NOT EXISTS context_evidence_digest ON context_evidence(digest);",
            )?;
            // 按 SQLite 官方 12 步表重建规范，在事务提交前执行外键完整性检查：
            // 若发现孤儿外键，直接返回错误触发事务自动回滚，避免留下已重建表但版本号停留在旧版本的分裂状态。
            let violation: Option<String> = tx
                .query_row("PRAGMA foreign_key_check(context_evidence)", [], |r| {
                    r.get(0)
                })
                .optional()?;
            if violation.is_some() {
                return Err(AppError::i18n(
                    "STORAGE_CORRUPT",
                    "storage.foreignKeyCheckFailed",
                    "数据库外键完整性校验失败",
                ));
            }
        }
        tx.pragma_update(None, "user_version", SCHEMA_VERSION)?;
        tx.commit()?;
        Ok(())
    })();
    if rebuild_evidence {
        db.execute_batch("PRAGMA foreign_keys=ON;")?;
    }
    migrate_result?;
    Ok(())
}
pub fn encode<T: Serialize>(value: &T) -> Result<String> {
    Ok(serde_json::to_string(value)?)
}

/// 在 Unix 平台上收紧应用数据目录权限至仅属主可访问（0700），防同机其他用户读取源码快照与审查报告。
fn restrict_dir_mode(path: &Path) {
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        let _ = fs::set_permissions(path, fs::Permissions::from_mode(0o700));
    }
    #[cfg(not(unix))]
    let _ = path;
}

/// 在 Unix 平台上收紧状态库文件权限至仅属主可读写（0600）。
fn restrict_file_mode(path: &Path) {
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        if path.exists() {
            let _ = fs::set_permissions(path, fs::Permissions::from_mode(0o600));
        }
    }
    #[cfg(not(unix))]
    let _ = path;
}

#[cfg(test)]
mod tests {
    use super::*;
    use rusqlite::Connection;

    fn user_version(db: &Connection) -> i64 {
        db.pragma_query_value(None, "user_version", |row| row.get(0))
            .unwrap()
    }

    fn has_index(db: &Connection, name: &str) -> bool {
        db.query_row(
            "SELECT EXISTS(SELECT 1 FROM sqlite_master WHERE type='index' AND name=?1)",
            [name],
            |row| row.get(0),
        )
        .unwrap()
    }

    #[test]
    fn migrates_legacy_database_and_rejects_newer_schema() {
        let dir = tempfile::tempdir().unwrap();
        {
            let store = Store::open(dir.path()).unwrap();
            assert_eq!(user_version(&store.db), SCHEMA_VERSION);
            assert!(has_index(&store.db, "blobs_created"));
            assert!(has_index(&store.db, "snapshots_captured"));
        }
        // 模拟 1.0.0 老库：表齐全但 user_version=0，且缺 v1 索引。
        {
            let db = Connection::open(dir.path().join("state.sqlite3")).unwrap();
            db.execute_batch(
                "DROP INDEX blobs_created; DROP INDEX snapshots_captured; PRAGMA user_version=0;",
            )
            .unwrap();
        }
        {
            let store = Store::open(dir.path()).unwrap();
            assert_eq!(user_version(&store.db), SCHEMA_VERSION);
            assert!(has_index(&store.db, "blobs_created"));
            assert!(has_index(&store.db, "snapshots_captured"));
        }
        // 更高版本必须拒绝，避免旧代码写坏新库。
        {
            let db = Connection::open(dir.path().join("state.sqlite3")).unwrap();
            db.pragma_update(None, "user_version", SCHEMA_VERSION + 1)
                .unwrap();
        }
        let err = match Store::open(dir.path()) {
            Ok(_) => panic!("expected schema version error"),
            Err(err) => err,
        };
        assert_eq!(err.code, "STORAGE_VERSION_TOO_NEW");
    }

    #[test]
    fn put_blob_freshens_created_at_to_protect_reused_blob_from_gc() {
        let dir = tempfile::tempdir().unwrap();
        let store = Store::open(dir.path()).unwrap();
        let first = store.put_blob(b"reused content", None, "100644").unwrap();
        let hash = first.blob_id.unwrap();
        // 将已有 blob 回退到 2 小时前（模拟曾被回收但尚未 GC 的历史对象）。
        let old_ts = "2000-01-01T00:00:00.000Z";
        store
            .db
            .execute(
                "UPDATE blobs SET created_at=?1 WHERE digest=?2",
                params![old_ts, &hash],
            )
            .unwrap();
        // 非法篡改非 created_at 元数据仍须被触发器拦截。
        assert!(
            store
                .db
                .execute("UPDATE blobs SET byte_length=999 WHERE digest=?1", [&hash],)
                .is_err()
        );
        // 复用同一内容：created_at 应刷新至当前时间，紧接着执行 gc 不得误删。
        let reused = store.put_blob(b"reused content", None, "100644").unwrap();
        assert_eq!(reused.blob_id.as_deref(), Some(hash.as_str()));
        let refreshed_ts: String = store
            .db
            .query_row(
                "SELECT created_at FROM blobs WHERE digest=?1",
                [&hash],
                |r| r.get(0),
            )
            .unwrap();
        assert_ne!(refreshed_ts, old_ts);
        let stats = store.gc(GC_RETENTION_DAYS, GC_GRACE_SECONDS).unwrap();
        assert_eq!(stats.blobs, 0);
        assert_eq!(store.read_blob(&hash).unwrap(), b"reused content");
    }

    #[test]
    fn migrates_v2_context_evidence_to_allow_workspace_targets() {
        let dir = tempfile::tempdir().unwrap();
        let ws_id = id();
        let repo_id = id();
        let review_id = id();
        let blob_hash: String;
        {
            let store = Store::open(dir.path()).unwrap();
            let blob = store.put_blob(b"hello evidence", None, "100644").unwrap();
            blob_hash = blob.blob_id.unwrap();
            let t = now();
            store
                .db
                .execute(
                    "INSERT INTO workspaces (id,display_name,root_display_path,root_path_bytes,root_identity,created_at,updated_at) VALUES (?1,'ws','/tmp/ws',?2,'id-ws',?3,?3)",
                    params![&ws_id, b"/tmp/ws".as_slice(), &t],
                )
                .unwrap();
            store
                .db
                .execute(
                    "INSERT INTO repositories VALUES (?1,'repo','/tmp/ws/repo',?2,'wt-1',?3,'cd-1',?3,'sha1','{}',?4,?4)",
                    params![&repo_id, b"/tmp/ws/repo".as_slice(), b"/tmp/ws/repo/.git".as_slice(), &t],
                )
                .unwrap();
            store
                .db
                .execute(
                    "INSERT INTO review_sessions (id,workspace_id,state,intent,prompt_version,context_manifest_json,created_at,updated_at) VALUES (?1,?2,'running','','review-v3','{}',?3,?3)",
                    params![&review_id, &ws_id, &t],
                )
                .unwrap();
            // 模拟 v2 老库结构：context_evidence.repo_id 绑定 REFERENCES repositories(id) 且已有证据行。
            store.db.execute_batch("PRAGMA foreign_keys=OFF;").unwrap();
            store
                .db
                .execute_batch(
                    "DROP TABLE context_evidence;
                     CREATE TABLE context_evidence (
                       id TEXT PRIMARY KEY,
                       review_id TEXT NOT NULL REFERENCES review_sessions(id) ON DELETE CASCADE,
                       repo_id TEXT NOT NULL REFERENCES repositories(id),
                       path_key TEXT NOT NULL,
                       source TEXT NOT NULL,
                       digest TEXT NOT NULL REFERENCES blobs(digest),
                       metadata_json TEXT NOT NULL CHECK(json_valid(metadata_json)),
                       UNIQUE(review_id, repo_id, path_key, source)
                     );
                     CREATE INDEX context_evidence_digest ON context_evidence(digest);
                     PRAGMA user_version=2;",
                )
                .unwrap();
            store.db.execute_batch("PRAGMA foreign_keys=ON;").unwrap();
            store
                .db
                .execute(
                    "INSERT INTO context_evidence VALUES (?1,?2,?3,'pk-repo','working',?4,'{}')",
                    params![id(), &review_id, &repo_id, &blob_hash],
                )
                .unwrap();
            // 迁移前：写入 workspace UUID 作为 repo_id 必然触发外键失败。
            assert!(
                store
                    .db
                    .execute(
                        "INSERT INTO context_evidence VALUES (?1,?2,?3,'pk-ws','working',?4,'{}')",
                        params![id(), &review_id, &ws_id, &blob_hash],
                    )
                    .is_err()
            );
        }
        // 重新打开触发 v2 -> v3 迁移。
        let store = Store::open(dir.path()).unwrap();
        assert_eq!(user_version(&store.db), SCHEMA_VERSION);
        assert!(has_index(&store.db, "context_evidence_digest"));
        // 既有仓库证据完整保留。
        let preserved: i64 = store
            .db
            .query_row(
                "SELECT COUNT(*) FROM context_evidence WHERE review_id=?1 AND repo_id=?2",
                params![&review_id, &repo_id],
                |r| r.get(0),
            )
            .unwrap();
        assert_eq!(preserved, 1);
        // 迁移后支持写入无 Git 工作空间 UUID，同时 review_id / digest 外键仍严格生效。
        store
            .db
            .execute(
                "INSERT INTO context_evidence VALUES (?1,?2,?3,'pk-ws','working',?4,'{}')",
                params![id(), &review_id, &ws_id, &blob_hash],
            )
            .unwrap();
        assert!(
            store
                .db
                .execute(
                    "INSERT INTO context_evidence VALUES (?1,'missing-review',?2,'pk-bad','working',?3,'{}')",
                    params![id(), &ws_id, &blob_hash],
                )
                .is_err()
        );
        assert!(
            store
                .db
                .execute(
                    "INSERT INTO context_evidence VALUES (?1,?2,?3,'pk-bad-blob','working','0000000000000000000000000000000000000000000000000000000000000000','{}')",
                    params![id(), &review_id, &ws_id],
                )
                .is_err()
        );
    }

    #[test]
    fn v2_to_v3_migration_rolls_back_on_foreign_key_violation() {
        let dir = tempfile::tempdir().unwrap();
        {
            let store = Store::open(dir.path()).unwrap();
            // 构造 v2 老库结构，并在关闭外键的情况下注入一条引用不存在 review_id 的孤儿证据行。
            store.db.execute_batch("PRAGMA foreign_keys=OFF;").unwrap();
            store
                .db
                .execute_batch(
                    "DROP TABLE context_evidence;
                     CREATE TABLE context_evidence (
                       id TEXT PRIMARY KEY,
                       review_id TEXT NOT NULL REFERENCES review_sessions(id) ON DELETE CASCADE,
                       repo_id TEXT NOT NULL REFERENCES repositories(id),
                       path_key TEXT NOT NULL,
                       source TEXT NOT NULL,
                       digest TEXT NOT NULL REFERENCES blobs(digest),
                       metadata_json TEXT NOT NULL CHECK(json_valid(metadata_json)),
                       UNIQUE(review_id, repo_id, path_key, source)
                     );
                     CREATE INDEX context_evidence_digest ON context_evidence(digest);
                     PRAGMA user_version=2;",
                )
                .unwrap();
            let blob = store.put_blob(b"orphan\n", None, "100644").unwrap();
            let hash = blob.blob_id.unwrap();
            store
                .db
                .execute(
                    "INSERT INTO context_evidence VALUES (?1,'missing-review','missing-repo','pk-orphan','working',?2,'{}')",
                    params![id(), &hash],
                )
                .unwrap();
            store.db.execute_batch("PRAGMA foreign_keys=ON;").unwrap();
        }
        // 重新打开触发 v2 -> v3 迁移：必须在外键检查失败时报错并完整回滚。
        let Err(err) = Store::open(dir.path()) else {
            panic!("expected v2->v3 migration with orphan row to fail");
        };
        assert_eq!(err.code, "STORAGE_CORRUPT");
        assert_eq!(
            err.i18n_key.as_deref(),
            Some("storage.foreignKeyCheckFailed")
        );

        let raw_db = Connection::open(dir.path().join("state.sqlite3")).unwrap();
        assert_eq!(
            user_version(&raw_db),
            2,
            "failed v2->v3 migration must roll back user_version to 2"
        );
        let ddl: String = raw_db
            .query_row(
                "SELECT sql FROM sqlite_master WHERE type='table' AND name='context_evidence'",
                [],
                |r| r.get(0),
            )
            .unwrap();
        assert!(
            ddl.contains("REFERENCES repositories(id)"),
            "failed v2->v3 migration must roll back table rebuild DDL: {ddl}"
        );
    }
}
