use collate_core::{
    error::AppError,
    service::{Service, SharedCoreState},
    store::OpenMode,
};
use serde_json::Value;
use std::{
    path::{Path, PathBuf},
    sync::{Arc, Mutex},
};

const MAX_POOLED_WORKERS: usize = 16;

/// 进程内共享的 Rust Core 句柄：
/// - 维护复用连接池（SQLite WAL 多连接并发读 + `BEGIN IMMEDIATE` 写事务）；
/// - Git 只读子进程完全锁外并行，写/同步操作在 Core 内按仓库粒度加锁，彻底消除跨仓库与跨窗口队头阻塞；
/// - 通过 `spawn_blocking` 隔离阻塞 I/O，避免卡住 Tokio 与 UI 主线程。
#[derive(Clone)]
pub struct CoreHandle {
    shared: Arc<SharedCoreState>,
    pool: Arc<Mutex<Vec<Service>>>,
}

struct PooledWorker {
    service: Option<Service>,
    pool: Arc<Mutex<Vec<Service>>>,
}

impl PooledWorker {
    fn handle(&mut self, method: &str, params: Value) -> Result<Value, AppError> {
        self.service
            .as_mut()
            .expect("pooled worker active")
            .handle(method, params)
    }
}

impl Drop for PooledWorker {
    fn drop(&mut self) {
        if let Some(svc) = self.service.take() {
            let mut guard = self.pool.lock().unwrap_or_else(|e| e.into_inner());
            if guard.len() < MAX_POOLED_WORKERS {
                guard.push(svc);
            }
        }
    }
}

impl CoreHandle {
    pub fn open(root: &Path) -> Result<Self, AppError> {
        Self::open_with_mode(root, OpenMode::Desktop)
    }

    pub fn open_with_mode(root: &Path, mode: OpenMode) -> Result<Self, AppError> {
        let service = Service::open_with_mode(root, mode)?;
        let shared = service.shared();
        Ok(Self {
            shared,
            pool: Arc::new(Mutex::new(vec![service])),
        })
    }

    pub fn session(&self) -> &str {
        &self.shared.session
    }

    pub fn root(&self) -> &Path {
        &self.shared.root
    }

    pub fn git_executable(&self) -> Option<PathBuf> {
        self.shared.git_executable()
    }

    fn checkout(&self) -> Result<PooledWorker, AppError> {
        let existing = {
            let mut guard = self.pool.lock().unwrap_or_else(|e| e.into_inner());
            guard.pop()
        };
        let service = match existing {
            Some(svc) => svc,
            None => Service::from_shared(Arc::clone(&self.shared))?,
        };
        Ok(PooledWorker {
            service: Some(service),
            pool: Arc::clone(&self.pool),
        })
    }

    pub fn call_sync(&self, method: &str, params: Value) -> Result<Value, AppError> {
        let mut worker = self.checkout()?;
        worker.handle(method, params)
    }

    pub async fn call(&self, method: impl Into<String>, params: Value) -> Result<Value, AppError> {
        let handle = self.clone();
        let method = method.into();
        tokio::task::spawn_blocking(move || {
            let mut worker = handle.checkout()?;
            worker.handle(&method, params)
        })
        .await
        .map_err(|_| AppError::i18n("INTERNAL_ERROR", "core.taskPanicked", "核心任务异常终止"))?
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[tokio::test]
    async fn core_handle_serves_concurrent_calls_and_propagates_git_configure() {
        let dir = tempfile::tempdir().unwrap();
        let handle = CoreHandle::open(&dir.path().join("data")).unwrap();

        // 并发调用应通过多工作连接同时完成而不报锁异常。
        let mut tasks = Vec::new();
        for i in 0..8 {
            let h = handle.clone();
            tasks.push(tokio::spawn(async move {
                h.call(
                    "settings.set",
                    json!({ "key": format!("k{i}"), "value": i }),
                )
                .await
                .unwrap();
                h.call("app.capabilities", json!({})).await.unwrap()
            }));
        }
        for t in tasks {
            let cap = t.await.unwrap();
            assert!(cap.get("version").is_some());
        }

        // git.configure 修改应即时反映到 CoreHandle::git_executable()。
        let _ = handle
            .call(
                "git.configure",
                json!({ "path": "/nonexistent-collate-git-test" }),
            )
            .await
            .unwrap();
        assert!(handle.git_executable().is_none());
    }
}
