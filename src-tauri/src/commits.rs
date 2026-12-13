use chrono::Utc;
use collate_core::error::AppError;
use collate_engine::{core_bridge::CoreHandle, i18n::collate_error};
use serde_json::{Value, json};
use uuid::Uuid;

fn rejected_before_commit(repo_id: &str, op_id: &str, error: AppError) -> Value {
    json!({
        "id": op_id,
        "repoId": repo_id,
        "kind": "commit",
        "state": "rejected_before_commit",
        "actualCommitOid": null,
        "actualTreeOid": null,
        "actualMessage": null,
        "remoteName": null,
        "targetRef": null,
        "error": error,
        "updatedAt": Utc::now().to_rfc3339(),
    })
}

fn outcome_unknown(repo_id: &str, op_id: &str, error: AppError) -> Value {
    json!({
        "id": op_id,
        "repoId": repo_id,
        "kind": "commit",
        "state": "commit_outcome_unknown",
        "actualCommitOid": null,
        "actualTreeOid": null,
        "actualMessage": null,
        "remoteName": null,
        "targetRef": null,
        "error": error,
        "updatedAt": Utc::now().to_rfc3339(),
    })
}

enum PreparedEntry {
    Ready {
        plan_id: String,
        operation_id: String,
        repo_id: String,
    },
    Failed(Value),
}

/// 批量提交：先为所有目标仓库冻结计划（校验草稿版本、固定快照），再按序逐一执行；
/// 任何失败保留已提交结果，绝不自动回滚或重放。
pub async fn submit_commits<F>(
    core: &CoreHandle,
    params: &Value,
    mut on_invalidated: F,
) -> Result<Value, AppError>
where
    F: FnMut(&str),
{
    let workspace_id = params
        .get("workspaceId")
        .and_then(Value::as_str)
        .ok_or_else(|| collate_error("INVALID_ARGUMENT", "generic.invalidArgument", &[]))?;
    let push = params
        .get("push")
        .and_then(Value::as_bool)
        .ok_or_else(|| collate_error("INVALID_ARGUMENT", "generic.invalidArgument", &[]))?;
    let repos = params
        .get("repositories")
        .and_then(Value::as_array)
        .filter(|a| !a.is_empty() && a.len() <= 100)
        .ok_or_else(|| collate_error("INVALID_ARGUMENT", "generic.invalidArgument", &[]))?;

    let mut prepared = Vec::with_capacity(repos.len());
    for target in repos {
        let repo_id = target
            .get("repoId")
            .and_then(Value::as_str)
            .ok_or_else(|| collate_error("INVALID_ARGUMENT", "generic.invalidArgument", &[]))?;
        let draft_version = target
            .get("draftVersion")
            .and_then(Value::as_u64)
            .filter(|v| *v >= 1)
            .ok_or_else(|| collate_error("INVALID_ARGUMENT", "generic.invalidArgument", &[]))?;
        let operation_id = Uuid::new_v4().to_string();

        let prep: Result<String, AppError> = async {
            let snapshots = core
                .call(
                    "snapshot.captureBatch",
                    json!({
                        "workspaceId": workspace_id,
                        "repositories": [{ "repoId": repo_id }],
                    }),
                )
                .await?;
            let snapshot_id = snapshots
                .as_array()
                .and_then(|a| a.first())
                .and_then(|s| s.get("id"))
                .and_then(Value::as_str)
                .ok_or_else(|| collate_error("INTERNAL_ERROR", "generic.operationFailed", &[]))?
                .to_string();
            let draft = core
                .call("messages.getDraft", json!({ "repoId": repo_id }))
                .await?;
            let actual_version = draft.get("editVersion").and_then(Value::as_u64);
            if draft.is_null() || actual_version != Some(draft_version) {
                return Err(collate_error(
                    "STATE_CHANGED",
                    "messages.draftChangedRetry",
                    &[],
                ));
            }
            let text = draft.get("text").and_then(Value::as_str).unwrap_or("");
            let saved = core
                .call(
                    "messages.saveDraft",
                    json!({
                        "repoId": repo_id,
                        "snapshotId": snapshot_id,
                        "text": text,
                        "expectedEditVersion": draft_version,
                    }),
                )
                .await?;
            let saved_ver = saved
                .get("editVersion")
                .and_then(Value::as_u64)
                .ok_or_else(|| collate_error("INTERNAL_ERROR", "generic.operationFailed", &[]))?;
            let plan = core
                .call(
                    "commits.prepare",
                    json!({
                        "repoId": repo_id,
                        "snapshotId": snapshot_id,
                        "draftVersion": saved_ver,
                        "push": push,
                    }),
                )
                .await?;
            plan.get("id")
                .and_then(Value::as_str)
                .map(String::from)
                .ok_or_else(|| collate_error("INTERNAL_ERROR", "generic.operationFailed", &[]))
        }
        .await;

        match prep {
            Ok(plan_id) => prepared.push(PreparedEntry::Ready {
                plan_id,
                operation_id,
                repo_id: repo_id.to_string(),
            }),
            Err(err) => prepared.push(PreparedEntry::Failed(rejected_before_commit(
                repo_id,
                &operation_id,
                err,
            ))),
        }
    }

    let mut results = Vec::with_capacity(prepared.len());
    for entry in prepared {
        match entry {
            PreparedEntry::Ready {
                plan_id,
                operation_id,
                repo_id,
            } => {
                let res = core
                    .call(
                        "commits.execute",
                        json!({
                            "planId": plan_id,
                            "operationId": operation_id,
                        }),
                    )
                    .await;
                match res {
                    Ok(op) => results.push(op),
                    Err(err) => results.push(outcome_unknown(&repo_id, &operation_id, err)),
                }
            }
            PreparedEntry::Failed(op) => results.push(op),
        }
        on_invalidated(workspace_id);
    }
    Ok(Value::Array(results))
}
