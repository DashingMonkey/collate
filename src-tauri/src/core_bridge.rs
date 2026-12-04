use collate_core::{error::AppError, service::Service};
use serde_json::Value;
use std::{
    path::Path,
    sync::{Arc, Mutex},
};

/// 进程内共享的 Rust Core 句柄：串行访问 SQLite 与 Git 状态，
/// 并通过 `spawn_blocking` 隔离阻塞 I/O，避免卡住 Tokio 与 UI 主线程。
#[derive(Clone)]
pub struct CoreHandle {
    service: Arc<Mutex<Service>>,
}

impl CoreHandle {
    pub fn open(root: &Path) -> Result<Self, AppError> {
        let service = Service::open(root)?;
        Ok(Self {
            service: Arc::new(Mutex::new(service)),
        })
    }

    pub fn call_sync(&self, method: &str, params: Value) -> Result<Value, AppError> {
        let mut guard = self
            .service
            .lock()
            .map_err(|_| AppError::i18n("INTERNAL_ERROR", "core.lockPoisoned", "核心状态锁异常"))?;
        guard.handle(method, params)
    }

    pub async fn call(&self, method: impl Into<String>, params: Value) -> Result<Value, AppError> {
        let service = Arc::clone(&self.service);
        let method = method.into();
        tokio::task::spawn_blocking(move || {
            let mut guard = service.lock().map_err(|_| {
                AppError::i18n("INTERNAL_ERROR", "core.lockPoisoned", "核心状态锁异常")
            })?;
            guard.handle(&method, params)
        })
        .await
        .map_err(|_| AppError::i18n("INTERNAL_ERROR", "core.taskPanicked", "核心任务异常终止"))?
    }
}
