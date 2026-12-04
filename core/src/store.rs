use crate::{
    error::{AppError, Result},
    model::Content,
    util::*,
};
use rusqlite::{Connection, OptionalExtension, params};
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
        db.busy_timeout(Duration::from_secs(5))?;
        db.execute_batch(
            "PRAGMA foreign_keys=ON; PRAGMA journal_mode=WAL; PRAGMA synchronous=FULL;",
        )?;
        restrict_file_mode(&root.join("state.sqlite3-wal"));
        restrict_file_mode(&root.join("state.sqlite3-shm"));
        // 单基线结构：库里还没有业务表时一次性建好，已初始化则直接复用。
        let initialized: bool = db.query_row(
            "SELECT EXISTS(SELECT 1 FROM sqlite_master WHERE type='table' AND name='app_settings')",
            [],
            |row| row.get(0),
        )?;
        if !initialized {
            let tx = db.transaction()?;
            tx.execute_batch(include_str!("../schema.sql"))?;
            tx.commit()?;
        }
        db.execute("UPDATE review_sessions SET state='interrupted',version=version+1,updated_at=?1,finished_at=?1 WHERE state IN ('queued','preparing','running','finalizing','cancel_requested')", [now()])?;
        db.execute("UPDATE executor_runs SET state='interrupted',finished_at=?1 WHERE state IN ('queued','running','cancel_requested')", [now()])?;
        db.execute("UPDATE git_operations SET state=CASE WHEN kind='push' OR state='pushing' THEN 'push_outcome_unknown' WHEN kind='commit' THEN 'commit_outcome_unknown' ELSE 'failed' END,updated_at=?1,error_json=?2 WHERE state IN ('prepared','queued','validating','executing','committing','pushing','cancel_requested')", params![now(), json!({"code":"OUTCOME_UNKNOWN","i18nKey":"storage.interruptedOperation","message":"上次运行中断，请核对实际 Git 状态；操作不会自动重放","retry":"reconcile-first"}).to_string()])?;
        Ok(Self {
            db,
            root: root.to_path_buf(),
        })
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
            "INSERT INTO path_tokens VALUES (?1,?2,?3)",
            params![key, owner, bytes],
        )?;
        Ok(key)
    }
    /// 在单个事务内批量查询或创建 path_tokens，避免 synchronous=FULL 下每条路径单独刷盘。
    pub fn tokens(&self, owner: &str, paths: &[&[u8]]) -> Result<Vec<String>> {
        if paths.is_empty() {
            return Ok(Vec::new());
        }
        let tx = self.db.unchecked_transaction()?;
        let mut resolved = std::collections::HashMap::<&[u8], String>::with_capacity(paths.len());
        {
            let mut select_stmt =
                tx.prepare_cached("SELECT id FROM path_tokens WHERE owner_id=?1 AND raw_path=?2")?;
            let mut insert_stmt = tx.prepare_cached("INSERT INTO path_tokens VALUES (?1,?2,?3)")?;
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
                        k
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
        self.db.execute(
            "INSERT OR IGNORE INTO blobs VALUES (?1,?2,?3,?4,?5,?6)",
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
        let rel: String = self.db.query_row(
            "SELECT storage_relpath FROM blobs WHERE digest=?1",
            [hash],
            |r| r.get(0),
        )?;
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
