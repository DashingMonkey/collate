use serde::{Deserialize, Serialize};
use std::collections::BTreeMap;
use ts_rs::TS;

#[derive(Debug, Clone, Serialize, Deserialize, TS)]
#[serde(rename_all = "camelCase")]
#[ts(export, export_to = "../../shared/generated/")]
pub struct AppError {
    pub code: String,
    pub message: String,
    pub retry: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[ts(optional)]
    pub i18n_key: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[ts(optional)]
    pub params: Option<Box<BTreeMap<String, String>>>,
}
pub type Result<T> = std::result::Result<T, AppError>;
impl AppError {
    pub fn new(code: &str, message: impl Into<String>) -> Self {
        Self {
            code: code.into(),
            message: message.into(),
            retry: "after-user-action".into(),
            i18n_key: None,
            params: None,
        }
    }
    pub fn i18n(code: &str, i18n_key: &str, message: impl Into<String>) -> Self {
        Self {
            code: code.into(),
            message: message.into(),
            retry: "after-user-action".into(),
            i18n_key: Some(i18n_key.into()),
            params: None,
        }
    }
    pub fn with_params(
        mut self,
        entries: impl IntoIterator<Item = (&'static str, impl Into<String>)>,
    ) -> Self {
        let map: BTreeMap<String, String> = entries
            .into_iter()
            .map(|(k, v)| (k.to_string(), v.into()))
            .collect();
        if !map.is_empty() {
            self.params = Some(Box::new(map));
        }
        self
    }
}
impl std::fmt::Display for AppError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "{}: {}", self.code, self.message)
    }
}
impl std::error::Error for AppError {}
impl From<std::io::Error> for AppError {
    fn from(e: std::io::Error) -> Self {
        Self::new("IO_ERROR", e.to_string())
    }
}
impl From<rusqlite::Error> for AppError {
    fn from(e: rusqlite::Error) -> Self {
        Self::new("STORAGE_ERROR", e.to_string())
    }
}
impl From<serde_json::Error> for AppError {
    fn from(e: serde_json::Error) -> Self {
        Self::new("INVALID_ARGUMENT", e.to_string())
    }
}
pub fn invalid(message: impl Into<String>) -> AppError {
    AppError::new("INVALID_ARGUMENT", message)
}
pub fn invalid_i18n(i18n_key: &str, message: impl Into<String>) -> AppError {
    AppError::i18n("INVALID_ARGUMENT", i18n_key, message)
}
