use crate::error::{AppError, Result};
use std::{
    fs::{self, File, OpenOptions, TryLockError},
    path::{Path, PathBuf},
    thread,
    time::{Duration, Instant},
};

const LOCKS_DIR: &str = ".locks";
const REPO_LOCK_TIMEOUT: Duration = Duration::from_secs(15);
const REPO_LOCK_POLL_INTERVAL: Duration = Duration::from_millis(25);

fn locks_dir(root: &Path) -> Result<PathBuf> {
    let dir = root.join(LOCKS_DIR);
    fs::create_dir_all(&dir)?;
    restrict_dir_mode(&dir);
    Ok(dir)
}

fn sanitize_lock_token(raw: &str) -> String {
    raw.chars()
        .map(|c| {
            if c.is_ascii_alphanumeric() || c == '-' || c == '_' {
                c
            } else {
                '_'
            }
        })
        .collect()
}

fn open_lock_file(path: &Path) -> Result<File> {
    let file = OpenOptions::new()
        .create(true)
        .truncate(false)
        .read(true)
        .write(true)
        .open(path)?;
    restrict_file_mode(path);
    Ok(file)
}

fn session_lock_path(root: &Path, session_id: &str) -> PathBuf {
    root.join(LOCKS_DIR)
        .join(format!("session-{}.lock", sanitize_lock_token(session_id)))
}

/// 当前进程独占的会话租约锁（`.locks/session-<session_id>.lock`）。
/// 进程正常退出时在 `Drop` 中释放并清理锁文件；若进程 `kill -9` 或异常崩溃，内核会自动释放底层文件锁，
/// 供其他进程在启动恢复阶段精确识别该会话已死亡。
pub struct SessionLease {
    file: Option<File>,
    path: PathBuf,
    session_id: String,
}

impl SessionLease {
    pub fn acquire(root: &Path, session_id: &str) -> Result<Self> {
        let dir = locks_dir(root)?;
        let path = dir.join(format!("session-{}.lock", sanitize_lock_token(session_id)));
        let file = open_lock_file(&path)?;
        match file.try_lock() {
            Ok(()) => Ok(Self {
                file: Some(file),
                path,
                session_id: session_id.to_string(),
            }),
            Err(TryLockError::WouldBlock) => Err(AppError::i18n(
                "LOCK_BUSY",
                "storage.sessionLeaseBusy",
                "会话租约锁已被占用",
            )),
            Err(TryLockError::Error(e)) => Err(e.into()),
        }
    }

    pub fn session_id(&self) -> &str {
        &self.session_id
    }

    pub fn path(&self) -> &Path {
        &self.path
    }
}

impl Drop for SessionLease {
    fn drop(&mut self) {
        #[cfg(unix)]
        {
            // Unix 上先 unlink 再关闭 fd，避免释放锁后到删除前与其他进程恢复流程竞态。
            let _ = fs::remove_file(&self.path);
            let _ = self.file.take();
        }
        #[cfg(not(unix))]
        {
            let _ = self.file.take();
            let _ = fs::remove_file(&self.path);
        }
    }
}

/// 跨进程命名的排他文件锁（如 `migrate.lock`、`recovery.lock`、`repo-<id>.lock`）。
/// 释放时仅解锁关闭文件句柄，不删除路径本身，规避 Unix inode 重建竞态。
pub struct NamedFileLock {
    _file: File,
}

impl NamedFileLock {
    /// 阻塞获取排他文件锁（用于 `migrate.lock`）。
    pub fn lock_blocking(root: &Path, name: &str) -> Result<Self> {
        let dir = locks_dir(root)?;
        let path = dir.join(format!("{}.lock", sanitize_lock_token(name)));
        let file = open_lock_file(&path)?;
        file.lock()?;
        Ok(Self { _file: file })
    }

    /// 非阻塞尝试获取排他文件锁（用于 `recovery.lock`）。拿不到返回 `Ok(None)`。
    pub fn try_lock(root: &Path, name: &str) -> Result<Option<Self>> {
        let dir = locks_dir(root)?;
        let path = dir.join(format!("{}.lock", sanitize_lock_token(name)));
        let file = open_lock_file(&path)?;
        match file.try_lock() {
            Ok(()) => Ok(Some(Self { _file: file })),
            Err(TryLockError::WouldBlock) => Ok(None),
            Err(TryLockError::Error(e)) => Err(e.into()),
        }
    }

    /// 带超时的跨进程排他文件锁（支持自定义超时错误键与兜底文案）。
    pub fn lock_with_timeout_i18n(
        root: &Path,
        name: &str,
        timeout: Duration,
        i18n_key: &'static str,
        fallback_message: impl Into<String>,
    ) -> Result<Self> {
        let dir = locks_dir(root)?;
        let path = dir.join(format!("{}.lock", sanitize_lock_token(name)));
        let file = open_lock_file(&path)?;
        let deadline = Instant::now() + timeout;
        loop {
            match file.try_lock() {
                Ok(()) => return Ok(Self { _file: file }),
                Err(TryLockError::WouldBlock) => {
                    if Instant::now() >= deadline {
                        return Err(AppError::i18n(
                            "LOCK_BUSY",
                            i18n_key,
                            fallback_message.into(),
                        ));
                    }
                    thread::sleep(REPO_LOCK_POLL_INTERVAL);
                }
                Err(TryLockError::Error(e)) => return Err(e.into()),
            }
        }
    }

    /// 带超时的跨进程排他文件锁（用于 `repo-<repo_id>.lock`）。
    pub fn lock_with_timeout(root: &Path, name: &str, timeout: Duration) -> Result<Self> {
        Self::lock_with_timeout_i18n(
            root,
            name,
            timeout,
            "git.repoLockBusy",
            "仓库索引正被其他 Collate 进程占用，请稍后重试",
        )
    }

    pub fn lock_repo_index(root: &Path, repo_id: &str) -> Result<Self> {
        Self::lock_with_timeout(root, &format!("repo-{repo_id}"), REPO_LOCK_TIMEOUT)
    }
}

/// 检测到已死亡会话的锁句柄；在数据库恢复事务提交后调用 `cleanup()` 删除死锁文件。
pub struct DeadSessionLock {
    file: Option<File>,
    path: PathBuf,
}

impl DeadSessionLock {
    pub fn cleanup(mut self) {
        #[cfg(unix)]
        {
            let _ = fs::remove_file(&self.path);
            let _ = self.file.take();
        }
        #[cfg(not(unix))]
        {
            let _ = self.file.take();
            let _ = fs::remove_file(&self.path);
        }
    }
}

pub enum SessionLockState {
    /// 锁文件存在且正被另一存活进程持有。
    Alive,
    /// 锁文件存在但无进程持有（进程已异常退出），调用方已接管其排他锁。
    Dead(DeadSessionLock),
    /// 锁文件不存在（可能已正常退出或处于创建宽限期内）。
    Missing,
}

/// 探测指定会话 ID 的进程租约存活状态。
pub fn inspect_session_lock(root: &Path, session_id: &str) -> Result<SessionLockState> {
    let path = session_lock_path(root, session_id);
    let file = match OpenOptions::new().read(true).write(true).open(&path) {
        Ok(f) => f,
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => {
            return Ok(SessionLockState::Missing);
        }
        Err(e) => return Err(e.into()),
    };
    match file.try_lock() {
        Ok(()) => Ok(SessionLockState::Dead(DeadSessionLock {
            file: Some(file),
            path,
        })),
        Err(TryLockError::WouldBlock) => Ok(SessionLockState::Alive),
        Err(TryLockError::Error(e)) => Err(e.into()),
    }
}

fn restrict_dir_mode(path: &Path) {
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        let _ = fs::set_permissions(path, fs::Permissions::from_mode(0o700));
    }
    #[cfg(not(unix))]
    let _ = path;
}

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

    #[test]
    fn session_lease_reports_alive_while_held_and_missing_after_drop() {
        let dir = tempfile::tempdir().unwrap();
        let lease = SessionLease::acquire(dir.path(), "sess-1").unwrap();
        assert!(matches!(
            inspect_session_lock(dir.path(), "sess-1").unwrap(),
            SessionLockState::Alive
        ));
        drop(lease);
        assert!(matches!(
            inspect_session_lock(dir.path(), "sess-1").unwrap(),
            SessionLockState::Missing
        ));
    }

    #[test]
    fn dead_session_lock_detected_and_cleaned_up() {
        let dir = tempfile::tempdir().unwrap();
        let path = session_lock_path(dir.path(), "sess-crashed");
        fs::create_dir_all(path.parent().unwrap()).unwrap();
        File::create(&path).unwrap();
        match inspect_session_lock(dir.path(), "sess-crashed").unwrap() {
            SessionLockState::Dead(dead) => {
                dead.cleanup();
                assert!(!path.exists());
            }
            _ => panic!("expected Dead state for unlocked stale session lock"),
        }
    }

    #[test]
    fn repo_lock_times_out_when_held() {
        let dir = tempfile::tempdir().unwrap();
        let _held = NamedFileLock::lock_blocking(dir.path(), "repo-abc").unwrap();
        let err =
            NamedFileLock::lock_with_timeout(dir.path(), "repo-abc", Duration::from_millis(80))
                .err()
                .expect("expected timeout error");
        assert_eq!(err.code, "LOCK_BUSY");
        assert_eq!(err.i18n_key.as_deref(), Some("git.repoLockBusy"));

        let custom = NamedFileLock::lock_with_timeout_i18n(
            dir.path(),
            "repo-abc",
            Duration::from_millis(80),
            "skills.registryLockBusy",
            "registry busy",
        )
        .err()
        .expect("expected custom timeout error");
        assert_eq!(custom.code, "LOCK_BUSY");
        assert_eq!(custom.i18n_key.as_deref(), Some("skills.registryLockBusy"));
    }
}
