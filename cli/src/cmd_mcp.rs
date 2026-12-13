use crate::{
    cmd_trust::is_repo_trusted,
    format::select_blocking,
    hook_state::{
        SharedPassEntry, build_file_hash_map, compute_content_hash, record_shared_pass,
        scan_worktree_baseline,
    },
    runtime::{CliRuntime, ResolvedWorkspaceRepo, resolve_target_dir},
};
use clap::Args;
use collate_engine::{
    config::{
        CliConfigOverrides, ReviewDepth, load_repo_config, load_user_config,
        resolve_effective_config,
    },
    executor::{HeadlessReviewRequest, ReportSavePolicy},
    findings::FailOnThreshold,
};
use rmcp::{
    ErrorData as McpError, ServerHandler, ServiceExt,
    model::{
        CallToolRequestParams, CallToolResponse, CallToolResult, ContentBlock, Implementation,
        JsonObject, ListToolsResult, PaginatedRequestParams, ProgressNotificationParam,
        ServerCapabilities, ServerConfig, Tool, ToolAnnotations,
    },
    service::{RequestContext, RoleServer},
    transport::stdio,
};
use serde_json::{Map, Value, json};
use std::{
    collections::{BTreeMap, HashMap},
    path::{Path, PathBuf},
    sync::{Arc, Mutex},
    time::Duration,
};
use uuid::Uuid;

const MAX_MCP_MARKDOWN_CHUNK_BYTES: usize = 48 * 1024;
const MAX_TRACKED_ASYNC_RUNS: usize = 64;
type ProgressCallback<'a> = &'a (dyn Fn(f64, &str) + Send + Sync);

#[derive(Debug, Clone)]
struct UncommittedPassBasis {
    head_oid: String,
    content_hash: String,
    file_hashes: BTreeMap<String, String>,
}

fn capture_uncommitted_pass_basis(
    runtime: &CliRuntime,
    repo_root: &Path,
    include_untracked: bool,
) -> Option<UncommittedPassBasis> {
    let git = runtime.locate_git().ok()?;
    let baseline = scan_worktree_baseline(repo_root, &git, include_untracked).ok()?;
    let head = git.head(repo_root);
    let all_paths: Vec<String> = baseline.keys().cloned().collect();
    let content_hash = compute_content_hash(head.as_deref(), &all_paths, &baseline);
    let file_hashes = build_file_hash_map(&all_paths, &baseline);
    Some(UncommittedPassBasis {
        head_oid: head.unwrap_or_else(|| "UNBORN".to_string()),
        content_hash,
        file_hashes,
    })
}

#[allow(clippy::too_many_arguments)]
fn record_mcp_uncommitted_pass(
    data_root: &Path,
    common_dir_identity: &str,
    basis: UncommittedPassBasis,
    depth: ReviewDepth,
    fail_on: FailOnThreshold,
    min_confidence: u8,
    profile: String,
    model: String,
    skill: String,
) {
    let _ = record_shared_pass(
        data_root,
        common_dir_identity,
        SharedPassEntry {
            content_hash: basis.content_hash,
            head_oid: basis.head_oid,
            file_hashes: basis.file_hashes,
            depth,
            fail_on,
            min_confidence,
            profile,
            model,
            skill,
            paths_subset_hash: "*".to_string(),
            created_at: chrono::Utc::now().to_rfc3339(),
        },
    );
}

#[derive(Debug, Clone)]
struct AsyncRunRecord {
    common_dir_identity: String,
    state: &'static str, // "running" | "completed" | "failed"
    summary: Option<String>,
    report_id: Option<String>,
    error: Option<Value>,
    structured_parse_failed: bool,
    empty: bool,
    created_at: String,
}

#[derive(Debug, Args)]
pub struct McpArgs {
    /// Lock MCP server scope to this repository (defaults to current working directory)
    #[arg(long)]
    pub repo: Option<PathBuf>,

    /// Allow querying historical reports across all workspaces/repositories
    #[arg(long)]
    pub allow_all_repos: bool,
}

#[derive(Clone)]
pub struct CollateMcpServer {
    runtime: Arc<CliRuntime>,
    locked_repo: Option<ResolvedWorkspaceRepo>,
    allow_all_repos: bool,
    async_runs: Arc<Mutex<HashMap<String, AsyncRunRecord>>>,
}

impl CollateMcpServer {
    pub async fn new(
        runtime: Arc<CliRuntime>,
        repo_path: Option<PathBuf>,
        allow_all_repos: bool,
    ) -> Result<Self, String> {
        let locked_repo = if allow_all_repos {
            let target = resolve_target_dir(repo_path.as_deref());
            runtime.resolve_repo_for_path(&target).await.ok()
        } else {
            let target = resolve_target_dir(repo_path.as_deref());
            match runtime.resolve_repo_for_path(&target).await {
                Ok(r) => Some(r),
                Err(e) => {
                    tracing::warn!("MCP started outside a Git repository: {}", e.message);
                    None
                }
            }
        };
        Ok(Self {
            runtime,
            locked_repo,
            allow_all_repos,
            async_runs: Arc::new(Mutex::new(HashMap::new())),
        })
    }

    pub fn tool_definitions() -> Vec<Tool> {
        let mut t1 = Tool::new(
            "review_changes",
            "Trigger a read-only Collate code review on uncommitted, staged, commit, or branch-range changes and return structured findings. Use async_mode=true for large diffs or deep reviews.",
            schema_obj(json!({
                "type": "object",
                "properties": {
                    "scope": {
                        "type": "string",
                        "enum": ["uncommitted", "staged", "commit"],
                        "default": "uncommitted",
                        "description": "Git change scope to review."
                    },
                    "base": {
                        "type": "string",
                        "description": "Base ref (e.g. origin/main) for three-dot merge-base range review; overrides scope."
                    },
                    "rev": {
                        "type": "string",
                        "description": "Commit OID or ref when scope=\"commit\" (defaults to HEAD)."
                    },
                    "include_untracked": {
                        "type": "boolean",
                        "default": true,
                        "description": "Include untracked files in uncommitted review."
                    },
                    "mode": {
                        "type": "string",
                        "enum": ["fast", "deep"],
                        "default": "fast",
                        "description": "Review depth: fast (quick gate) or deep (full Markdown + Mermaid)."
                    },
                    "fail_on": {
                        "type": "string",
                        "enum": ["critical", "high", "medium", "low", "none"],
                        "default": "high"
                    },
                    "min_confidence": {
                        "type": "integer",
                        "minimum": 0,
                        "maximum": 100,
                        "default": 80
                    },
                    "intent": {
                        "type": "string",
                        "description": "Optional context describing the change intent."
                    },
                    "async_mode": {
                        "type": "boolean",
                        "default": false,
                        "description": "Run asynchronously and return reviewId immediately for polling via get_review_status."
                    }
                },
                "additionalProperties": false
            })),
        );
        t1.annotations = Some(
            ToolAnnotations::with_title("Review Changes")
                .read_only(true)
                .destructive(false)
                .open_world(true),
        );

        let mut t2 = Tool::new(
            "get_review_status",
            "Query the live state, progress, and completed structured findings of a Collate review session by reviewId.",
            schema_obj(json!({
                "type": "object",
                "properties": {
                    "review_id": {
                        "type": "string",
                        "description": "Review session UUID returned by review_changes."
                    }
                },
                "required": ["review_id"],
                "additionalProperties": false
            })),
        );
        t2.annotations = Some(
            ToolAnnotations::with_title("Get Review Status")
                .read_only(true)
                .idempotent(true)
                .destructive(false)
                .open_world(false),
        );

        let mut t3 = Tool::new(
            "list_reviews",
            "List recent archived Collate review reports for the authorized repository.",
            schema_obj(json!({
                "type": "object",
                "properties": {
                    "limit": {
                        "type": "integer",
                        "minimum": 1,
                        "maximum": 50,
                        "default": 10
                    },
                    "mode": {
                        "type": "string",
                        "enum": ["fast", "deep"],
                        "description": "Optional filter by review depth."
                    },
                    "include_hook": {
                        "type": "boolean",
                        "default": false,
                        "description": "Include automatic Agent Hook reports."
                    }
                },
                "additionalProperties": false
            })),
        );
        t3.annotations = Some(
            ToolAnnotations::with_title("List Reviews")
                .read_only(true)
                .idempotent(true)
                .destructive(false)
                .open_world(false),
        );

        let mut t4 = Tool::new(
            "get_review_report",
            "Read a saved Collate review report by reportId or reviewId. Defaults to compact structured findings; pass format=\"markdown\" (with optional offset/limit) for full Markdown.",
            schema_obj(json!({
                "type": "object",
                "properties": {
                    "id": {
                        "type": "string",
                        "description": "reportId or reviewId."
                    },
                    "format": {
                        "type": "string",
                        "enum": ["findings", "markdown"],
                        "default": "findings"
                    },
                    "offset": {
                        "type": "integer",
                        "minimum": 0,
                        "default": 0,
                        "description": "Byte offset for paged markdown reading."
                    },
                    "limit": {
                        "type": "integer",
                        "minimum": 1024,
                        "maximum": 49152,
                        "default": 49152,
                        "description": "Maximum bytes to return for markdown format (max 48 KiB)."
                    }
                },
                "required": ["id"],
                "additionalProperties": false
            })),
        );
        t4.annotations = Some(
            ToolAnnotations::with_title("Get Review Report")
                .read_only(true)
                .idempotent(true)
                .destructive(false)
                .open_world(false),
        );

        vec![t1, t2, t3, t4]
    }

    fn ensure_repo_identities_authorized(&self, repo_identities: &[String]) -> Result<(), String> {
        if self.allow_all_repos {
            return Ok(());
        }
        let Some(ref locked) = self.locked_repo else {
            return Err(
                "MCP server is not bound to any repository. Start with --repo <PATH> or --allow-all-repos."
                    .to_string(),
            );
        };
        if !repo_identities.is_empty()
            && repo_identities
                .iter()
                .all(|ident| ident == &locked.common_dir_identity)
        {
            Ok(())
        } else {
            Err("Access denied: requested review/report belongs to a different repository outside this MCP server's authorized scope.".to_string())
        }
    }

    fn extract_repo_identities(val: &Value) -> Vec<String> {
        val.get("repositoryIdentities")
            .and_then(Value::as_array)
            .map(|arr| {
                arr.iter()
                    .filter_map(Value::as_str)
                    .map(String::from)
                    .collect()
            })
            .unwrap_or_default()
    }

    pub async fn dispatch_tool(
        &self,
        name: &str,
        args: &Map<String, Value>,
        progress_cb: Option<ProgressCallback<'_>>,
    ) -> CallToolResult {
        let res = match name {
            "review_changes" => self.tool_review_changes(args, progress_cb).await,
            "get_review_status" => self.tool_get_review_status(args).await,
            "list_reviews" => self.tool_list_reviews(args).await,
            "get_review_report" => self.tool_get_review_report(args).await,
            other => Err(format!("Unknown tool: {other}")),
        };
        match res {
            Ok(payload) => CallToolResult::success(vec![ContentBlock::text(
                serde_json::to_string_pretty(&payload).unwrap_or_else(|_| "{}".into()),
            )]),
            Err(msg) => CallToolResult::error(vec![ContentBlock::text(msg)]),
        }
    }

    async fn tool_review_changes(
        &self,
        args: &Map<String, Value>,
        progress_cb: Option<ProgressCallback<'_>>,
    ) -> Result<Value, String> {
        let Some(ref locked) = self.locked_repo else {
            return Err("No Git repository found at MCP startup path. Pass --repo <PATH>.".into());
        };
        let scope = args
            .get("scope")
            .and_then(Value::as_str)
            .unwrap_or("uncommitted")
            .trim()
            .to_ascii_lowercase();
        let base_ref = args
            .get("base")
            .and_then(Value::as_str)
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .map(String::from);
        let rev = args
            .get("rev")
            .and_then(Value::as_str)
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .map(String::from);
        let include_untracked = args
            .get("include_untracked")
            .and_then(Value::as_bool)
            .unwrap_or(true);
        let depth = args
            .get("mode")
            .and_then(Value::as_str)
            .and_then(ReviewDepth::parse)
            .unwrap_or(ReviewDepth::Fast);
        let fail_on = args
            .get("fail_on")
            .and_then(Value::as_str)
            .and_then(FailOnThreshold::parse)
            .unwrap_or(FailOnThreshold::High);
        let min_confidence = args
            .get("min_confidence")
            .and_then(Value::as_u64)
            .map(|n| n.min(100) as u8)
            .unwrap_or(80);
        let intent = args
            .get("intent")
            .and_then(Value::as_str)
            .unwrap_or("")
            .to_string();
        let async_mode = args
            .get("async_mode")
            .and_then(Value::as_bool)
            .unwrap_or(false);

        let trusted = is_repo_trusted(&self.runtime, &locked.common_dir_identity).await;
        let user_cfg = load_user_config();
        let repo_cfg = load_repo_config(&locked.repo_root);
        let eff = resolve_effective_config(
            false,
            trusted,
            &CliConfigOverrides {
                mode: Some(depth),
                fail_on: Some(fail_on),
                min_confidence: Some(min_confidence),
                ..CliConfigOverrides::default()
            },
            &user_cfg,
            &repo_cfg,
        );

        if !matches!(scope.as_str(), "uncommitted" | "staged" | "commit") {
            return Err(format!(
                "Invalid scope \"{scope}\": expected one of \"uncommitted\", \"staged\", \"commit\"."
            ));
        }

        let (scope_label, repo_spec) = if let Some(ref base) = base_ref {
            (
                format!("range:{base}"),
                json!({
                    "repoId": locked.repo_id,
                    "targetKind": "range",
                    "baseRef": base,
                    "includeWorking": false,
                    "includeUntracked": include_untracked,
                    "exclusions": eff.extra_exclusions,
                }),
            )
        } else if scope == "staged" {
            (
                "staged".to_string(),
                json!({
                    "repoId": locked.repo_id,
                    "exclusions": eff.extra_exclusions,
                }),
            )
        } else if scope == "commit" {
            let git = self.runtime.locate_git().map_err(|e| e.message)?;
            let rev_expr = rev.as_deref().unwrap_or("HEAD");
            let commit_oid = git
                .resolve_commit_oid(&locked.repo_root, rev_expr)
                .map_err(|e| format!("Failed to resolve commit {rev_expr}: {}", e.message))?;
            (
                format!("commit:{}", &commit_oid[..commit_oid.len().min(8)]),
                json!({
                    "repoId": locked.repo_id,
                    "targetKind": "commit",
                    "commitOid": commit_oid,
                    "exclusions": eff.extra_exclusions,
                }),
            )
        } else {
            (
                "uncommitted".to_string(),
                json!({
                    "repoId": locked.repo_id,
                    "targetKind": "working-tree",
                    "includeUntracked": include_untracked,
                    "exclusions": eff.extra_exclusions,
                }),
            )
        };

        if let Some(cb) = progress_cb {
            cb(0.1, "Starting Collate review");
        }

        // 在启动审查前采样未提交工作区基线，避免异步或长耗时审查期间的并发编辑被错误写入 PASS 缓存。
        let uncommitted_pass_basis = if scope_label == "uncommitted" {
            capture_uncommitted_pass_basis(&self.runtime, &locked.repo_root, include_untracked)
        } else {
            None
        };

        if async_mode {
            let review_id = Uuid::new_v4().to_string();
            let created_at = chrono::Utc::now().to_rfc3339();
            // 在返回 reviewId 之前先登记内存状态表，消除立即轮询 get_review_status 的 NOT_FOUND 竞态，
            // 并确保前置校验/快照失败时错误可被确定地查询到。
            {
                let mut map = self.async_runs.lock().unwrap_or_else(|e| e.into_inner());
                if map.len() >= MAX_TRACKED_ASYNC_RUNS
                    && let Some(oldest_key) = map
                        .iter()
                        .filter(|(_, r)| r.state != "running")
                        .min_by(|a, b| a.1.created_at.cmp(&b.1.created_at))
                        .map(|(k, _)| k.clone())
                {
                    map.remove(&oldest_key);
                }
                map.insert(
                    review_id.clone(),
                    AsyncRunRecord {
                        common_dir_identity: locked.common_dir_identity.clone(),
                        state: "running",
                        summary: None,
                        report_id: None,
                        error: None,
                        structured_parse_failed: false,
                        empty: false,
                        created_at,
                    },
                );
            }

            let runtime_bg = Arc::clone(&self.runtime);
            let async_runs_bg = Arc::clone(&self.async_runs);
            let ws_id = locked.workspace_id.clone();
            let common_dir_identity_bg = locked.common_dir_identity.clone();
            let review_id_bg = review_id.clone();
            let extra_excl = eff.extra_exclusions.clone();
            let profile_sel = eff.profile.clone();
            let model_ov = eff.model.clone();
            let skill_id = eff.skill.clone();
            let skill_key_bg = eff.skill.clone().unwrap_or_default();
            let eff_fail_on = eff.fail_on;
            let eff_min_confidence = eff.min_confidence;
            let timeout = eff.timeout_seconds.map(Duration::from_secs);
            tokio::spawn(async move {
                let res = runtime_bg
                    .executor
                    .run_review_headless(HeadlessReviewRequest {
                        workspace_id: ws_id,
                        repositories: vec![repo_spec],
                        intent,
                        profile_selector: profile_sel,
                        model_override: model_ov,
                        skill_id,
                        depth,
                        trigger: "mcp".to_string(),
                        save_policy: ReportSavePolicy::Always,
                        extra_exclusions: extra_excl,
                        timeout,
                        persist_progress: true,
                        existing_review_id: Some(review_id_bg.clone()),
                        cancel: None,
                    })
                    .await;
                if let Ok(ref out) = res {
                    let blocking = select_blocking(out, eff_fail_on, eff_min_confidence, None);
                    let passed = blocking.is_empty() && !out.structured.structured_parse_failed;
                    let should_cache = passed
                        && !(eff_fail_on == FailOnThreshold::None
                            && !out.structured.findings.is_empty());
                    if should_cache && let Some(basis) = uncommitted_pass_basis {
                        record_mcp_uncommitted_pass(
                            &runtime_bg.data_root,
                            &common_dir_identity_bg,
                            basis,
                            depth,
                            eff_fail_on,
                            eff_min_confidence,
                            out.profile_id.clone(),
                            out.model.clone(),
                            skill_key_bg,
                        );
                    }
                }
                let mut map = async_runs_bg.lock().unwrap_or_else(|e| e.into_inner());
                if let Some(rec) = map.get_mut(&review_id_bg) {
                    match res {
                        Ok(out) => {
                            rec.state = "completed";
                            rec.report_id = out.report_id;
                            rec.summary = Some(out.structured.summary);
                            rec.structured_parse_failed = out.structured.structured_parse_failed;
                        }
                        Err(e)
                            if matches!(
                                e.code.as_str(),
                                "EMPTY_WORKING_TREE"
                                    | "EMPTY_INDEX"
                                    | "EMPTY_RANGE"
                                    | "EMPTY_COMMIT"
                            ) =>
                        {
                            rec.state = "completed";
                            rec.empty = true;
                            rec.summary = Some(e.message);
                        }
                        Err(e) => {
                            rec.state = "failed";
                            rec.error = Some(json!({
                                "code": e.code,
                                "message": e.message,
                            }));
                        }
                    }
                }
            });
            return Ok(json!({
                "reviewId": review_id,
                "state": "running",
                "async": true,
                "scope": scope_label,
                "mode": depth.as_str(),
                "hint": "Poll get_review_status(review_id) until state is completed or failed."
            }));
        }

        let outcome = match self
            .runtime
            .executor
            .run_review_headless(HeadlessReviewRequest {
                workspace_id: locked.workspace_id.clone(),
                repositories: vec![repo_spec],
                intent,
                profile_selector: eff.profile.clone(),
                model_override: eff.model.clone(),
                skill_id: eff.skill.clone(),
                depth,
                trigger: "mcp".to_string(),
                save_policy: ReportSavePolicy::Always,
                extra_exclusions: eff.extra_exclusions.clone(),
                timeout: eff.timeout_seconds.map(Duration::from_secs),
                persist_progress: true,
                existing_review_id: None,
                cancel: None,
            })
            .await
        {
            Ok(out) => out,
            Err(e)
                if matches!(
                    e.code.as_str(),
                    "EMPTY_WORKING_TREE" | "EMPTY_INDEX" | "EMPTY_RANGE" | "EMPTY_COMMIT"
                ) =>
            {
                return Ok(json!({
                    "scope": scope_label,
                    "passed": true,
                    "empty": true,
                    "summary": e.message,
                    "findings": [],
                    "blockingFindings": [],
                }));
            }
            Err(e) => return Err(format!("[{}] {}", e.code, e.message)),
        };

        if let Some(cb) = progress_cb {
            cb(1.0, "Review completed");
        }

        let blocking = select_blocking(&outcome, eff.fail_on, eff.min_confidence, None);
        let parse_failed = outcome.structured.structured_parse_failed;
        let passed = blocking.is_empty() && !parse_failed;

        // 仅在结构化解析成功且通过（且未在 fail_on=none 下忽略已检出缺陷）时写入共享 PASS 缓存，
        // 避免解析失败污染缓存并让 Stop Hook 按逐文件哈希精确命中。
        let should_cache = passed
            && !(eff.fail_on == FailOnThreshold::None && !outcome.structured.findings.is_empty());
        if should_cache && let Some(basis) = uncommitted_pass_basis {
            record_mcp_uncommitted_pass(
                &self.runtime.data_root,
                &locked.common_dir_identity,
                basis,
                depth,
                eff.fail_on,
                eff.min_confidence,
                outcome.profile_id.clone(),
                outcome.model.clone(),
                eff.skill.clone().unwrap_or_default(),
            );
        }

        Ok(json!({
            "reviewId": outcome.review_id,
            "reportId": outcome.report_id,
            "scope": scope_label,
            "mode": outcome.depth.as_str(),
            "model": outcome.model,
            "passed": passed,
            "structuredParseFailed": parse_failed,
            "summary": outcome.structured.summary,
            "severityCounts": outcome.structured.severity_counts,
            "findings": outcome.structured.findings,
            "blockingFindings": blocking,
            "toolCalls": outcome.tool_calls,
            "durationMs": outcome.duration_ms,
        }))
    }

    async fn tool_get_review_status(&self, args: &Map<String, Value>) -> Result<Value, String> {
        let review_id = args
            .get("review_id")
            .and_then(Value::as_str)
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .ok_or_else(|| "Missing required parameter: review_id".to_string())?;
        let tracked = self
            .async_runs
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .get(review_id)
            .cloned();
        let task = match self
            .runtime
            .core
            .call("reviews.inspect", json!({ "reviewId": review_id }))
            .await
        {
            Ok(t) => t,
            Err(e) if matches!(e.code.as_str(), "NOT_FOUND" | "STORAGE_ERROR") => {
                if let Some(rec) = tracked {
                    self.ensure_repo_identities_authorized(std::slice::from_ref(
                        &rec.common_dir_identity,
                    ))?;
                    return Ok(json!({
                        "reviewId": review_id,
                        "state": rec.state,
                        "progress": if rec.state == "running" {
                            json!({ "phase": "initializing" })
                        } else {
                            Value::Null
                        },
                        "reportId": rec.report_id,
                        "summary": rec.summary,
                        "empty": rec.empty,
                        "structuredParseFailed": rec.structured_parse_failed,
                        "error": rec.error,
                        "createdAt": rec.created_at,
                    }));
                }
                return Err(format!("[{}] {}", e.code, e.message));
            }
            Err(e) => return Err(format!("[{}] {}", e.code, e.message)),
        };
        let repo_identities = Self::extract_repo_identities(&task);
        self.ensure_repo_identities_authorized(&repo_identities)?;

        // 若后台异步任务仍在执行收尾（如落盘共享 PASS 缓存），暂缓暴露 completed，
        // 确保调用方看到 completed 时跨通道缓存已严格可见（happens-before）。
        if tracked.as_ref().is_some_and(|r| r.state == "running")
            && task["state"].as_str() == Some("completed")
        {
            return Ok(json!({
                "reviewId": review_id,
                "state": "finalizing",
                "progress": task["progress"],
                "reportId": task["reportId"],
                "error": task["error"],
                "createdAt": task["createdAt"],
            }));
        }

        let mut out = json!({
            "reviewId": review_id,
            "state": task["state"],
            "progress": task["progress"],
            "reportId": task["reportId"],
            "error": task["error"],
            "createdAt": task["createdAt"],
        });
        if let Some(report_id) = task["reportId"].as_str()
            && let Ok(report) = self
                .runtime
                .core
                .call("reports.get", json!({ "reportId": report_id }))
                .await
            && let Some(obj) = out.as_object_mut()
        {
            obj.insert("trigger".to_string(), report["trigger"].clone());
            obj.insert(
                "severityCounts".to_string(),
                report["metadata"]["severityCounts"].clone(),
            );
            obj.insert(
                "findings".to_string(),
                report["metadata"]["findings"].clone(),
            );
            obj.insert("summary".to_string(), report["metadata"]["summary"].clone());
        }
        Ok(out)
    }

    async fn tool_list_reviews(&self, args: &Map<String, Value>) -> Result<Value, String> {
        let limit = args
            .get("limit")
            .and_then(Value::as_u64)
            .unwrap_or(10)
            .clamp(1, 50) as usize;
        let mode_filter = args
            .get("mode")
            .and_then(Value::as_str)
            .map(str::trim)
            .filter(|s| !s.is_empty());
        let include_hook = args
            .get("include_hook")
            .and_then(Value::as_bool)
            .unwrap_or(false);

        let common_dir_filter = if self.allow_all_repos {
            None
        } else {
            let Some(ref locked) = self.locked_repo else {
                return Err(
                    "MCP server is not bound to a repository; pass --repo <PATH> or --allow-all-repos."
                        .into(),
                );
            };
            Some(locked.common_dir_identity.as_str())
        };

        let listed = self
            .runtime
            .core
            .call(
                "reports.list",
                json!({
                    "commonDirIdentity": common_dir_filter,
                    "includeHook": include_hook,
                    "limit": (limit * 2).min(100),
                }),
            )
            .await
            .map_err(|e| format!("[{}] {}", e.code, e.message))?;

        let mut items = Vec::new();
        for item in listed["items"].as_array().map(Vec::as_slice).unwrap_or(&[]) {
            if let Some(mf) = mode_filter {
                let depth = item["metadata"]["reviewDepth"].as_str().unwrap_or("deep");
                if depth != mf {
                    continue;
                }
            }
            items.push(json!({
                "reportId": item["id"],
                "reviewId": item["reviewId"],
                "trigger": item["trigger"],
                "createdAt": item["createdAt"],
                "model": item["metadata"]["model"],
                "reviewDepth": item["metadata"]["reviewDepth"],
                "severityCounts": item["metadata"]["severityCounts"],
                "summary": item["metadata"]["summary"],
            }));
            if items.len() >= limit {
                break;
            }
        }
        Ok(json!({ "items": items, "count": items.len() }))
    }

    async fn tool_get_review_report(&self, args: &Map<String, Value>) -> Result<Value, String> {
        let lookup_id = args
            .get("id")
            .and_then(Value::as_str)
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .ok_or_else(|| "Missing required parameter: id".to_string())?;
        let format = args
            .get("format")
            .and_then(Value::as_str)
            .unwrap_or("findings")
            .trim()
            .to_ascii_lowercase();
        let offset = args.get("offset").and_then(Value::as_u64).unwrap_or(0) as usize;
        let limit = args
            .get("limit")
            .and_then(Value::as_u64)
            .map(|n| (n as usize).clamp(1024, MAX_MCP_MARKDOWN_CHUNK_BYTES))
            .unwrap_or(MAX_MCP_MARKDOWN_CHUNK_BYTES);

        let report = self
            .runtime
            .core
            .call("reports.get", json!({ "reportId": lookup_id }))
            .await
            .map_err(|e| format!("[{}] {}", e.code, e.message))?;
        let repo_identities = Self::extract_repo_identities(&report);
        self.ensure_repo_identities_authorized(&repo_identities)?;

        if format == "markdown" {
            let full = report["rawMarkdown"].as_str().unwrap_or("");
            let total_bytes = full.len();
            let start = floor_char_boundary(full, offset.min(total_bytes));
            let end = floor_char_boundary(full, start.saturating_add(limit).min(total_bytes));
            let slice = &full[start..end];
            let truncated = end < total_bytes;
            return Ok(json!({
                "reportId": report["id"],
                "reviewId": report["reviewId"],
                "trigger": report["trigger"],
                "createdAt": report["createdAt"],
                "markdown": slice,
                "offset": start,
                "totalBytes": total_bytes,
                "truncated": truncated,
                "nextOffset": if truncated { Some(end) } else { None },
            }));
        }

        Ok(json!({
            "reportId": report["id"],
            "reviewId": report["reviewId"],
            "trigger": report["trigger"],
            "createdAt": report["createdAt"],
            "model": report["metadata"]["model"],
            "reviewDepth": report["metadata"]["reviewDepth"],
            "summary": report["metadata"]["summary"],
            "severityCounts": report["metadata"]["severityCounts"],
            "findings": report["metadata"]["findings"],
        }))
    }
}

impl ServerHandler for CollateMcpServer {
    fn get_info(&self) -> ServerConfig {
        let mut cfg = ServerConfig::new(ServerCapabilities::builder().enable_tools().build());
        cfg.server_info = Implementation::new("collate", env!("CARGO_PKG_VERSION"));
        cfg.instructions = Some(
            "Collate read-only code review MCP server. Use review_changes to run a review, get_review_status for async runs, list_reviews to browse archived reviews, and get_review_report to inspect findings or markdown."
                .to_string(),
        );
        cfg
    }

    async fn list_tools(
        &self,
        _request: Option<PaginatedRequestParams>,
        _context: RequestContext<RoleServer>,
    ) -> Result<ListToolsResult, McpError> {
        Ok(ListToolsResult {
            tools: Self::tool_definitions(),
            ..Default::default()
        })
    }

    async fn call_tool(
        &self,
        request: CallToolRequestParams,
        context: RequestContext<RoleServer>,
    ) -> Result<CallToolResponse, McpError> {
        let args = request.arguments.unwrap_or_default();
        let progress_token = context.meta.get_progress_token();
        let peer = context.peer.clone();
        let handle = tokio::runtime::Handle::current();
        let progress_cb = progress_token.map(|tok| {
            move |progress: f64, msg: &str| {
                let peer_c = peer.clone();
                let mut param = ProgressNotificationParam::new(tok.clone(), progress);
                param.total = Some(1.0);
                param.message = Some(msg.to_string());
                handle.spawn(async move {
                    let _ = peer_c.notify_progress(param).await;
                });
            }
        });
        let result = match progress_cb.as_ref() {
            Some(cb) => self.dispatch_tool(&request.name, &args, Some(cb)).await,
            None => self.dispatch_tool(&request.name, &args, None).await,
        };
        Ok(CallToolResponse::from(result))
    }
}

pub async fn run_mcp(args: McpArgs) -> i32 {
    let runtime = match CliRuntime::open() {
        Ok(r) => Arc::new(r),
        Err(e) => {
            tracing::error!("collate mcp failed to open runtime: {}", e.message);
            return 3;
        }
    };
    let server = match CollateMcpServer::new(runtime, args.repo, args.allow_all_repos).await {
        Ok(s) => s,
        Err(msg) => {
            tracing::error!("collate mcp init failed: {msg}");
            return 2;
        }
    };
    match server.serve(stdio()).await {
        Ok(running) => {
            let _ = running.waiting().await;
            0
        }
        Err(err) => {
            tracing::error!("collate mcp transport error: {err}");
            3
        }
    }
}

fn schema_obj(val: Value) -> Arc<JsonObject> {
    match val {
        Value::Object(map) => Arc::new(map),
        _ => Arc::new(JsonObject::new()),
    }
}

fn floor_char_boundary(s: &str, mut idx: usize) -> usize {
    idx = idx.min(s.len());
    while idx > 0 && !s.is_char_boundary(idx) {
        idx -= 1;
    }
    idx
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::{fs, process::Command};

    fn git(dir: &std::path::Path, args: &[&str]) {
        let out = Command::new("git")
            .current_dir(dir)
            .args(args)
            .env("GIT_TERMINAL_PROMPT", "0")
            .output()
            .unwrap();
        assert!(out.status.success(), "git {:?}", args);
    }

    fn init_repo(dir: &std::path::Path) {
        fs::create_dir_all(dir).unwrap();
        git(dir, &["init", "-b", "main"]);
        git(dir, &["config", "user.name", "MCP Test"]);
        git(dir, &["config", "user.email", "mcp@example.invalid"]);
        fs::write(dir.join("main.rs"), "fn main() {}\n").unwrap();
        git(dir, &["add", "."]);
        git(dir, &["commit", "-m", "init"]);
    }

    #[tokio::test]
    async fn mcp_enforces_single_repo_isolation_and_paged_markdown() {
        let dir = tempfile::tempdir().unwrap();
        let data = dir.path().join("data");
        let repo_a = dir.path().join("repo-a");
        let repo_b = dir.path().join("repo-b");
        init_repo(&repo_a);
        init_repo(&repo_b);

        let runtime = Arc::new(CliRuntime::open_at(data).unwrap());
        let res_a = runtime.resolve_repo_for_path(&repo_a).await.unwrap();
        let res_b = runtime.resolve_repo_for_path(&repo_b).await.unwrap();

        let prof = runtime
            .credentials
            .save(json!({
                "name": "McpTest",
                "config": {
                    "provider": "compatible",
                    "baseUrl": "https://example.invalid/v1",
                    "model": "m",
                    "authMode": "none",
                    "maxInputBytes": 200000,
                    "maxOutputTokens": 4096,
                    "maxToolCalls": 10,
                    "timeoutSeconds": 10,
                    "exclusions": [],
                    "thinking": "default"
                }
            }))
            .await
            .unwrap();
        let pid = prof["id"].as_str().unwrap();

        // 在 repo_a 与 repo_b 各归档一份报告（repo_a 写入超长 Markdown 验证 48 KiB 分段）。
        let seed_report = |ws_id: &str, repo_id: &str, md: &str| {
            let rt = Arc::clone(&runtime);
            let ws = ws_id.to_string();
            let rid = repo_id.to_string();
            let body = md.to_string();
            let pid = pid.to_string();
            async move {
                let rev = rt
                    .core
                    .call(
                        "reviews.create",
                        json!({
                            "workspaceId": ws,
                            "mode": "codebase",
                            "targets": [{ "repoId": rid, "source": "working" }],
                            "intent": "seed",
                            "profileId": pid,
                            "policy": { "exclusions": [] }
                        }),
                    )
                    .await
                    .unwrap();
                let done = rt
                    .core
                    .call(
                        "reviews.finish",
                        json!({
                            "reviewId": rev["reviewId"],
                            "expectedVersion": 1,
                            "rawMarkdown": body,
                            "coverage": { "complete": false, "provided": [], "omitted": [] },
                            "metadata": {
                                "model": "m",
                                "reviewDepth": "deep",
                                "summary": "seeded",
                                "severityCounts": { "critical": 0, "high": 1, "medium": 0, "low": 0 },
                                "findings": []
                            },
                            "trigger": "cli"
                        }),
                    )
                    .await
                    .unwrap();
                done["reportId"].as_str().unwrap().to_string()
            }
        };

        let big_md = format!("# Big Report\n\n{}", "a".repeat(60_000));
        let rep_a = seed_report(&res_a.workspace_id, &res_a.repo_id, &big_md).await;
        let rep_b = seed_report(&res_b.workspace_id, &res_b.repo_id, "# Secret B").await;

        let server = CollateMcpServer::new(Arc::clone(&runtime), Some(repo_a.clone()), false)
            .await
            .unwrap();
        assert_eq!(CollateMcpServer::tool_definitions().len(), 4);

        // 1. list_reviews 仅返回 repo_a 的报告。
        let listed = server
            .dispatch_tool("list_reviews", &Map::new(), None)
            .await;
        assert_eq!(listed.is_error, Some(false));
        let listed_json: Value =
            serde_json::from_str(listed.content[0].as_text().unwrap().text.as_str()).unwrap();
        assert_eq!(listed_json["count"], 1);
        assert_eq!(listed_json["items"][0]["reportId"], rep_a);

        // 2. 越权读取 repo_b 的报告必须被拒绝！
        let mut args_b = Map::new();
        args_b.insert("id".into(), json!(rep_b));
        let denied = server
            .dispatch_tool("get_review_report", &args_b, None)
            .await;
        assert_eq!(denied.is_error, Some(true));
        assert!(
            denied.content[0]
                .as_text()
                .unwrap()
                .text
                .contains("Access denied")
        );

        // 3. 分段读取 repo_a 超长 Markdown（> 48 KiB）。
        let mut args_a = Map::new();
        args_a.insert("id".into(), json!(rep_a));
        args_a.insert("format".into(), json!("markdown"));
        let page1 = server
            .dispatch_tool("get_review_report", &args_a, None)
            .await;
        assert_eq!(page1.is_error, Some(false));
        let p1: Value =
            serde_json::from_str(page1.content[0].as_text().unwrap().text.as_str()).unwrap();
        assert_eq!(p1["truncated"], true);
        let next_offset = p1["nextOffset"].as_u64().unwrap();
        assert_eq!(next_offset as usize, MAX_MCP_MARKDOWN_CHUNK_BYTES);

        args_a.insert("offset".into(), json!(next_offset));
        let page2 = server
            .dispatch_tool("get_review_report", &args_a, None)
            .await;
        let p2: Value =
            serde_json::from_str(page2.content[0].as_text().unwrap().text.as_str()).unwrap();
        assert_eq!(p2["truncated"], false);

        // 4. rev 参数选项注入必须被拒绝。
        let mut bad_rev_args = Map::new();
        bad_rev_args.insert("scope".into(), json!("commit"));
        bad_rev_args.insert("rev".into(), json!("--default=HEAD"));
        let bad_rev_res = server
            .dispatch_tool("review_changes", &bad_rev_args, None)
            .await;
        assert_eq!(bad_rev_res.is_error, Some(true));

        // 5. async_mode=true 立即轮询不得 NOT_FOUND，且前置失败（无效 baseRef）能被确定地查询到。
        let mut async_bad_base = Map::new();
        async_bad_base.insert("base".into(), json!("nonexistent-ref-xyz"));
        async_bad_base.insert("async_mode".into(), json!(true));
        let started = server
            .dispatch_tool("review_changes", &async_bad_base, None)
            .await;
        assert_eq!(started.is_error, Some(false));
        let started_json: Value =
            serde_json::from_str(started.content[0].as_text().unwrap().text.as_str()).unwrap();
        let async_id = started_json["reviewId"].as_str().unwrap().to_string();

        // 立刻查询绝不返回 NOT_FOUND。
        let mut status_args = Map::new();
        status_args.insert("review_id".into(), json!(async_id));
        let immediate = server
            .dispatch_tool("get_review_status", &status_args, None)
            .await;
        assert_eq!(immediate.is_error, Some(false));

        // 轮询直到后台记录前置失败。
        let mut final_state = String::new();
        for _ in 0..40 {
            let st = server
                .dispatch_tool("get_review_status", &status_args, None)
                .await;
            assert_eq!(st.is_error, Some(false));
            let v: Value =
                serde_json::from_str(st.content[0].as_text().unwrap().text.as_str()).unwrap();
            final_state = v["state"].as_str().unwrap_or("").to_string();
            if final_state == "failed" {
                assert!(v["error"]["message"].as_str().is_some());
                break;
            }
            tokio::time::sleep(Duration::from_millis(25)).await;
        }
        assert_eq!(final_state, "failed");
    }

    #[tokio::test]
    async fn mcp_async_pass_records_shared_pass_for_pre_review_baseline() {
        use tokio::io::{AsyncReadExt, AsyncWriteExt};
        use tokio::net::TcpListener;

        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        let server_task = tokio::spawn(async move {
            loop {
                let Ok((mut stream, _)) = listener.accept().await else {
                    break;
                };
                let mut buf = vec![0u8; 65536];
                let _ = stream.read(&mut buf).await;
                let tool_args = json!({
                    "summary": "All clean",
                    "findings": []
                })
                .to_string();
                let payload = json!({
                    "id": "chatcmpl-mcp-async",
                    "choices": [{
                        "index": 0,
                        "delta": {
                            "tool_calls": [{
                                "index": 0,
                                "id": "call_pass_1",
                                "type": "function",
                                "function": {
                                    "name": "submit_review_result",
                                    "arguments": tool_args
                                }
                            }]
                        },
                        "finish_reason": "tool_calls"
                    }],
                    "usage": { "prompt_tokens": 50, "completion_tokens": 20, "total_tokens": 70 }
                })
                .to_string();
                let body = format!("data: {payload}\n\ndata: [DONE]\n\n");
                let resp = format!(
                    "HTTP/1.1 200 OK\r\nContent-Type: text/event-stream\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{}",
                    body.len(),
                    body
                );
                let _ = stream.write_all(resp.as_bytes()).await;
            }
        });

        let dir = tempfile::tempdir().unwrap();
        let data_dir = dir.path().join("data");
        let repo = dir.path().join("repo");
        fs::create_dir_all(&repo).unwrap();
        init_repo(&repo);
        fs::write(repo.join("lib.rs"), "pub fn clean() -> i32 { 42 }\n").unwrap();

        let runtime = Arc::new(CliRuntime::open_at(data_dir.clone()).unwrap());
        let resolved = runtime.resolve_repo_for_path(&repo).await.unwrap();
        let prof = runtime
            .credentials
            .save(json!({
                "name": "McpAsyncPass",
                "config": {
                    "provider": "compatible",
                    "baseUrl": format!("http://{addr}/v1"),
                    "model": "mcp-fast",
                    "authMode": "none",
                    "maxInputBytes": 200000,
                    "maxOutputTokens": 4096,
                    "maxToolCalls": 10,
                    "timeoutSeconds": 10,
                    "exclusions": [],
                    "thinking": "default"
                }
            }))
            .await
            .unwrap();
        let pid = prof["id"].as_str().unwrap().to_string();

        let git = runtime.locate_git().unwrap();
        let pre_baseline = scan_worktree_baseline(&repo, &git, true).unwrap();
        let pre_head = git.head(&repo);
        let pre_paths = vec!["lib.rs".to_string()];
        let pre_file_hashes = build_file_hash_map(&pre_paths, &pre_baseline);
        let pre_content_hash = compute_content_hash(pre_head.as_deref(), &pre_paths, &pre_baseline);
        let pre_paths_hash = crate::hook_state::compute_paths_hash(&pre_paths);

        let mcp = CollateMcpServer::new(Arc::clone(&runtime), Some(repo.clone()), false)
            .await
            .unwrap();
        let mut args = Map::new();
        args.insert("scope".into(), json!("uncommitted"));
        args.insert("mode".into(), json!("fast"));
        args.insert("fail_on".into(), json!("high"));
        args.insert("min_confidence".into(), json!(80));
        args.insert("async_mode".into(), json!(true));
        let started = mcp.dispatch_tool("review_changes", &args, None).await;
        assert_eq!(started.is_error, Some(false));
        let started_json: Value =
            serde_json::from_str(started.content[0].as_text().unwrap().text.as_str()).unwrap();
        let review_id = started_json["reviewId"].as_str().unwrap().to_string();

        let mut status_args = Map::new();
        status_args.insert("review_id".into(), json!(review_id));
        let mut completed = false;
        for _ in 0..80 {
            let st = mcp
                .dispatch_tool("get_review_status", &status_args, None)
                .await;
            assert_eq!(st.is_error, Some(false));
            let v: Value =
                serde_json::from_str(st.content[0].as_text().unwrap().text.as_str()).unwrap();
            if v["state"] == "completed" {
                completed = true;
                break;
            }
            tokio::time::sleep(Duration::from_millis(25)).await;
        }
        assert!(completed, "async MCP review did not complete in time");

        // 异步 PASS 后，Stop Hook 必须能命中共享 PASS 缓存（针对审查启动前的精确文件内容）。
        assert!(
            crate::hook_state::has_covering_shared_pass(
                &data_dir,
                &resolved.common_dir_identity,
                pre_head.as_deref(),
                &pre_file_hashes,
                &pre_content_hash,
                &pre_paths_hash,
                ReviewDepth::Fast,
                FailOnThreshold::High,
                80,
                &pid,
                "mcp-fast",
                "",
            ),
            "async MCP PASS must populate shared pass cache for Stop hook reuse"
        );

        // 若之后修改了 lib.rs，缓存不得误放行新内容。
        fs::write(
            repo.join("lib.rs"),
            "pub fn modified_after() -> i32 { 0 }\n",
        )
        .unwrap();
        let post_baseline = scan_worktree_baseline(&repo, &git, true).unwrap();
        let post_file_hashes = build_file_hash_map(&pre_paths, &post_baseline);
        let post_content_hash =
            compute_content_hash(pre_head.as_deref(), &pre_paths, &post_baseline);
        assert!(
            !crate::hook_state::has_covering_shared_pass(
                &data_dir,
                &resolved.common_dir_identity,
                pre_head.as_deref(),
                &post_file_hashes,
                &post_content_hash,
                &pre_paths_hash,
                ReviewDepth::Fast,
                FailOnThreshold::High,
                80,
                &pid,
                "mcp-fast",
                "",
            ),
            "post-review edits must not hit stale async PASS cache"
        );

        server_task.abort();
    }

    #[tokio::test]
    async fn mcp_single_repo_isolation_blocks_sibling_repos_in_multi_repo_workspace_and_rejects_bad_scope()
     {
        let dir = tempfile::tempdir().unwrap();
        let data_dir = dir.path().join("data");
        let ws_root = dir.path().join("multi-ws");
        let repo_a = ws_root.join("repo-a");
        let repo_b = ws_root.join("repo-b");
        fs::create_dir_all(&repo_a).unwrap();
        fs::create_dir_all(&repo_b).unwrap();
        init_repo(&repo_a);
        init_repo(&repo_b);
        fs::write(repo_a.join("a.rs"), "pub fn a() {}\n").unwrap();
        fs::write(repo_b.join("b.rs"), "pub fn b() {}\n").unwrap();
        for (r, f) in [(&repo_a, "a.rs"), (&repo_b, "b.rs")] {
            assert!(
                std::process::Command::new("git")
                    .current_dir(r)
                    .args(["add", f])
                    .status()
                    .unwrap()
                    .success()
            );
        }

        let runtime = Arc::new(CliRuntime::open_at(data_dir).unwrap());
        let opened = runtime
            .core
            .call("workspace.open", json!({ "path": ws_root }))
            .await
            .unwrap();
        let ws_id = opened["workspaceId"].as_str().unwrap().to_string();
        let repos = runtime
            .core
            .call("repository.list", json!({ "workspaceId": ws_id }))
            .await
            .unwrap();
        let ra_id = repos
            .as_array()
            .unwrap()
            .iter()
            .find(|r| r["displayName"].as_str() == Some("repo-a"))
            .unwrap()["id"]
            .as_str()
            .unwrap()
            .to_string();
        let rb_id = repos
            .as_array()
            .unwrap()
            .iter()
            .find(|r| r["displayName"].as_str() == Some("repo-b"))
            .unwrap()["id"]
            .as_str()
            .unwrap()
            .to_string();
        let prof = runtime
            .credentials
            .save(json!({
                "name": "MultiWsProf",
                "config": {
                    "provider": "compatible",
                    "baseUrl": "https://example.invalid/v1",
                    "model": "m",
                    "authMode": "none",
                    "maxInputBytes": 200000,
                    "maxOutputTokens": 4096,
                    "maxToolCalls": 0,
                    "timeoutSeconds": 10,
                    "exclusions": [],
                    "thinking": "default"
                }
            }))
            .await
            .unwrap();
        let pid = prof["id"].as_str().unwrap().to_string();

        // 在同一个多仓桌面工作空间下，分别创建 repo-a 报告、repo-b 报告与跨仓合并报告。
        let snaps = runtime
            .core
            .call(
                "snapshot.captureBatch",
                json!({
                    "workspaceId": ws_id,
                    "repositories": [{ "repoId": ra_id }, { "repoId": rb_id }]
                }),
            )
            .await
            .unwrap();
        let snap_a = snaps
            .as_array()
            .unwrap()
            .iter()
            .find(|s| s["repoId"].as_str() == Some(ra_id.as_str()))
            .unwrap()["id"]
            .as_str()
            .unwrap()
            .to_string();
        let snap_b = snaps
            .as_array()
            .unwrap()
            .iter()
            .find(|s| s["repoId"].as_str() == Some(rb_id.as_str()))
            .unwrap()["id"]
            .as_str()
            .unwrap()
            .to_string();

        let create_and_finish = |snap_ids: Vec<String>, md: &'static str| {
            let rt = Arc::clone(&runtime);
            let ws = ws_id.clone();
            let p = pid.clone();
            async move {
                let created = rt
                    .core
                    .call(
                        "reviews.create",
                        json!({
                            "workspaceId": ws,
                            "snapshotIds": snap_ids,
                            "intent": md,
                            "profileId": p,
                            "policy": { "exclusions": [] }
                        }),
                    )
                    .await
                    .unwrap();
                let rev_id = created["reviewId"].as_str().unwrap().to_string();
                let fin = rt
                    .core
                    .call(
                        "reviews.finish",
                        json!({
                            "reviewId": rev_id,
                            "expectedVersion": 1,
                            "rawMarkdown": md,
                            "trigger": "desktop",
                            "coverage": { "complete": false, "provided": [], "omitted": [] },
                            "metadata": {}
                        }),
                    )
                    .await
                    .unwrap();
                (rev_id, fin["reportId"].as_str().unwrap().to_string())
            }
        };

        let (_rev_a, rep_a) = create_and_finish(vec![snap_a.clone()], "# Repo A secret").await;
        let (rev_b, rep_b) = create_and_finish(vec![snap_b.clone()], "# Repo B secret").await;
        let (rev_both, rep_both) =
            create_and_finish(vec![snap_a, snap_b], "# Combined secret").await;

        // 绑定在 repo-a 的单仓 MCP 绝不能列出或读取同工作空间下 repo-b 或跨仓报告！
        let mcp = CollateMcpServer::new(Arc::clone(&runtime), Some(repo_a), false)
            .await
            .unwrap();

        let listed = mcp.dispatch_tool("list_reviews", &Map::new(), None).await;
        assert_eq!(listed.is_error, Some(false));
        let listed_json: Value =
            serde_json::from_str(listed.content[0].as_text().unwrap().text.as_str()).unwrap();
        let ids: Vec<&str> = listed_json["items"]
            .as_array()
            .unwrap()
            .iter()
            .map(|i| i["reportId"].as_str().unwrap())
            .collect();
        assert_eq!(ids, vec![rep_a.as_str()]);

        for forbidden_rep in [&rep_b, &rep_both] {
            let mut a = Map::new();
            a.insert("id".into(), json!(forbidden_rep));
            let res = mcp.dispatch_tool("get_review_report", &a, None).await;
            assert_eq!(res.is_error, Some(true));
            assert!(
                res.content[0]
                    .as_text()
                    .unwrap()
                    .text
                    .contains("Access denied")
            );
        }
        for forbidden_rev in [&rev_b, &rev_both] {
            let mut a = Map::new();
            a.insert("review_id".into(), json!(forbidden_rev));
            let res = mcp.dispatch_tool("get_review_status", &a, None).await;
            assert_eq!(res.is_error, Some(true));
            assert!(
                res.content[0]
                    .as_text()
                    .unwrap()
                    .text
                    .contains("Access denied")
            );
        }

        // 本仓报告仍可正常读取。
        let mut ok_args = Map::new();
        ok_args.insert("id".into(), json!(rep_a));
        ok_args.insert("format".into(), json!("markdown"));
        let ok_res = mcp.dispatch_tool("get_review_report", &ok_args, None).await;
        assert_eq!(ok_res.is_error, Some(false));
        assert!(
            ok_res.content[0]
                .as_text()
                .unwrap()
                .text
                .contains("Repo A secret")
        );

        // 未知 scope 必须显式报错，不能静默回退到 uncommitted。
        let mut bad_scope = Map::new();
        bad_scope.insert("scope".into(), json!("stage-typo"));
        let err_res = mcp.dispatch_tool("review_changes", &bad_scope, None).await;
        assert_eq!(err_res.is_error, Some(true));
        assert!(
            err_res.content[0]
                .as_text()
                .unwrap()
                .text
                .contains("Invalid scope")
        );
    }
}
