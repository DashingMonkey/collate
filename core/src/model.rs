use serde::{Deserialize, Serialize};
use ts_rs::TS;

fn default_workspace_origin() -> String {
    "user".to_string()
}

#[derive(Debug, Clone, Serialize, Deserialize, TS)]
#[serde(rename_all = "camelCase")]
#[ts(export, export_to = "../../shared/generated/")]
pub struct Workspace {
    pub id: String,
    pub display_name: String,
    pub root_display_path: String,
    pub availability: String,
    pub repository_ids: Vec<String>,
    pub created_at: String,
    pub forgotten: bool,
    #[serde(default = "default_workspace_origin")]
    pub origin: String,
}
#[derive(Debug, Clone, Serialize, Deserialize, TS)]
#[serde(rename_all = "camelCase")]
#[ts(export, export_to = "../../shared/generated/")]
pub struct Repository {
    pub id: String,
    pub display_name: String,
    pub root_display_path: String,
    pub common_directory_identity: String,
    pub object_format: String,
    pub unsupported_features: Vec<String>,
}
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, TS)]
#[serde(rename_all = "camelCase")]
#[ts(export, export_to = "../../shared/generated/")]
pub struct ExpectedState {
    pub head_oid: Option<String>,
    pub index_tree_oid: Option<String>,
    pub branch_ref: Option<String>,
    pub fingerprint: String,
}
#[derive(Debug, Clone, Serialize, Deserialize, TS)]
#[serde(rename_all = "camelCase")]
#[ts(export, export_to = "../../shared/generated/")]
pub struct ChangeEntry {
    pub path_key: String,
    pub display_path: String,
    pub old_path_key: Option<String>,
    pub old_display_path: Option<String>,
    pub index_status: String,
    pub worktree_status: String,
    pub conflict: bool,
    pub head_mode: String,
    pub index_mode: String,
}
#[derive(Debug, Clone, Serialize, Deserialize, TS)]
#[serde(rename_all = "camelCase")]
#[ts(export, export_to = "../../shared/generated/")]
pub struct Upstream {
    pub remote: String,
    pub target_ref: String,
    pub ahead: i32,
    pub behind: i32,
}
#[derive(Debug, Clone, Serialize, Deserialize, TS)]
#[serde(rename_all = "camelCase")]
#[ts(export, export_to = "../../shared/generated/")]
pub struct RepositoryStatus {
    pub repo_id: String,
    pub revision: u32,
    pub core_session_id: String,
    pub branch_name: String,
    pub expected: ExpectedState,
    pub index_conflict: bool,
    pub upstream: Option<Upstream>,
    pub entries: Vec<ChangeEntry>,
}
#[derive(Debug, Clone, Serialize, Deserialize, TS)]
#[serde(rename_all = "camelCase")]
#[ts(export, export_to = "../../shared/generated/")]
pub struct Content {
    pub kind: String,
    pub blob_id: Option<String>,
    pub git_oid: Option<String>,
    pub byte_length: u32,
    pub binary: bool,
    pub mode: String,
    pub text: Option<String>,
    pub truncated: bool,
}
impl Content {
    pub fn absent() -> Self {
        Self {
            kind: "absent".into(),
            blob_id: None,
            git_oid: None,
            byte_length: 0,
            binary: false,
            mode: "000000".into(),
            text: None,
            truncated: false,
        }
    }
}
#[derive(Debug, Clone, Serialize, Deserialize, TS)]
#[serde(rename_all = "camelCase")]
#[ts(export, export_to = "../../shared/generated/")]
pub struct SnapshotFile {
    pub path_key: String,
    pub display_path: String,
    pub old_path_key: Option<String>,
    pub old_display_path: Option<String>,
    pub change: String,
    pub before: Content,
    pub after: Content,
}
#[derive(Debug, Clone, Serialize, Deserialize, TS)]
#[serde(rename_all = "camelCase")]
#[ts(export, export_to = "../../shared/generated/")]
pub struct Snapshot {
    pub id: String,
    pub repo_id: String,
    pub repository_display_name: String,
    pub head_oid: Option<String>,
    pub index_tree_oid: String,
    pub branch_ref: Option<String>,
    pub object_format: String,
    pub captured_at: String,
    pub files: Vec<SnapshotFile>,
    pub completeness: String,
    pub limitations: Vec<String>,
    #[serde(default)]
    pub target_kind: Option<String>,
    #[serde(default)]
    pub commit_oid: Option<String>,
    #[serde(default)]
    pub commit_subject: Option<String>,
    #[serde(default)]
    pub base_ref: Option<String>,
    #[serde(default)]
    pub merge_base_oid: Option<String>,
}
#[derive(Debug, Clone, Serialize, Deserialize, TS)]
#[serde(rename_all = "camelCase")]
#[ts(export, export_to = "../../shared/generated/")]
pub struct Diff {
    pub before: Content,
    pub after: Content,
    pub path: String,
    pub old_path: Option<String>,
}
#[derive(Debug, Clone, Serialize, Deserialize, TS)]
#[serde(rename_all = "camelCase")]
#[ts(export, export_to = "../../shared/generated/")]
pub struct HistoryCommit {
    pub oid: String,
    pub parents: Vec<String>,
    pub subject: String,
    pub author: String,
    pub time: String,
    pub refs: String,
}
#[derive(Debug, Clone, Serialize, Deserialize, TS)]
#[serde(rename_all = "camelCase")]
#[ts(export, export_to = "../../shared/generated/")]
pub struct CommitDetail {
    pub oid: String,
    pub author: String,
    pub email: String,
    pub time: String,
    pub subject: String,
    pub message: String,
    pub stat: String,
    pub parents: Vec<String>,
    pub refs: String,
}
#[derive(Debug, Clone, Serialize, Deserialize, TS)]
#[serde(rename_all = "camelCase")]
#[ts(export, export_to = "../../shared/generated/")]
pub struct HistoryPage {
    pub commits: Vec<HistoryCommit>,
    pub next_cursor: Option<String>,
    pub generation: u32,
}
#[derive(Debug, Clone, Serialize, Deserialize, TS)]
#[serde(rename_all = "camelCase")]
#[ts(export, export_to = "../../shared/generated/")]
pub struct FileNode {
    pub path_key: String,
    pub name: String,
    pub display_path: String,
    pub directory: bool,
    pub symlink: bool,
    pub ignored: bool,
}
#[derive(Debug, Clone, Serialize, Deserialize, TS)]
#[serde(rename_all = "camelCase")]
#[ts(export, export_to = "../../shared/generated/")]
pub struct MessageDraft {
    pub id: String,
    pub repo_id: String,
    pub snapshot_id: String,
    pub rule_version_id: String,
    pub text: String,
    pub edit_version: u32,
}
#[derive(Debug, Clone, Serialize, Deserialize, TS)]
#[serde(rename_all = "camelCase")]
#[ts(export, export_to = "../../shared/generated/")]
pub struct Rule {
    pub id: String,
    pub repo_id: Option<String>,
    pub kind: String,
    pub binding_version: u32,
    pub content: serde_json::Value,
    pub inherited: bool,
}
#[derive(Debug, Clone, Serialize, Deserialize, TS)]
#[serde(rename_all = "camelCase")]
#[ts(export, export_to = "../../shared/generated/")]
pub struct DirectoryEntry {
    pub path: String,
    pub file_count: u32,
}
#[derive(Debug, Clone, Serialize, Deserialize, TS)]
#[serde(rename_all = "camelCase")]
#[ts(export, export_to = "../../shared/generated/")]
pub struct RepositoryTree {
    pub repo_id: String,
    pub source: String,
    pub head_oid: Option<String>,
    pub total_files: u32,
    pub excluded_count: u32,
    #[serde(default)]
    pub truncated: bool,
    pub directories: Vec<DirectoryEntry>,
}
#[derive(Debug, Clone, Serialize, Deserialize, TS)]
#[serde(rename_all = "camelCase")]
#[ts(export, export_to = "../../shared/generated/")]
pub struct GitOperation {
    pub id: String,
    pub repo_id: String,
    pub kind: String,
    pub state: String,
    pub actual_commit_oid: Option<String>,
    pub actual_tree_oid: Option<String>,
    pub actual_message: Option<String>,
    pub remote_name: Option<String>,
    pub target_ref: Option<String>,
    pub error: Option<crate::error::AppError>,
    pub updated_at: String,
}
